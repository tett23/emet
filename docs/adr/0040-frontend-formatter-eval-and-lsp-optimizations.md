# ADR 0040: 型検査、フォーマッタ、`mCore`、LSP、および CEK 評価器の非破壊高速化

Status: accepted-pending

## 文脈

[ADR 0039](0039-builtin-pipeline-lsp-and-eval-profiler.md) で導入した組み込みプロファイラを用いて、現在のリリースバイナリ（`099a4cd`）におけるコンパイル、lint、整形、LSP 応答、および CEK 評価の基準計測を実施し、[組み込みプロファイラ（ADR 0039）の基準計測結果とボトルネック分析](../research/builtin-profiler-baseline-measurements.md) へまとめた。
その結果、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) で定めた `16` ms 以下の LSP 予算（[docs/budgets.md](../budgets.md)）はすでに満たしているものの、フロントエンドの `TypeEnv` 毎回複製、`fmt` の無変更ファイル再検証、`mCore` 最適化の重複走査、LSP 意味トークンの非キャッシュ再計算、および CEK 評価器の呼び出しごと `BTreeMap` 確保が各経路の主要な時間割合を占めていることが定量的に明らかになった。

これらの経路は、`emet` の型健全性、診断コードとスパン、`mCore` IR と `AbiManifest`、整形出力と冪等性、LSP の UTF-16 位置対応、ならびに評価結果の基盤である。
そのため、単一の外部依存制限（`tett23/mimoid` のみ）、`wasm32-wasip1` の `staticlib` 契約、静的 `x86_64-unknown-linux-musl` 契約、および既存の全テストと形式検証の意味論を一切変更せず、測定された各ボトルネックを段階的かつ検証可能に解消する設計を本 ADR で定める。

## 調査した事項

[組み込みプロファイラ（ADR 0039）の基準計測結果とボトルネック分析](../research/builtin-profiler-baseline-measurements.md) の計測値とソースコードを照合し、次の一次事実を確かめた。

- **型検査器 `TypeEnv::new` の毎回複製（[src/typesys.rs](../../src/typesys.rs)）**：
  - [tests/fixtures/lsp_bench_202.emet](../../tests/fixtures/lsp_bench_202.emet)（`202` 行、トップレベル関数 `100` 本）のコンパイルでは、`TypeCheck Profile` 合計 `1489 us` のうち `10` 個の計測フェーズ合計が `373 us` に留まり、残り `1116 us`（約 `75.0%`）がフェーズ外で消費されている。
    [stdlib](../../stdlib) `55` ファイルの lint でも同様に、型検査合計 `6558 us` に対して計測フェーズ合計は `2375 us` であり、残り `4183 us`（約 `63.8%`）がフェーズ外であった。
  - [src/typesys.rs](../../src/typesys.rs) の `TypeEnv`（`946-959` 行）および `TypeEnv::new`（`961-967` 行）は、プロセス内 1 回構築の `BASE_ENV`（`build_base` の `969-1190` 行が生成する組み込み型、コンストラクタ、`19` 種の型クラス、ホストおよびテストエフェクト、ならびに標準プレリュード型スキームを含む複数の `BTreeMap`）をモジュール検査ごとに丸ごと複製している。
    なお、`typesys.rs` 全体で `self` または `env` 経由の主要テーブル参照（`types`、`ctors`、`classes`、`instances`、`effects`、`builtin_sigs` 等）は `66` 箇所と限定的であり、不変基盤参照とモジュール単位差分オーバーレイの分離が可能である。
- **フォーマッタ `verify_formatted_output` の重複解析（[src/fmt.rs](../../src/fmt.rs)）**：
  - `emet fmt --check stdlib`（`55` ファイル、`changed=5`、合計 `8245 us`）では、`verify` が `3794 us`（`46.0%`）を占め、整形本体 `format`（`1713 us`、`20.8%`）の `2` 倍以上を要した。
  - `format_source_profiled`（`62-92` 行）は `formatted == normalized`（無変更 `50` ファイル）の場合でも無条件に `verify_formatted_output`（`1239-1280` 行）を呼び出している。
    さらに `verify_formatted_output` は出力文字列 `formatted` の再パースに加えて `normalized_non_trivia_tokens` で元の入力と出力の双方を再び字句走査し、元の `orig_module` と比較用 AST の双方を複製して正規化している。
- **`mCore` 降下と最適化パスの割り当て（[src/compiler/mcore.rs](../../src/compiler/mcore.rs)）**：
  - `lsp_bench_202.emet`（`mcore_funcs=100`）のビルドでは `mcore_lower_and_opt` が `1741 us`（`26.5%`）となり、`typecheck`（`1554 us`、`23.7%`）を上回った。
    `opt_stats` は `passes=1, dead_lets=0, promoted_thunks=0, folded=0, tail_calls=0` であり、書き換えが 1 件も発生しないコードでも同等の走査コストが発生している。
  - `lower_modules_to_mcore`（`629-684` 行）は呼び出しのたびに `default_op_to_effects()`（`1048-1058` 行）と `default_ctors()`（`1060-1080` 行）を毎回新規 `BTreeMap` として生成している。
    また `optimize_mcore`（`2663-2684` 行）はパスごとに `func.body.clone()` を確保し、`Let` ごとの top-down 自由変数検査 `!expr_mentions_var` と独立した末尾呼び出し集計 `count_tail_calls` を別走査で行っている。
- **LSP の構文回復と意味トークン再計算（[src/lsp.rs](../../src/lsp.rs)）**：
  - `65` リクエストの LSP 計測では、`recover_prefix` が `2438 us`、`semantic_tokens` が `2254 us`（`textDocument/semanticTokens/full` `15` 回合計 `2263 us`、平均 `150 us`）を占めた。
  - `handle_semantic_tokens_full`（`1386-1424` 行）は [DocumentState](../../src/lsp.rs#L396-L410) に意味トークン結果を保持しておらず、文書が変化していない問い合わせでも毎回 `collect_semantic_tokens_cached`（`1427-1460` 行、内部で `BTreeMap<ByteRange, u32>` を構築して全トークンを走査）と `encode_semantic_tokens_utf16_indexed` を再実行している。
    さらに `recover_parsed_prefix`（`286-296` 行）は完全解析可能な更新入力に対しても構文回復経路を通る構造となっている。
- **CEK 評価器の呼び出しごと `BTreeMap` と `Rc` 確保（[src/eval.rs](../../src/eval.rs)）**：
  - `emet test` の `fib` は `11554` 回の呼び出しで `self=28397 us`（`1` 回あたり約 `2.46 us`）、`repl` 計測の相互再帰 `isOdd`/`isEven` は各 `1000` 回以上で各 `1` 回あたり約 `1.10 us` を費やしている。
  - `step_match_eqs`（`3857-3915` 行）および `step_match_case`（`3917-3945` 行）は、パターンが変数を 1 つも束縛しない場合や少数だけを束縛する場合でも `combined_bindings` 等の `BTreeMap<String, RuntimeVal>` と `Env::scope`（`280-286` 行）の `Rc<EnvNode::Scope>` を確保し、`EqBody::Simple` の `e.node.clone()` を評価ごとに複製している。
  - なお、コンパイラのバックエンド `simplify_core`（`lsp_bench_202.emet` でバックエンド `2320 us` 中 `1267 us`）は外部クレート `tett23/mimoid` 側の処理であり、本リポジトリ外の対象であるため今回は切り分ける。

## 実装すること

### 1. `TypeEnv` の不変基盤共有とモジュール単位オーバーレイ化（[src/typesys.rs](../../src/typesys.rs)）

`build_base`（`969-1190` 行）が生成する不変な組み込みデータ（`types`、`ctors`、`classes`、`instances`、`effects`、`builtin_sigs`）を `BaseTypeEnv` 構造体として `OnceLock<BaseTypeEnv>` へ格納し、`TypeEnv`（`946-959` 行）には `&'static BaseTypeEnv` への参照とモジュールごとの追加および上書き分のみを保持させる。
`TypeEnv::new` はこの静的参照の受け渡しと空の差分マップ初期化のみを行い、基盤 `BTreeMap` の深い複製を完全に撤廃する。

`TypeEnv` への `66` 箇所の参照を統一ヘルパ経由へ集約し、型、コンストラクタ、型クラス、エフェクト、および組み込みシグネチャの検索時はモジュールローカルの差分マップを先に、一致しなければ `&'static BaseTypeEnv` を参照する。
既存組み込み型クラスに対するモジュール内のインスタンス追加については、基盤側のインスタンススライスと差分側のインスタンススライスを順に走査することで基盤 `Vec` の複製を避けつつ型クラス解決の網羅性と順序を保つ。

### 2. フォーマッタ無変更時の検証短絡と AST、トークン再利用（[src/fmt.rs](../../src/fmt.rs)）

`format_source_profiled`（`62-92` 行）および同等の検査を行う `format_and_verify`（`127-136` 行、`format_source_with_cst` から呼ばれる）において、`format_token_stream` の出力 `formatted` が前段の `parse_module` を通過済みの正規化入力 `normalized` と文字列一致するときは、`verify_formatted_output`（`1239-1280` 行）の呼び出しを省略して `Ok(formatted)` を返す。
`formatted != normalized` のときは検証を従来どおり実行し、その際も `verify_formatted_output` へ既存の `scan_lossless_tokens` 結果（非トリビアトークン列）と `orig_module` の再利用可能な正規化用入力を渡すことで、`normalized` に対する再パースおよび再字句走査をなくす。

### 3. `mCore` 降下固定マップの共有とインプレース最適化（[src/compiler/mcore.rs](../../src/compiler/mcore.rs)）

`default_op_to_effects`（`1048-1058` 行）と `default_ctors`（`1060-1080` 行）を `OnceLock` でプロセス内 1 回だけ構築し、`lower_modules_to_mcore`（`629-684` 行）は共有参照に対してユーザ定義コンストラクタと演算だけを重ね合わせて解決する。
合わせて `optimize_mcore`（`2663-2684` 行）では、`func.body.clone()` をやめて `std::mem::replace` で式本体を取り出してインプレースで簡約し、式のボトムアップ帰納の中で使用変数集合と末尾呼び出し回数 `tail_calls` を同時に返すことで、`Let` ごとの `!expr_mentions_var` 走査および別パスの `count_tail_calls` 走査を廃止する。

### 4. LSP 意味トークンキャッシュおよび完全入力時の二重パース削減（[src/lsp.rs](../../src/lsp.rs)）

[DocumentState](../../src/lsp.rs#L396-L410) に現行文書リビジョン向けの符号化済み意味トークン列キャッシュを追加し、文書内容または構文解析およびスコープ状態が更新された際に無効化する。
`handle_semantic_tokens_full`（`1386-1424` 行）はキャッシュが存在する場合に `collect_semantic_tokens_cached`（`1427-1460` 行）と UTF-16 変換を省略してキャッシュ済み配列を返し、加えて文書更新および `recover_parsed_prefix`（`286-296` 行）では保持済みの `doc.tokens` と直前の解析結果を活用して完全構文入力の重複走査と重複パースを抑える。

### 5. CEK 評価器の空環境再利用および小規模ローカル束縛フレーム（[src/eval.rs](../../src/eval.rs)）

`EnvNode`（`265-274` 行）に既存の `Scope` および `WhereFrame` に加えて小規模束縛用のフラットフレーム `SmallScope`（上限 `8` エントリまでの `Vec<(String, RuntimeVal)>`）を定義し、`Env::lookup`（`323-340` 行）は後ろ向き線形探索（最後方優先のシャドウイング規則維持）を行い、`Env::defining_module`（`303-321` 行）は親チェーンを辿る。
`step_match_eqs`（`3857-3915` 行）および `step_match_case`（`3917-3945` 行）では、変数を 1 つも束縛しない照合成功時は `EnvNode` を新たに作らず `fn_env` または `env` をそのまま引き継ぎ、`1` から `8` 個の変数束縛時は `BTreeMap` を経由せず直接 `SmallScope` を生成して `Rc` とヒープ確保回数を削減する。

### 6. 仕様書、README、および計測記録の同期

上記 1 から 5 の実装完了後、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) を更新し、[組み込みプロファイラ（ADR 0039）の基準計測結果とボトルネック分析](../research/builtin-profiler-baseline-measurements.md) へ最適化後の比較計測結果を追記する。

## 実装しないこと

- [Cargo.toml](../../Cargo.toml) への新規外部依存追加（`tett23/mimoid` 単一依存と `Cargo.lock` の 2 パッケージ構成を維持する）。
- 外部クレート `tett23/mimoid` の内部変更（`simplify_core` などのバックエンド最適化は本 ADR の範囲外とし、`MCOR` ワイヤ形式 v1 および v2 は維持する）。
- CEK 評価器のバイトコード VM 化や JIT コンパイルの導入。
- 型検査、診断、フォーマッタ差分検証（`formatted != normalized` 時）、またはテストおよび形式検証の省略による速度改善。
- [docs/budgets.md](../budgets.md) および [ADR 0030](0030-lsp-and-ci-performance-budgets.md) に定める予算値（`16` ms および `300` s）の変更。

## 不変条件

- I1（全経路の意味論等価性）：すべての有効および無効な `.emet` 入力（`adr0001` から `adr0039` の全試験対象、Golem 埋め込みホスト登録と診断、UTF-8/UTF-16 混在入力）について、最適化後の型検査診断コードとスパン、`mCore` 生成 IR と `AbiManifest`、整形出力文字列、LSP 応答（`didChange` 診断、`semanticTokens/full`、`hover`、`completion`）、および CEK 評価結果は最適化前と一致する。
- I2（`TypeEnv` オーバーレイ隔離）：`&'static BaseTypeEnv` はプロセス全体で不変であり、あるモジュールで定義または上書きした型、コンストラクタ、インスタンス、エフェクト、`top_sigs`、および `default_types` が別モジュールの `TypeEnv::new` に漏れ出さない。
- I3（フォーマッタ自己検証契約）：`formatted != normalized` となる入力に対しては必ず正規化非トリビアトークン一致検証および正規化 AST 一致検証を実行し、任意入力に対して `format(format(s)) == format(s)` が成り立ち、構文不正入力には診断エラーを返す。
- I4（`mCore` IR 決定性と `opt_stats` 一致）：`optimize_mcore` のインプレース単一走査化後も、`opt_stats`（`passes`、`dead_lets`、`promoted_thunks`、`folded`、`tail_calls`）の数値および出力 `MCOR` バイト列は既存実装と完全一致する。
- I5（評価器スコープ規則と性能、互換性維持）：`SmallScope` は空束縛での親再利用、同一変数シャドウイング、`where` 再帰環境、および変数 `9` 個以上の `BTreeMap` フォールバックで既存実装と同一の評価結果を返し、かつ [docs/budgets.md](../budgets.md) の全 5 予算、`wasm32-wasip1` `staticlib`、静的 `x86_64-unknown-linux-musl`、および `ADR 0039` プロファイラの正確なフェーズ計測をすべて満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 無変更の整形済みソースおよび 2 スペース化や改行修正を要するソース | 前者は検証短絡後に同一文字列を返し、後者は全トークンと正規化 AST 検証を経て再整形しても冪等となる | I1, I3 |
| 同一組み込みクラスへ独自インスタンスや同名コンストラクタを足す連続 `2` モジュール | 1 つ目のモジュールの追加定義が 2 つ目の `TypeEnv::new` に混入せず、独立検査と同じ診断結果を返す | I1, I2 |
| 未使用 `let`、折り畳み可能定数、および末尾呼び出しを含む `mCore` 関数群 | `mcor_bytes` と `opt_stats` の `passes`、`dead_lets`、`promoted_thunks`、`folded`、`tail_calls` が変更前と完全一致する | I1, I4 |
| `didChange` 後の連続 `semanticTokens/full` 要求、および構文不備入力の更新 | 未編集再要求で前回計算済みと同一の意味トークン列を返し、構文更新時はキャッシュが無効化される | I1, I5 |
| 引数 `0` 個、`1` から `8` 個、`9` 個以上、同名束縛、`where` 付き再帰関数、および多数分岐 `case` 式 | すべて変更前の CEK 評価器と同一の値、効果トレース、および呼び出し回数プロファイルを返す | I1, I5 |

## 受けいれ条件

- A1：`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings`、および `cargo build --target wasm32-wasip1 --lib --locked` がすべて警告およびエラーなしで通過する。
- A2：新設する `tests/adr0040.rs` と `adr0001` から `adr0039` までの全ユニットおよび結合テスト（静的 `musl` 検証を含む）が失敗およびスキップなしで通過し、`Cargo.toml` および `Cargo.lock` の単一外部依存契約が維持される。
- A3：リリースビルド `./target/release/emet` を用いて `EMET_BIN="$PWD/target/release/emet" sh scripts/ci/validate-budgets.sh /Users/tett23/dotfiles/bin/budget-check` が全 5 項目を通過し、さらに `ADR 0039` 組み込みプロファイラで計測した事後プロファイルで、基準値（[組み込みプロファイラ（ADR 0039）の基準計測結果とボトルネック分析](../research/builtin-profiler-baseline-measurements.md)）に対し `stdlib` の型検査フェーズ外時間、`fmt --check stdlib` の `verify` 時間、`lsp_bench_202.emet` の `mcore_lower_and_opt` 時間、`semanticTokens/full` 応答時間、および `fib` 評価時間がすべて改善し、他フェーズの有意な退行がない。
- A4：[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [組み込みプロファイラ（ADR 0039）の基準計測結果とボトルネック分析](../research/builtin-profiler-baseline-measurements.md) の事後計測記録が最新状態で同期し、`adr-guard`、リンク検査、および精読を通過する。

## テスト設計

- `ADR 0040` の実装に入る前に、次のテスト識別子を先行して `tests/adr0040.rs` に作成して失敗（最適化前後の検証対象 API やキャッシュ検証項目等を含む場合は初期未実装失敗）を確認してから各段階を実装する。
  - `adr0040_i1_end_to_end_equivalence_across_compile_fmt_lsp_and_eval`（代表プログラムおよび境界入力に対する最適化後の診断、生成バイナリ、整形、LSP 応答、評価出力の一致を検証）
  - `adr0040_i2_typeenv_overlay_isolates_modules_and_preserves_builtin_shadows`（連続モジュール検査でのインスタンス、型、およびコンストラクタの非漏洩とローカル上書き優先を検証）
  - `adr0040_i3_fmt_unchanged_fast_path_and_changed_verification_idempotence`（無変更入力の高速整形と変更入力の AST および非トリビアトークン検証通過、および再整形の完全一致を検証）
  - `adr0040_i4_mcore_inplace_optimization_preserves_ir_bytes_and_opt_stats`（固定テーブル共有とインプレース最適化による `MCOR` バイナリおよび `opt_stats` の完全一致を検証）
  - `adr0040_i5_eval_small_scope_zero_binding_fallback_and_lsp_semtok_cache`（引数 `0`、少数、多数（`9` 個超）、シャドウイング、`where` 再帰の正しさと、`semanticTokens/full` の編集後キャッシュ無効化および同一内容再利用を検証）
  - `adr0040_a1_a2_wasi_staticlib_musl_and_single_dependency_contract`（[Cargo.toml](../../Cargo.toml) と [Cargo.lock](../../Cargo.lock) の単一依存維持およびターゲット互換ビルド検証）
  - `adr0040_a4_docs_specs_readme_and_profiler_baseline_synced`（本 ADR、`docs/specifications.md`、`README.md`、`README.ja.md`、および `docs/research/builtin-profiler-baseline-measurements.md` の記載とリンク整合を検証）

## トレードオフ

- `TypeEnv` を不変基盤参照と差分オーバーレイの 2 層に分ける設計は、検索パスに差分参照の分岐を `1` 段増やす一方、モジュール数が増えるワークスペース検査や `emet lint` ほど `BASE_ENV` の深い複製ゼロ化の恩恵が大きくなる。将来組み込み型や新規組み込みクラスを追加した際は `BaseTypeEnv` の生成元 1 箇所を変更するだけで済み、参照側の型安全性を維持できる。
- `formatted == normalized` のときに `verify_formatted_output` を省略する判断は、前段 `parse_module` の構文検証通過という事実と `normalized` 文字列との完全一致に依存しており、変更が生じたケースでは従来どおり完全検証を行うため、安全網を緩めずに再整形コストの大部分を占める無変更ファイルを高速化できる。
- `SmallScope` の閾値を `8` 個に設定することで通常の関数引数やパターン束縛を `BTreeMap` 確保なしで処理しつつ、非常に多くの識別子を同時に束縛する例外的な式では `BTreeMap` へ切り替えて線形探索の悪化を防ぐ。一方、さらに進んだ式 AST 自体の非複製評価（`Rc` 化やバイトコード化）は波及が大きいため本 ADR では見送り、今回の改善で十分でない場合に別 ADR として検討する。

## 参考文献

- [組み込みプロファイラ（ADR 0039）の基準計測結果とボトルネック分析](../research/builtin-profiler-baseline-measurements.md)
- [ADR 0030: LSP 応答予算（16 ms）と PR CI 予算（300 s）の設定および非破壊高速化](0030-lsp-and-ci-performance-budgets.md)
- [ADR 0039](0039-builtin-pipeline-lsp-and-eval-profiler.md)
