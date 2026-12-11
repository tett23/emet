# 組み込みプロファイラ（[ADR 0039](../adr/0039-builtin-pipeline-lsp-and-eval-profiler.md)）の基準計測結果とボトルネック分析

[ADR 0039](../adr/0039-builtin-pipeline-lsp-and-eval-profiler.md) で導入した組み込みプロファイラを用いて、現在のリリースバイナリ（`main` ブランチの `099a4cd` 時点、`./target/release/emet`）に対する全コマンドの基準計測を行った。本記録は、その実測値と、ソースコード調査から確認した主なボトルネック構造を整理する。なお、計測に用いた入力ファイルと手順は作業用スクラッチ領域に保持しており、リポジトリ内の既存ファイル構成は変更していない。

## 計測対象と条件

計測には `cargo build --release --locked --bin emet` で生成した `./target/release/emet` を用い、既存のテストフィクスチャ、[stdlib](../../stdlib) 配下の標準ライブラリ `55` ファイル、および計算負荷とサンクを含む作業用プログラムに対して `--profile` を指定した。なお、`emet lsp --stdio` については、単一ファイル上の連続編集と問い合わせを模擬する `65` 件の JSON-RPC リクエスト列を実行し、各メソッドとフェーズの合計、平均、および最大値を取得した。また、テキスト形式に加えて `--profile-json` による単一行 JSON 出力も同一リクエスト数（`total_requests=65`、`typecheck.total_us=6773`）で機能することを確認した。

## 計測結果

### 1. コンパイルパイプライン（`emet build --profile`）

[tests/fixtures/lsp_bench_202.emet](../../tests/fixtures/lsp_bench_202.emet)（`202` 行、トップレベル関数 `100` 本）を Wasm へコンパイルした結果は次のとおりである。

```text
=== Compile Pipeline Profile ===
Frontend Timings (total 6559 us):
  read_and_validate                63 us (  1.0%)
  parse                           251 us (  3.8%)
  module_resolve                    0 us (  0.0%)
  typecheck                      1554 us ( 23.7%)
  mcore_lower_and_opt            1741 us ( 26.5%)
  mcore_ir_encode                 281 us (  4.3%)
  backend_total                  2394 us ( 36.5%)
TypeCheck Profile (modules=1, fun_groups=100, decls=200, total=1489 us):
  std_imports                         0 us (  0.0%)
  type_and_data_kinds                 2 us (  0.1%)
  effect_and_class_collect            0 us (  0.0%)
  defaults_collect                    1 us (  0.1%)
  instances_resolve                   0 us (  0.0%)
  top_sigs_collect                   88 us (  5.9%)
  instance_methods_check              0 us (  0.0%)
  fun_groups_infer                  214 us ( 14.4%)
  main_and_allowed_effects            1 us (  0.1%)
  pattern_exhaustiveness             66 us (  4.4%)
Frontend IR: modules=1, decls=200, mcore_funcs=100, mcore_ctors=7, mcor_bytes=3397 B
  opt_stats: passes=1, dead_lets=0, promoted_thunks=0, folded=0, tail_calls=0
=== Compile Profile (wasm32-unknown-unknown) ===
Pass Timings (total 2320 us):
  frontend_decode                     131 us (  5.6%)
  lower_frontend_core                  99 us (  4.3%)
  specialize_typeclasses               63 us (  2.7%)
  lower_algebraic_effects              13 us (  0.6%)
  thunk_transforms                     66 us (  2.8%)
  simplify_core                      1267 us ( 54.6%)
  erase_dependent_args                  0 us (  0.0%)
  prune_unreachable_funcs              40 us (  1.7%)
  rewrite_non_tail_recursion           37 us (  1.6%)
  ssa_lower_func                       34 us (  1.5%)
  if_convert_diamonds                  11 us (  0.5%)
  licm_ssa                             10 us (  0.4%)
  cse_ssa                             161 us (  6.9%)
  infer_vreg_types                     18 us (  0.8%)
  lower_trampolines                     0 us (  0.0%)
  ir_dumps                              0 us (  0.0%)
  abi_manifest                          0 us (  0.0%)
  backend_codegen                     189 us (  8.1%)
IR Summary: core_funcs=7, ssa_funcs=7, ssa_blocks=7, ssa_insts=20, ssa_terms=7, total_ops=27
Artifact Size: total=2394 B, abi_exports=1, abi_ctors=0, abi_custom_section=35 B
  Wasm Sections (code_funcs=26, code_body_bytes=2029 B): [1] Type 92B, [3] Function 29B, [4] Table 6B, [5] Memory 5B, [6] Global 9B, [7] Export 90B, [9] Element 15B, [10] Code 2064B (86.2%), [11] Data 41B, [0] Custom(mimoid.abi.v1) 35B
```

合わせて、木構造の再帰、相互末尾再帰、遅延サンク、およびコンストラクタを含む小規模ワークロード（`workload.emet`）を Wasm と `aarch64-apple-darwin` オブジェクトの双方へ出力し、フロントエンドとバックエンドの比率を比較した。

- Wasm 出力（`total=6635 B`、`abi_exports=5`、`abi_ctors=2`）：`Frontend Timings` 合計 `3237 us` のうち、`typecheck` が `1345 us`（`41.6%`、`TypeCheck Profile total=1288 us`）、`mcore_lower_and_opt` が `364 us`（`11.2%`）、`mcore_ir_encode` が `72 us`、`backend_total` が `730 us`（`22.6%`、`mimoid` 合計 `700 us` で内訳は `cse_ssa` が `111 us`、`rewrite_non_tail_recursion` が `103 us`、`backend_codegen` が `101 us`、`simplify_core` が `96 us`）であった。`TypeCheck` 内のフェーズは `fun_groups_infer` が `101 us`、`pattern_exhaustiveness` が `40 us`、`type_and_data_kinds` が `11 us`、`top_sigs_collect` が `11 us` であった。
- `aarch64-apple-darwin --emit obj` 出力（`total=10760 B`、`.text=6472 B` のうち `cps_tramp` が `3056 B` で `47.2%`、`runtime_or_entry` が `1848 B`、`adapter` が `548 B`、`user` が `532 B`、`direct_rec` が `488 B`）：`Frontend Timings` 合計 `3936 us` のうち、`typecheck` が `2149 us`（`54.6%`、`TypeCheck total=1933 us`）、`mcore_lower_and_opt` が `441 us`、`backend_total` が `876 us`（`mimoid` 合計 `845 us` で内訳は `backend_codegen` が `340 us`、`cse_ssa` が `106 us`、`simplify_core` が `84 us`）であった。

### 2. 静的検査とフォーマッタ（`emet lint` および `emet fmt --check`）

[stdlib](../../stdlib) 配下 `55` ファイルを一括処理した際の計測結果は次のとおりである。

```text
=== Lint Profile (files=55, projects=0, diagnostics=52, total=14278 us) ===
  discovery                     349 us (  2.4%)
  parse                         967 us (  6.8%)
  typecheck_total              6558 us ( 45.9%)
  scope_resolve                1844 us ( 12.9%)
  scope_lint                     26 us (  0.2%)
  format_diagnostics             74 us (  0.5%)
TypeCheck Profile (modules=55, fun_groups=84, decls=576, total=6558 us):
  std_imports                       104 us (  1.6%)
  type_and_data_kinds                18 us (  0.3%)
  effect_and_class_collect          166 us (  2.5%)
  defaults_collect                    1 us (  0.0%)
  instances_resolve                   3 us (  0.0%)
  top_sigs_collect                  565 us (  8.6%)
  instance_methods_check              3 us (  0.0%)
  fun_groups_infer                 1066 us ( 16.3%)
  main_and_allowed_effects            4 us (  0.1%)
  pattern_exhaustiveness            445 us (  6.8%)
=== Fmt Profile (files=55, changed=5, check=true, total=8245 us) ===
  discovery               341 us (  4.1%)
  read                   1087 us ( 13.2%)
  parse                  1007 us ( 12.2%)
  format                 1713 us ( 20.8%)
  verify                 3794 us ( 46.0%)
  write                     0 us (  0.0%)
```

### 3. LSP サーバー（`emet lsp --stdio --profile`）

[tests/fixtures/lsp_bench_202.emet](../../tests/fixtures/lsp_bench_202.emet) を開き、`didChange`、`semanticTokens/full`、`hover`、および `completion` を各 `15` 回連続実行した計 `65` リクエストのプロファイルは次のとおりである。単一イベントの絶対時間は [ADR 0030](../adr/0030-lsp-and-ci-performance-budgets.md) で定めた `16` ms 予算を下回っている（[docs/budgets.md](../budgets.md)）。

```text
=== LSP Profile (requests=65) ===
Methods:
  exit                             count=   1 total=       0 us avg=      0 us max=       0 us
  initialize                       count=   1 total=      10 us avg=     10 us max=      10 us
  initialized                      count=   1 total=       0 us avg=      0 us max=       0 us
  shutdown                         count=   1 total=       0 us avg=      0 us max=       0 us
  textDocument/completion          count=  15 total=     926 us avg=     61 us max=      87 us
  textDocument/didChange           count=  15 total=   12153 us avg=    810 us max=    1045 us
  textDocument/didOpen             count=   1 total=    2549 us avg=   2549 us max=    2549 us
  textDocument/hover               count=  15 total=      67 us avg=      4 us max=      26 us
  textDocument/semanticTokens/full count=  15 total=    2263 us avg=    150 us max=     176 us
Phases:
  utf16_index                    62 us
  scan_tokens                   468 us
  recover_prefix               2438 us
  workspace_analysis              0 us
  scope_resolve                1898 us
  diagnostics_format              0 us
  semantic_tokens              2254 us
  hover                          62 us
  completion                    921 us
  json_serialize                753 us
TypeCheck Profile (modules=16, fun_groups=1600, decls=3200, total=6904 us):
  std_imports                         0 us (  0.0%)
  type_and_data_kinds                 2 us (  0.0%)
  effect_and_class_collect            1 us (  0.0%)
  defaults_collect                   15 us (  0.2%)
  instances_resolve                   0 us (  0.0%)
  top_sigs_collect                 1009 us ( 14.6%)
  instance_methods_check              0 us (  0.0%)
  fun_groups_infer                 2843 us ( 41.2%)
  main_and_allowed_effects            2 us (  0.0%)
  pattern_exhaustiveness            768 us ( 11.1%)
```

### 4. CEK 評価器とテスト実行（`emet repl --profile` および `emet test --profile`）

REPL で `main` と `thunkUser 8` を評価した結果、および `fib` を実行する `sample_test.emet` で `emet test --no-history --profile` を実行した結果は次のとおりである。

```text
=== Eval Profile (total=4341 us) ===
Functions:
  sumTree                      calls=    254 tail=      2 self=    1284 us ( 29.6%) total=    3483 us
  isOdd                        calls=   1000 tail=   1000 self=    1101 us ( 25.4%) total=    1101 us
  isEven                       calls=   1002 tail=   1000 self=    1098 us ( 25.3%) total=    1098 us
  mkTree                       calls=    254 tail=      0 self=     808 us ( 18.6%) total=     808 us
  main                         calls=      1 tail=      1 self=      19 us (  0.4%) total=    2260 us
  thunkUser                    calls=      2 tail=      1 self=      18 us (  0.4%) total=     826 us
  __emet_doctest_expr__        calls=      2 tail=      0 self=       8 us (  0.2%) total=       8 us
  useLazy                      calls=      1 tail=      0 self=       3 us (  0.1%) total=       3 us
Thunks: created=6, forced=6, memo_hits=3, force_us=4292
```

`emet test sample_test.emet --no-history --profile` の実行では、`Test Run Profile (files=1, cases=2, passed=2, failed=0, skipped=0, list_only=false, total=19346 us)` の内訳が `discovery 10 us`、`parse 40 us`、`typecheck_total 1198 us (6.2%)`、`tree_build 9 us`、`execution 17897 us (92.5%)` となった。あわせて出力された `Eval Profile (total=28426 us)` では、`fib` が `calls=11554`、`tail=2`、`self=28397 us (99.9%)` を占めた。

## ソースコード照合による主なボトルネック

実測値と実装を照合した結果、`emet` 本体側の主なボトルネックは次の `5` 点に集約される。

### 1. `TypeEnv::new` による組み込み環境毎回の深い複製（[src/typesys.rs](../../src/typesys.rs)）

単一モジュール（`lsp_bench_202.emet`）の型検査 `1489 us` のうち `10` 個の計測フェーズ合計は `373 us` に留まり、残り `1116 us`（約 `75.0%`）がフェーズ外に費やされている。`stdlib` `55` ファイル一括 lint でも、型検査 `6558 us` に対してフェーズ合計は `2375 us` であり、残り `4183 us`（約 `63.8%`）が同様にフェーズ外となっている。

[src/typesys.rs](../../src/typesys.rs)（`946-1190` 行）を確認すると、`TypeEnv::new`（`961-967` 行）がプロセス内 1 回構築の `BASE_ENV`（組み込み型、コンストラクタ、19 種の型クラス、ホストおよびテストエフェクト、ならびに標準ライブラリのプレリュード型スキームを含む複数の `BTreeMap`）をモジュール検査のたびに丸ごと `clone()` していることが確認できる。モジュール内で追加および上書きされる項目だけをローカルな差分マップに持ち、不変基盤テーブルを参照共有する構造へ改めることで、この初期化コストを大幅に削減できる見込みである。

### 2. フォーマッタ自己検証 `verify_formatted_output` の重複解析（[src/fmt.rs](../../src/fmt.rs)）

`emet fmt --check stdlib`（`55` ファイル、変更対象 `5` ファイル、計 `8245 us`）では、`verify` が `3794 us`（`46.0%`）を占め、整形本体 `format`（`1713 us`、`20.8%`）の `2` 倍以上を要している。

[src/fmt.rs](../../src/fmt.rs)（`62-92` 行および `1239-1280` 行）を確認すると、`format_source_profiled` は `formatted == normalized`（無変更の `50` ファイル）である場合も含め、すべてのファイルで `verify_formatted_output` を呼び出している。さらに `verify_formatted_output` は出力文字列 `formatted` の再パースに加え、直前のトークン化済み入力を再利用せず `normalized_non_trivia_tokens` で元の入力と出力の双方を再び字句走査し、元の AST と比較用 AST の双方を複製して正規化している。整形結果が正規化済み入力と一致する場合に検証を短絡し、差分がある場合も既存 AST とトークン列を再利用することで、`verify` のコストを抑えられる。

### 3. `mCore` 降下および最適化の毎回再構築と部分木走査（[src/compiler/mcore.rs](../../src/compiler/mcore.rs)）

`100` 関数を含む [tests/fixtures/lsp_bench_202.emet](../../tests/fixtures/lsp_bench_202.emet) のコンパイルでは、`mcore_lower_and_opt` が `1741 us`（`26.5%`）となり、`typecheck`（`1554 us`、`23.7%`）を上回った。最適化統計（`dead_lets=0, promoted_thunks=0, folded=0, tail_calls=0`）が示すとおり、最適化による書き換えが 1 件も発生しない入力でもこれだけの時間を使っている。

[src/compiler/mcore.rs](../../src/compiler/mcore.rs) を確認すると、`lower_modules_to_mcore`（`629-684` 行）は呼び出しのたびに `default_op_to_effects()`（`1048-1058` 行）と `default_ctors()`（`1060-1080` 行）の `BTreeMap` を一から構築している。また `optimize_mcore`（`2663-2684` 行）は各パスで `func.body.clone()` を確保したうえで、`Let` ごとの部分木自由変数走査 `!expr_mentions_var` と別パスの `count_tail_calls` 走査を実行している。固定テーブルの静的共有、所有権移動によるボディ複製回避、およびボトムアップ走査への統合が有効である。

### 4. LSP における構文回復と `semanticTokens/full` の毎回再計算（[src/lsp.rs](../../src/lsp.rs)）

LSP `65` リクエストのフェーズ別時間では、`utf16_index`（`62 us`）や `hover`（`62 us`）がすでに十分に小さい一方、`recover_prefix` が `2438 us`、`semantic_tokens` が `2254 us`、`scope_resolve` が `1898 us` を占めた。

[src/lsp.rs](../../src/lsp.rs) を確認すると、`recover_parsed_prefix`（`286-296` 行）は入力の構文状態によらず解析処理を実行し、`handle_semantic_tokens_full`（`1386-1424` 行）は同一文書リビジョンのまま再度 `textDocument/semanticTokens/full` が呼ばれても毎回 `collect_semantic_tokens_cached`（`BTreeMap<ByteRange, u32>` の構築と全トークン走査）および UTF-16 符号化をやり直している（[DocumentState](../../src/lsp.rs#L396-L410) に確定済み意味トークン列を保持していない）。`didChange` で保持済みのトークン流用や `semanticTokens` キャッシュにより、再問い合わせと編集時オーバーヘッドを削減できる。

### 5. CEK 評価器の呼び出しごとの環境 `BTreeMap` 確保（[src/eval.rs](../../src/eval.rs)）

`sample_test.emet` の `fib` は `11554` 回の呼び出しで `28397 us`（`1` 呼び出しあたり約 `2.46 us`）、`repl` ワークロードの `isEven`/`isOdd` も約 `1.10 us` / 呼び出しを要している。

[src/eval.rs](../../src/eval.rs) を確認すると、関数等式照合 `step_match_eqs`（`3857-3915` 行）および分岐照合 `step_match_case`（`3917-3945` 行）は、毎回の呼び出しやパターン照合のたびに `combined_bindings` 等の `BTreeMap<String, RuntimeVal>` を生成し、`Env::scope`（`280-286` 行）で `Rc<EnvNode::Scope>` をヒープ確保するとともに、`EqBody::Simple` の `e.node.clone()`（式 AST の複製）を実行している。変数を束縛しない場合の親 `Env` 直接再利用や、少数引数向けの軽量フラット束縛フレーム導入により、実行時割り当てを削減できる。

### 補足：バックエンド側（`tett23/mimoid`）への切り分け

`lsp_bench_202.emet` の Wasm コンパイルでは `mimoid` 側の `simplify_core` がバックエンド総時間 `2320 us` 中 `1267 us`（`54.6%`）を占めた。これは [tests/fixtures/lsp_bench_202.emet](../../tests/fixtures/lsp_bench_202.emet) のような `100` 関数モジュールの単純簡約における外部クレート `mimoid` 側の特性を示しており、`emet` 本体側のリファクタリングとは対象リポジトリが分かれる。

## 最適化後の比較計測（[ADR 0040](../adr/0040-frontend-formatter-eval-and-lsp-optimizations.md) 実装後）

[ADR 0040](../adr/0040-frontend-formatter-eval-and-lsp-optimizations.md) の 5 本柱を実装したリリースバイナリ（`./target/release/emet`）について、同一条件で事後計測を行い、基準値と比較した。
全経路で意味論、診断、出力 `MCOR` バイト列（`3397 B`）、最適化統計（`passes=1, dead_lets=0, promoted_thunks=0, folded=0, tail_calls=0`）、および Wasm 成果物サイズ（`2394 B`）は完全に一致し、対象の全指標が改善した。

### 比較サマリ（基準値 vs 最適化後）

| 計測対象 | 指標 | 基準値 | 最適化後 | 変化 |
| --- | --- | --- | --- | --- |
| `emet build lsp_bench_202.emet --profile`（定常実行） | `Frontend Timings total` | `6559 us` | `5402 us` | `-17.6%` |
| `emet build lsp_bench_202.emet --profile`（定常実行） | `typecheck` | `1554 us` | `1429 us` | `-8.0%` |
| `emet build lsp_bench_202.emet --profile`（定常実行） | `mcore_lower_and_opt` | `1741 us` | `1672 us` | `-4.0%` |
| `emet lint stdlib --profile`（`55` ファイル） | `total` | `14278 us` | `9968 us` | `-30.2%` |
| `emet lint stdlib --profile`（`55` ファイル） | `typecheck_total` | `6558 us` | `4271 us` | `-34.9%` |
| `emet fmt --check stdlib --profile`（`55` ファイル、`changed=5`） | `total` | `8245 us` | `5741 us` | `-30.4%` |
| `emet fmt --check stdlib --profile`（`55` ファイル、`changed=5`） | `verify` | `3794 us` | `1188 us` | `-68.7%` |
| `emet lsp --stdio --profile`（`65` 件、編集および各 `15` 回） | `textDocument/didChange` 合計（平均） | `12153 us`（`810 us`） | `10644 us`（`709 us`） | `-12.4%` |
| `emet lsp --stdio --profile`（`65` 件、編集および各 `15` 回） | `textDocument/semanticTokens/full` 合計（平均） | `2263 us`（`150 us`） | `2025 us`（`135 us`） | `-10.5%` |
| `emet lsp --stdio --profile`（未編集 `15` 回連続キャッシュヒット） | `textDocument/semanticTokens/full` 合計（平均） | `2263 us`（`150 us`） | `973 us`（`64 us`） | `-57.0%` |
| `emet test --no-history --profile`（`fib` `calls=11554`） | `fib` `self`（`1` 回あたり） | `28397 us`（`2.46 us`） | `23497 us`（`2.03 us`） | `-17.3%` |
| `emet test --no-history --profile`（木構造および相互末尾再帰） | `sumTree` `self`（`254` 回と `255` 回） | `1284 us` | `844 us` | `-34.3%` |
| `emet test --no-history --profile`（木構造および相互末尾再帰） | `mkTree` `self`（`254` 回と `255` 回） | `808 us` | `558 us` | `-30.9%` |

### 予算検証結果（`scripts/ci/validate-budgets.sh`）

[docs/budgets.md](../budgets.md) に定める 5 予算すべてを通過した。

- LSP `didChange` 応答時間：`0.755` ms（`<= 16` ms）
- LSP `semanticTokens/full` 応答時間：`0.141` ms（`<= 16` ms）
- LSP `hover` 応答時間：`0.018` ms（`<= 16` ms）
- LSP `completion` 応答時間：`0.087` ms（`<= 16` ms）
- プルリクエスト CI 所要時間（模擬入力 `p95`）：`300` s（`<= 300` s）

## 最適化後の比較計測（[ADR 0041](../adr/0041-cek-eval-non-cloning-ir-and-env-cache.md) 実装後）

[ADR 0041](../adr/0041-cek-eval-non-cloning-ir-and-env-cache.md) を実装したリリースバイナリ（`./target/release/emet`）について、同一ワークロード（`sample_test.emet` の `emet test --no-history --profile`、および `workload.emet` を取り込んだ `emet repl --profile` での `main` と `thunkUser 8` 評価）で事後計測を行い、基準値および [ADR 0040](../adr/0040-frontend-formatter-eval-and-lsp-optimizations.md) 時点と比較した。
その結果、`fib`（`11554` 回呼出）と `workload.emet` の各関数の評価時間がすべて有意に短縮され、かつ IR 変換に伴うフロントエンドおよびテスト木構築（`typecheck_total` と `tree_build`）の遅延増加は生じなかった。

### 比較サマリ（基準値 vs [ADR 0040](../adr/0040-frontend-formatter-eval-and-lsp-optimizations.md) vs [ADR 0041](../adr/0041-cek-eval-non-cloning-ir-and-env-cache.md)）

| 計測対象 | 指標 | 基準値（[ADR 0039](../adr/0039-builtin-pipeline-lsp-and-eval-profiler.md)） | [ADR 0040](../adr/0040-frontend-formatter-eval-and-lsp-optimizations.md) 時点 | [ADR 0041](../adr/0041-cek-eval-non-cloning-ir-and-env-cache.md) 実装後 | 基準値比 |
| --- | --- | --- | --- | --- | --- |
| `emet test sample_test.emet --no-history --profile`（既定並列、`fib` `calls=11554`） | `fib` `self`（`1` 回あたり） | `28397 us`（`2.46 us`） | `23497 us`（`2.03 us`） / `19080 us`（`1.65 us`） | `12169 us`（`1.05 us`） | `-57.1%` |
| `emet test sample_test.emet --no-history --jobs 1 --profile`（単一スレッド、`fib` `calls=11554`） | `fib` `self`（`1` 回あたり） | `28397 us` | `19080 us` | `8199 us`（`0.71 us`） | `-71.1%` |
| `emet test sample_test.emet --no-history --profile`（起動および検査） | `typecheck_total` / `tree_build` | `1198 us` / `9 us` | 未計測 | `1031 us` / `8 us` | `-13.9%` / `-11.1%` |
| `emet repl --profile`（`workload.emet`、`main` と `thunkUser 8`） | `Eval Profile total` | `4341 us` | 未計測 | `2785 us` | `-35.8%` |
| `emet repl --profile`（`workload.emet`、`sumTree` `calls=254`） | `sumTree` `self` | `1284 us` | `844 us` | `891 us`（定常 `891` から `982 us`） | `-30.6%` |
| `emet repl --profile`（`workload.emet`、`mkTree` `calls=254`） | `mkTree` `self` | `808 us` | `558 us` | `338 us` | `-58.2%` |
| `emet repl --profile`（`workload.emet`、`isEven` `calls=1002`） | `isEven` `self` | `1098 us` | 未計測 | `747 us` | `-32.0%` |
| `emet repl --profile`（`workload.emet`、`isOdd` `calls=1000`） | `isOdd` `self` | `1101 us` | 未計測 | `686 us` | `-37.7%` |

なお、`emet repl --profile < repl_workload.txt` でも `fib`（`10334` 呼出）の `self` は `7380 us`（`0.71 us` / 呼出）であり、サンク統計は `created=2, forced=2, memo_hits=1` となった。
