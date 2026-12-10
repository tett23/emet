# ADR 0039: Emet 組み込みプロファイラ（コンパイルパイプライン、LSP 解析、および CEK 評価器）

Status: accepted-pending

## 文脈

これまで `emet` の性能調査では、[LSP 応答性能のプロファイラ計測記録](../research/lsp-profiler-measurements.md) に記録したように macOS の `/usr/bin/sample` など外部サンプリングツールを手動で接続し、サンプリング結果から手作業でボトルネック関数を集計していた。
一方、コンパイラバックエンドの `tett23/mimoid` は `tett23/mimoid ADR 0028` で外部依存ゼロの組み込みプロファイラ（`CompileOptions::enable_profiling` および `CompileOutput::profile`）を導入し、[ADR 0038](0038-mimoid-head-sync-and-compile-options.md) の追従によって `emet` からも呼び出せる状態になったが、`emet` 本体は依然として `enable_profiling = false` 固定のままフロントエンドおよび評価器の内訳計測手段を持たない。

そのため、ユーザーがプログラムや処理系自体のボトルネック（構文解析、型およびエフェクト推論、LSP リクエスト処理、CEK 評価器の関数および遅延サンク実行、`MCOR` 生成とバックエンド出力サイズ）を一回の実行で再現性高く把握することが難しい。
本 ADR は、外部クレート依存ゼロおよび既定オフ時のゼロオーバーヘッドを維持したまま、コンパイルパイプライン、LSP およびフロントエンド静的解析、ならびに CEK 評価器の 3 領域を網羅する組み込みプロファイラ、`--profile` と `--profile-json` CLI フラグ、および Rust `emet::embed` 公開 API の設計を定める。

## 調査した事項

現行 `emet` の `main`（`f1f5d16`）における CLI、コンパイルパイプライン、型検査器、LSP、評価器、およびプラットフォーム抽象を調査し、次の一次事実を確認した。

- **CLI サブコマンドと既存の診断および統計境界（[src/lib.rs](../../src/lib.rs)、[src/compiler/mod.rs](../../src/compiler/mod.rs)）**：
  - [src/lib.rs](../../src/lib.rs)（53–62 行目、122–143 行目）は `build`、`test`、`repl`、`lint`、`fmt`、`lsp`、`explain`、および `help` の 8 つのサブコマンドを備えており、`eval` 専用の CLI サブコマンドは存在しない。
  - [src/compiler/mod.rs](../../src/compiler/mod.rs)（40–63 行目、278–309 行目、523–537 行目）は `--dump-mcore`、`--dump-mssa`、および最適化カウンタ `--stats`（[src/compiler/mcore.rs](../../src/compiler/mcore.rs) 436–442 行目の `OptimizationStats` と `mimoid::OptimizationStats`）を標準エラー出力へ出す仕組みを持つが、経過マイクロ秒や規模集計を出す `--profile` および `--profile-json` は存在しない。
- **コンパイルパイプラインと埋め込み API（[src/compiler/mod.rs](../../src/compiler/mod.rs)、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、[src/embed.rs](../../src/embed.rs)）**：
  - [src/compiler/mod.rs](../../src/compiler/mod.rs) の `build_single_file_mcore_ir`（870–881 行目）および `lower_package_to_mcore_with_provider`（889–928 行目）は、ファイル読込と UTF-8 および LF 検証（`validate_source_bytes`）、構文解析（`parse_module`）、パッケージ解決（`resolve_project_with_provider`）、静的検査（`check_module` または `check_project_with_provider`）、`mCore` 降下および最適化（`lower_*` と `optimize_mcore`）、ならびに `MCOR` 直列化（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) 1451–1473 行目の `emit_mcore_ir_from_lowered_with_host`）を経て `mimoid::compile_mcore_binary` または `link_mcore_binaries_with_mimoid` を呼ぶ。
  - [src/embed.rs](../../src/embed.rs) の `EmbedCompileOptions`（198–222 行目）は `target`、`emit`、`optimize`、`tail_call`、`limits`、`host_import_module`、`host_dispatch`、および `symbol_prefix` のみを持ち、`CompiledProgramArtifact`（226–232 行目）は `target`、`artifact`、`wasm`、`mcore_ir`、および `abi` のみを返す。
- **LSP およびフロントエンド静的解析（[src/lsp.rs](../../src/lsp.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/lint.rs](../../src/lint.rs)、[src/fmt.rs](../../src/fmt.rs)、[src/testing/mod.rs](../../src/testing/mod.rs)）**：
  - [src/typesys.rs](../../src/typesys.rs) の `check_module_with_env_repl_and_allowed`（6824–7805 行目周辺）は、標準ライブラリ取り込み（6837–6855 行目）、`type` と `data` の種類検査（6859–7075 行目）、`effect` 収集（7076 行目）、`default` 収集（7293 行目）、`instance` 解決（7317 行目）、最上位 `TypeSig` 収集（7502 行目）、インスタンスメソッド検査（7555 行目）、関数グループ型推論（7590 行目、`check_fun_group_with_ambient_and_allowed` 7810 行目）、および `main` と `allowed_effects` 検査（7719、7751 行目）の 9 段階を持ち、その直後に `check_all_patterns_with_context`（6625、6782 行目）を呼ぶ構造になっている。
  - [src/lsp.rs](../../src/lsp.rs) の `handle_message`（688–771 行目）および `update_document`（858–895 行目）は、JSON-RPC 2.0 を標準入出力でやり取りし（5766–5817 行目の `run_lsp_with_io`）、`Utf16LineIndex::new`、`scan_lossless_tokens`、`recover_parsed_prefix`、`refresh_workspace` / `refresh_standalone` を通じて診断とクエリを処理する。なお、`LSP_HELP`（39–48 行目）、`LINT_HELP`（[src/lint.rs](../../src/lint.rs) 34–48 行目）、`FMT_HELP`（[src/fmt.rs](../../src/fmt.rs) 26–38 行目）、`REPL_HELP`（[src/repl.rs](../../src/repl.rs) 30–40 行目）、および `TEST_HELP`（[src/testing/mod.rs](../../src/testing/mod.rs) 42–63 行目）のいずれも現在 `--profile` と `--profile-json` を受け付けない。
- **CEK 評価器と WASI 向け時刻境界（[src/eval.rs](../../src/eval.rs)、[src/runtime/os.rs](../../src/runtime/os.rs)）**：
  - [src/eval.rs](../../src/eval.rs) の `EvalConfig`（46–70 行目）は `step_limit` や `record_trace` 等を持ち、`EvalStats`（74–79 行目）は `steps`、`tail_calls`、`max_non_tail_depth`、および `trace` のみを記録する。
  - 実行ループ `Machine::run_function`（2369–2445 行目）は、関数起動 `step_invoke_fn`（3437–3463 行目）、非末尾フレーム追加 `push_non_tail_call`（2354–2367 行目）と戻り `Frame::CallReturn`（3714–3718 行目）、サンク強制 `force_or_continue`（2447–2488 行目）と完了 `Frame::ForceThunk`（3719–3738 行目）、ホスト関数呼出 `eval_host_fn_control`（4824–4895 行目）、組み込み関数呼出 `eval_builtin_fn_control`（4907 行目）、ならびに `Expr::Perform`（2913 行目）および `eval_subcall_with_host`（4601 行目）を経由する。
  - [src/runtime/os.rs](../../src/runtime/os.rs)（2461–2474 行目）と [Cargo.toml](../../Cargo.toml)（14 行目）は、`target_os = "wasi"`（`wasm32-wasip1`）で `std::time::Instant` を用いた `staticlib` ビルドに対応済みであり、`tett23/mimoid` 側の `ProfileTimer` は非 WASI `wasm32`（`wasm32-unknown-unknown`）でもパニックしない条件コンパイルを採用している。

## 実装すること

### 1. 共通プロファイラ基盤 `src/profiler.rs` と非パニック時間計測

- [Cargo.toml](../../Cargo.toml) の外部依存を追加せず、新規モジュール `src/profiler.rs`（[src/lib.rs](../../src/lib.rs) に `pub mod profiler;` を公開）を設ける。
- 経過時間計測には `#[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]` で `std::time::Instant` を囲った非パニック `ProfileTimer` を定義し、ホスト OS および `wasm32-wasip1`（`target_os = "wasi"`）ではマイクロ秒単位の単調経過時間 `u64` を返し、非 WASI `wasm32`（`wasm32-unknown-unknown`）ではパニックせず `0` を返す。
- 各プロファイル構造体に対して決定論的なテキスト表出力メソッド `format_report(&self) -> String` と、既存 [src/json.rs](../../src/json.rs) または決定論的整形による単一行 JSON 出力メソッド `to_json_string(&self) -> String` を備え、`--profile` と `--profile-json` が標準エラー出力（`stderr`）へのみ書き出す規則に統一する。
- [src/typesys.rs](../../src/typesys.rs) の `check_module_with_env_repl_and_allowed`（6824 行目周辺）にオプトインの `Option<&mut TypeCheckProfile>` 引数を持つ内部入口を用意し、9 段階および `check_all_patterns_with_context` のフェーズ別経過マイクロ秒と処理件数（`checked_modules`、`checked_fun_groups`、`checked_decls`）を記録する。`None` 指定時はタイマーを生成しない。

### 2. コンパイルパイプラインのプロファイラ（`emet build` と `emet::embed`）

- [src/compiler/mod.rs](../../src/compiler/mod.rs) の `BuildConfig` に `pub profile: bool` と `pub profile_json: bool`（既定 `false`）を追加し、`run_build_cli` と `BUILD_HELP` で `--profile` および `--profile-json` を受け付ける。
- [src/embed.rs](../../src/embed.rs) の `EmbedCompileOptions`（198 行目）に `pub enable_profiling: bool`（既定 `false`）を追加し、`CompiledProgramArtifact`（226 行目）に `pub profile: Option<CompilePipelineProfile>` を追加する。
- `CompilePipelineProfile` には次の 3 群を収める。
  - `frontend_timings_us: FrontendBuildTimingUs`：ソース読込と検証（`read_and_validate_us`）、構文解析（`parse_us`）、モジュール解決（`module_resolve_us`）、型と網羅性の検査（`typecheck_us`、内訳 `TypeCheckProfile` を含む）、`mCore` 降下と最適化（`mcore_lower_and_opt_us`）、`MCOR` 直列化（`mcore_ir_encode_us`）、`mimoid` 呼び出し（`backend_total_us`）、および全体合計時間（`total_us`）。
  - `frontend_ir: FrontendIrSummary`：`modules_count`、`decls_count`、`mcore_funcs`、`mcore_ctors`、`mcor_bytes`、および [src/compiler/mcore.rs](../../src/compiler/mcore.rs) の `OptimizationStats`。
  - `mimoid: Option<mimoid::CompileProfile>`：内蔵 `mimoid` コンパイル経路（`--emit mcore-ir` および外部ドライバ実行を除く）で `enable_profiling` が有効なとき、`mimoid::CompileOptions::enable_profiling = true` を設定して受け取った `CompileOutput.profile` をそのまま保持する。
- `--emit mcore-ir` 出力時や通常のビルド成果物出力先が `-o -`（`stdout`）であっても、プロファイル出力は必ず `stderr` へ送り、`emit_ir_dumps` は `--dump-mcore` または `--dump-mssa` 指定時のみ有効にする。

### 3. LSP およびフロントエンド静的解析のプロファイラ（`emet lsp`、`emet lint`、`emet fmt`、および `emet test`）

- [src/lsp.rs](../../src/lsp.rs) の `LspServer` に `enable_profiling: bool` と `profile: Option<LspProfile>` を追加し、公開メソッド `set_profiling(&mut self, enabled: bool)`、`profile_report(&self) -> Option<&LspProfile>`、および `reset_profile(&mut self)` を備える。
- `emet lsp` CLI（`LSP_HELP` および `run_lsp_with_io`）に `--profile` と `--profile-json` を追加し、有効時は JSON-RPC の `stdout` 通信を汚さずにセッション終了時（`exit` 通知または入力 EOF）に累積サマリを `stderr` へ出力する。
- `LspProfile` には、`total_requests`、JSON-RPC メソッド別の呼び出し回数と合計時間および最大時間（`methods: BTreeMap<String, MethodProfileEntry>`）、ならびに文書更新と主要問い合わせのフェーズ別累積マイクロ秒（`utf16_index_us`、`scan_tokens_us`、`recover_prefix_us`、`workspace_analysis_us`、`typecheck: TypeCheckProfile`、`scope_resolve_us`、`diagnostics_format_us`、`semantic_tokens_us`、`hover_us`、`completion_us`、`json_serialize_us`）を記録する。
- [src/lint.rs](../../src/lint.rs)（`LintConfig` と `run_lint_cli`）、[src/fmt.rs](../../src/fmt.rs)（`FmtConfig` と `run_fmt_cli_with_stdin`）、および [src/testing/runner.rs](../../src/testing/runner.rs)（`TestConfig` と `run_test_cli`、テストケース別所要時間および有効時 `EvalProfile` 集計）にも `--profile` と `--profile-json` を追加し、各サブコマンド完了時に `stderr` へそれぞれの段階別時間と件数を出力する。`emet test` で `--list` 指定時も解決時間を計測でき、`--timings-file` の既存バイナリキャッシュ形式（`EMETTIM1`）は変更しない。

### 4. CEK 評価器の実行時プロファイラ（`eval` API、`emet repl`、`emet test`、および `emet::embed`）

- [src/eval.rs](../../src/eval.rs) の `EvalConfig`（46 行目）に `pub enable_profiling: bool`（既定 `false`）を追加し、`EvalStats`（74 行目）に `pub profile: Option<EvalProfile>`（`Default` は `None`）を追加する。
- `EvalProfile` には決定論的かつ等価比較可能な整数と文字列のみからなる構造（`PartialEq, Eq` 導出維持）として次の項目を記録する。
  - `total_eval_us: u64`、関数ごとの集計 `functions: BTreeMap<String, EvalFnProfile>`（`calls: u64`、`tail_calls: u64`、`self_us: u64`、`total_us: u64`）。
  - 遅延サンク集計 `thunks: ThunkProfile`（`created: u64`、`forced: u64`、`memo_hits: u64`、`force_us: u64`）。
  - エフェクトとホスト呼び出し集計 `effects: BTreeMap<String, EffectProfileEntry>`（`count: u64`、`total_us: u64`）および組み込み関数集計 `builtins: BTreeMap<String, BuiltinProfileEntry>`（`count: u64`、`total_us: u64`）。
- 自己時間と累積時間の計測は、単一の評価開始タイマーに基づく差分累積方式（前回切替経過マイクロ秒と現在経過マイクロ秒の差を課金する方式）と、`Machine::non_tail_depth` 制限および `self.kont`（`ADR 0001 I3`）から独立したシャドウフレーム配列で行う。非末尾呼出と `Frame::CallReturn` のみでフレームを増減させ、末尾呼び出し（`tail == true`）では新しいフレームを積まずにトップフレームの課金対象関数のみを切り替える。再帰呼び出し時の `total_us` 二重加算を防ぐため、進行中関数の入れ子深さ `active_depth` を追跡し、深さが `0` から `1` へ入る時点から `1` から `0` へ抜ける時点までの経過時間だけを加算する。さらに `eval_subcall_with_host` で生成した子 `Machine` の `EvalProfile` を親へ合算する。
- [src/repl.rs](../../src/repl.rs) の `run_repl_with_io` と `run_repl_raw_with_io`（および `REPL_HELP`）に `--profile` と `--profile-json` を追加し、評価ごとの統計を累積してセッション終了時に `stderr` へ出力する（`ReplSession` の各評価呼び出しには既定 `enable_profiling: false` を保ちつつ `--profile` 指定時はセッションの `EvalConfig.enable_profiling = true` とする）。`EmbedEngine::eval_config` 経由の `LoadedProgram::call_function` と `call_function_with_config` では `EvalOutcome.result.stats.profile` から `EvalProfile` をそのまま取得できる。

## 実装しないこと

- C ABI（[src/ffi.rs](../../src/ffi.rs) および [include/emet.h](../../include/emet.h)）の CBOR リクエストおよびレスポンス（`emet_compile_cbor`、`emet_call_cbor`、`emet_ide_query_cbor`）へプロファイル構造体を含める拡張（必要になった時点で別 ADR により定義する）。
- [Cargo.toml](../../Cargo.toml) への外部プロファイリング、時刻、JSON、および並列計測クレートの追加（依存は引き続きゼロ依存の `mimoid` のみに限定する）。
- `--profile` または `--profile-json` 未指定時の既定挙動におけるタイマー取得や統計収集（`ADR 0030` の LSP 16 ms 予算および通常実行性能への退行を許さない）。
- REPL 対話メタコマンド（`:profile` 等）や `emet eval` 新規サブコマンドの追加（本 ADR は既存 8 サブコマンドの `--profile` と `--profile-json` および Rust API に限定する）。
- AOT コンパイル生成済み Wasm やネイティブ実行バイナリ内部への実行時プロファイル計装コード挿入（`mimoid` 側の将来課題とする）。

## 不変条件

- I1: `enable_profiling == false`（および CLI で `--profile` と `--profile-json` 未指定）のとき、生成成果物、`AbiManifest`、`EvalResult` の `value`、`steps`、`tail_calls`、および `max_non_tail_depth`、LSP の JSON-RPC 出力、診断メッセージ、ならびに終了コードは有効化時と完全に一致し、`profile` フィールドは `None` かつプロファイル用 `stderr` 出力も空である。
- I2: `CompilePipelineProfile` の有効化時、`CompiledProgramArtifact.profile` は `Some(...)` となり、通常 Wasm/ネイティブビルドではネストされた `mimoid: Some(CompileProfile)` を含み（`mimoid.artifact.total_bytes == artifact.len()`）、`--profile-json` 出力は `parse_json`（[src/json.rs](../../src/json.rs)）で妥当な単一行 JSON オブジェクトとして復号でき、`stdout` の成果物バイト列へ混入しない。
- I3: `LspProfile` および静的解析プロファイラ有効化時、`TypeCheckProfile` の `checked_modules >= 1` が満たされ、`emet lsp --profile` と `--profile-json` は終了時にのみ `stderr` へ出力して `stdout` の `Content-Length` JSON-RPC ストリームを一切汚さない。
- I4: `EvalProfile` 有効化時、深い相互末尾再帰（`n >= 100,000`）に対してシャドウフレーム数は `max_non_tail_depth` 以下に有界のまま完了し、全関数の `self_us` の総和は `total_eval_us` 以下（単一基準タイマーの差分累積により非負整数整合）となり、直接再帰および相互再帰でも `total_us <= total_eval_us`（非二重計上）、ならびに `thunks.forced <= thunks.created` が成立する。
- I5: [Cargo.toml](../../Cargo.toml) は引き続き `mimoid`（`default-features = false`）のみに依存し、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings` および `cargo build --target wasm32-wasip1 --lib --locked` が警告とエラーなしで `libemet.a` を生成し、非 WASI `wasm32` でも `ProfileTimer` がパニックせず `0` を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `enable_profiling = false` で `build`、`lsp`、`lint`、`fmt`、`test`、および `call_function` を実行 | すべての `profile` が `None` となり、出力、`steps`、`tail_calls`、および `max_non_tail_depth` が不変である | I1 |
| `emet build`（Wasm と `--emit mcore-ir`）および `LoadedProgram::compile` で `enable_profiling = true` | `stdout` に混入せず `stderr` へ単一行 JSON または表を出し、Wasm 時は `mimoid` 側の `CompileProfile` を内包する | I2 |
| `emet lsp --profile-json` で `didOpen`、`didChange`、`semanticTokens/full`、`hover`、`completion`、`exit` を実行 | `stdout` は有効な LSP レスポンスのみを返し、`stderr` の単一行 JSON にメソッド別回数と `typecheck` 内訳が出力される | I3 |
| 相互末尾再帰 `100,000` 回、`where` / `lazy` サンクの複数回参照、および `HostModuleSpec` とエフェクト呼出を `EvalConfig { enable_profiling: true, .. }` で実行 | 停止せずに完走し、`sum(self_us) <= total_eval_us`、`total_us <= total_eval_us`、`memo_hits >= 1`、およびホストとエフェクト記録が成立する | I4 |
| `wasm32-wasip1` staticlib ビルド、静的 `musl` 契約、および非 WASI `wasm32` 向け `ProfileTimer` 単体確認 | `Cargo.toml` 依存は `mimoid` のみで、`libemet.a` が警告なしで生成され、`ProfileTimer` が非パニックで動作する | I5 |

## 受けいれ条件

- A1: `cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings`、および `cargo build --target wasm32-wasip1 --lib --locked` がすべて警告およびエラーなしで通過する。
- A2: 新設統合テスト `tests/adr0039.rs` および既存全テストスイート（`cargo test --locked --all-targets`）が通過し、リリースバイナリによる LSP 16 ms 予算および模擬 PR CI 300 s 予算（`scripts/ci/validate-budgets.sh`、`ADR 0030`）がすべて余裕を持って満たされる。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および必要に応じて [docs/research/cli-specification-proposal.md](../research/cli-specification-proposal.md) を更新し、`adr-guard`、リンク検査、および翻訳整合検査が通過する。

## テスト設計

- 統合テスト `tests/adr0039.rs` を先に失敗する形で書いてから実装する。テスト識別子名は次のとおりとする。
  - `adr0039_i1_profiling_disabled_returns_none_and_preserves_outputs`（`build`、`lint`、`fmt`、`lsp`、`repl`、および `eval` API で既定オフ時の完全同値性と `None` を検証）
  - `adr0039_i2_build_and_embed_profiler_integrates_frontend_and_mimoid_profile`（`emet build --profile` / `--profile-json`、`-o -` 非混入、`LoadedProgram::compile` の `CompilePipelineProfile` とネスト `mimoid::CompileProfile` 一致、`--emit mcore-ir` 境界を検証）
  - `adr0039_i3_lsp_lint_fmt_test_profiler_reports_phases_and_preserves_stdio_lsp`（`emet lsp --profile-json`、`LspServer::set_profiling` のメソッド記録と `TypeCheckProfile` 9 段階とクエリ内訳、および `lint` / `fmt` / `test` のプロファイル出力を検証）
  - `adr0039_i4_eval_profiler_tracks_self_total_thunks_effects_and_deep_tail_rec`（相互末尾再帰 `100,000` 回、`where`/`lazy` メモ化ヒット、ホストとエフェクト計測、ならびに子 `Machine` 合算と非二重計上を検証）
  - `adr0039_i5_wasi_staticlib_musl_and_zero_extra_deps_preserved`（`Cargo.toml` 依存維持、`wasm32-wasip1` `libemet.a` 生成と非パニック `ProfileTimer` 境界を検証）
  - `adr0039_a1_a2_all_cli_subcommands_help_and_lsp_budget_preserved`（6 サブコマンドの `--help` 記載と `--profile-json` 妥当性および `ADR 0030` 予算整合を検証）
  - `adr0039_a3_docs_specifications_readme_and_adr_links_synced`（`ADR 0039` の `Status: accepted`、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の同期を検証）
- 手動確認（実装後）：リリースバイナリ `./target/release/emet` を用いて `tests/fixtures/lsp_bench_202.emet` に対し `emet build`、`emet lint`、および `emet lsp --profile-json` を実機実行し、プロファイル JSON とテキスト表が意図どおり出力され、`scripts/ci/validate-budgets.sh` が `16` ms 以下を保つことを確認する。

## トレードオフ

- `build`、`lsp`、`lint`、`fmt`、`test`、および `repl` それぞれに `--profile` と `--profile-json` を組み込むことで、既存スクリプトのサブコマンド構造を変えずにそのまま計測を有効化できる一方、各 CLI 引数パーサに共通オプション解析を追加する必要がある（共通ヘルパ関数を `src/profiler.rs` に置くことで重複を防ぐ）。
- CEK 評価器のシャドウフレームを正規継続スタック `self.kont` から分離し、末尾呼び出し時にトップフレームのみを書き換える方式にすることで、深い末尾再帰でもプロファイラによるメモリ増大やスタック溢れが起きない反面、相互末尾再帰チェーンの中間呼び出し経路の呼び出し木エッジまでは保持せず関数単位の `calls`、`tail_calls`、`self_us`、および非末尾再帰起点 `total_us` へ集約する。
- C ABI（[src/ffi.rs](../../src/ffi.rs)）へのプロファイル露出を今回見送り Rust `emet::embed` API までにとどめることで、`tett23/golem` との CBOR ABI 契約を変えずに本体プロファイラを先行投入でき、C ABI 拡張はホスト要件が固まった段階で別 ADR により安全に追加できる。

## 参考文献

- [LSP 応答性能のプロファイラ計測記録](../research/lsp-profiler-measurements.md)
- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0008: 本体統合の標準テストライブラリ、`emet test`、およびバイナリ実行履歴最適化](0008-integrated-testing-library-and-parallel-runner.md)
- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- [ADR 0030: LSP 応答予算（16 ms）と PR CI 予算（300 s）の設定および非破壊高速化](0030-lsp-and-ci-performance-budgets.md)
- [ADR 0038: `mimoid` HEAD（`ADR 0026`–`ADR 0032`）への追従および `CompileOptions` 構築更新](0038-mimoid-head-sync-and-compile-options.md)
- `tett23/mimoid` `docs/adr/0028-builtin-compile-ir-and-size-profiler.md`（`840acc992e32eb277ff0b87a64a1049c68bde672`）
