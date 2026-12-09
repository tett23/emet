# LSP 応答性能のプロファイラ計測記録

この文書は、[ADR 0030](../adr/0030-lsp-and-ci-performance-budgets.md) で定めた LSP（Language Server Protocol）応答予算 `16` ms の達成にあたり、macOS の `/usr/bin/sample`（1 ms 間隔サンプリング）を用いて最適化前後の CPU ホットスポットと応答時間を実測した結果をまとめる。

## 計測環境と手法

計測は Apple Silicon 環境の macOS 上で、DWARF デバッグ情報を有効にしたリリースビルド（`CARGO_PROFILE_RELEASE_DEBUG=true`）に対して行った。
対象入力は、トップレベル関数 `100` 本を含む `202` 行の単一モジュール（[tests/fixtures/lsp_bench_202.emet](../../tests/fixtures/lsp_bench_202.emet) と同等の `didChange`、`semanticTokens/full`、`hover`、および `completion` 操作列）である。
プロファイリングでは各操作を 3.5 秒間連続投入（`semanticTokens/full` 最適化前はパイプライン連続投入 `1500` 件）しながら `/usr/bin/sample <pid> 3 1` でメインスレッドのコールスタックを採取し、あわせて [scripts/bench/lsp-budget.sh](../../scripts/bench/lsp-budget.sh) による 15 回計測（ウォームアップ 3 回後）の中央値を記録した。

## 最適化前後の応答時間比較

統合後の `main`（`ffbf781`、`ADR 0030` と `ADR 0031` を両方統合した状態）では、`scripts/bench/lsp-budget.sh` の全 4 項目が `1.2` ms 未満となり、16 ms 予算に対して十分な余裕を得た。

| 操作 | 最適化前 `lsp-budget.sh` 中央値 (ms) | 最適化前 連続負荷中央値 / p95 (ms) | 最適化後 `lsp-budget.sh` 中央値 (ms) | 最適化後 連続負荷中央値 / p95 (ms) | 予算 (ms) |
| --- | --- | --- | --- | --- | --- |
| `didChange` | `52.641` | `64.073` / `235.067`（42 件） | `1.118` | `1.064` / `1.819`（2832 件） | `<= 16` |
| `semanticTokens/full` | `10.541` | `4.255` / `38.983`（359 件） | `0.287` | `0.520` / `1.189`（5348 件） | `<= 16` |
| `hover` | `5.865` | `0.103` / `1.860`（7882 件） | `0.021` | `0.020` / `0.059`（97106 件） | `<= 16` |
| `completion` | `6.926` | `2.590` / `18.143`（655 件） | `0.110` | `0.335` / `1.112`（7155 件） | `<= 16` |

連続負荷試験と `lsp-budget.sh` の間で最適化前の `hover` や `semanticTokens/full` の数値が異なるのは、連続負荷試験では直前の大量ウォームアップとプロセス起動直後の I/O 待ち条件が異なり、`didChange` は並列コンパイル負荷下のバックグラウンド影響も受けているためである。
いずれの計測条件でも、最適化後の全操作は 16 ms 予算を 14 倍以上の余裕で下回った。

## 最適化前の CPU ホットスポット

プロファイラを先に当てることで、ソース読解段階の仮説だけでは見えにくかった真の律速箇所を数値で切り分けられた。

- **`didChange`（`handle_message` 配下 498 アクティブサンプル、`stdin read` 1900 サンプル除外）**：
  - `check_module_with_artifacts`（482 サンプル、96.8%）および `check_module_with_env_repl`（459 サンプル、92.2%）が処理時間の大半を占めていた。
  - その内訳は `check_fun_group_with_ambient` 内の `TypeEngine::collect_all_row_meta_ids`（自己および再帰 135 サンプル）、`TypeEngine::collect_metas`（74 サンプル）、`TypeEngine::resolve`（50 自己サンプル）、`Ty::clone` と解放、`BTreeMap<String, Scheme>` の複製および挿入に集中していた。
  - つまり 202 行 100 関数モジュールにおける `didChange` 超過の主因は、UTF-16 行位置計算ではなく、トップレベル関数グループごとの環境マップ複製とエフェクト行メタ変数探索の二次計算量であった。
- **`semanticTokens/full`（`1500` 件連続投入、`handle_message` 配下 2035 アクティブサンプル）**：
  - `utf8_offset_to_lsp_pos`（1170 サンプル、57.5%、うち `memrchr_aligned` 75 サンプル）が最大ボトルネックであった。
  - 次いで `ScopeIndex::ref_at_offset` の線形探索（287 サンプル、14.1%）、JSON 配列要素および数値書式化アロケーション（194 サンプル、9.5%）、`find_ident_span_in` 経由と直接呼出の `scan_lossless_tokens`（合計 108 サンプル、5.3%）が続いた。
- **`hover`（`handle_message` 配下 27 アクティブサンプル）**：
  - `lsp_pos_to_utf8_offset`（`memchr_aligned` 12 サンプルを含む 20 サンプル、74.1%）がアクティブ計算時間の約 4 分の 3 を占めていた。
- **`completion`（`handle_completion` 配下 812 アクティブサンプル）**：
  - 毎回文書全体と標準ライブラリ一覧を再解決する `scope::resolve_module_scope`（358 サンプル、44.1%、うち `ScopeResolver::resolve_expr` 118 サンプルと `resolve_type_expr` 71 サンプル）が最大要因であった。
  - 次いで毎回先頭から再パースする `recover_parsed_prefix`（267 サンプル、32.9%、うち `TokKind::clone` 78 サンプル）が続いた。

## 最適化後の CPU プロファイル推移

`ADR 0030` 統合後（`ffbf781`）の `/usr/bin/sample` 結果では、上記の計算量律速がすべて解消し、残余コストは JSON 入出力と非キャッシュ型検査の本質処理へ移っている。

- **`didChange`（`handle_message` 配下 1772 アクティブサンプル）**：`collect_all_row_meta_ids` の偏重が消え、`update_document`（1235 サンプル）の内訳は `check_module_with_artifacts`（534 サンプル：`infer_expr` と `instantiate_scheme` 中心）および `ScopeResolver`（267 サンプル）へ分散した。
- **`semanticTokens/full`（`run_lsp_cli` 配下 1205 アクティブサンプル）**：`utf8_offset_to_lsp_pos` および `ScopeIndex::ref_at_offset` の線形探索がプロファイル上位から完全に消滅し、残余時間は `write_json`（174 サンプル）および `JsonValue` 破棄（347 サンプル）などレスポンス直列化側が中心となった。
- **`hover`（1.0 ms/req 未満でほぼ `read` と `write` のみ）**：`JsonParser::parse_string`（29 サンプル）と I/O 以外はサンプリング閾値未満へ低下した。
- **`completion`（`handle_message` 配下 645 アクティブサンプル）**：`resolve_module_scope` と `recover_parsed_prefix` が消え、`compute_completions`（115 サンプル）以外の大部分が `write_json_str`（138 自己サンプル）等の JSON 出力と解放に移った。
