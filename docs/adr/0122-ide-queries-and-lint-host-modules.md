# ADR 0122: IDE クエリと lint への host_modules および allowed_effects 伝播

Status: accepted

## 文脈

`EmbedEngine` は `register_host_module`（および C ABI の `emet_engine_register_host_module_cbor`）で登録した `host_modules` と、`EvalConfig` の `allowed_effects` および `closure_only` を保持している（[src/embed.rs](../../src/embed.rs) 337–341 行）。
`EmbedEngine::load_project` はこれらを型検査へ渡している（[src/embed.rs](../../src/embed.rs) 458–467 行）。

一方、`emet_ide_query_cbor` の `dispatch_ide_query`（[src/ffi.rs](../../src/ffi.rs) 863–964 行）では、`kind = "lint"` が `lint_project(&files)` を呼び出し、`engine.host_modules()`、`req.get("allowed_effects")`、および `req.get("closure_only")` を捨てている（[src/ffi.rs](../../src/ffi.rs) 895–898 行）。
さらに `lint_project_with_provider_and_overlay_profiled` は `check_project_modules_with_provider_overlay_host_options_and_profile(..., &[], false, None, ...)` とハードコードしており（[src/lint.rs](../../src/lint.rs) 144–152 行）、`res.topological_order.is_none()` 時のフォールバック解析（[src/lint.rs](../../src/lint.rs) 161–188 行）や `exports_map` / `external_exports` 構築（[src/lint.rs](../../src/lint.rs) 192–243 行）も `host_modules` を扱わない。
同様に `ScopeResolver::collect_imports` は `resolve_import` のみを使い、`host_modules` を参照しない（[src/scope.rs](../../src/scope.rs) 1007, 1023 行）。

加えて、`semantic_tokens`、`document_symbols`、`hover`、`definition`、`type_definition`、`references`、`completions`、`rename`、`code_actions`、および `inlay_hints`（[src/ffi.rs](../../src/ffi.rs) 899–964 行）はいずれも `open_memory_lsp`（[src/embed.rs](../../src/embed.rs) 1600–1606 行）経由で `LspServer::with_memory_provider` を構築しており、`engine.host_modules()`、`closure_only`、および `allowed_effects` を渡していない。
その結果、`golem_host` や `<GolemFile>` などのホストエフェクトを使う仮想プロジェクトに対して `golem lint` や IDE クエリを実行すると、未解決モジュール（`E03006`）、未解決名/型（`E02102`）、および未解決エフェクト（`E04002`）が誤報告される。

## 実装すること

1. **既存公開 API の後方互換維持**:
   `src/embed.rs` の既存公開関数（`lint_project`、`semantic_tokens`、`document_symbols`、`hover_at`、`definition_at`、`type_definition_at`、`references_at`、`completions_at`、`rename_at`、`code_actions_at`、`inlay_hints_at`）、`src/lint.rs` の `lint_project_with_provider`、および `src/scope.rs` の `resolve_module_scope*` 既存シグネチャは変更しない。
2. **オプション型と内部経路の追加**:
   - `src/typesys.rs` に `check_module_with_host_and_allowed_profiled` を追加し、単一モジュール解析でも `host_modules` と `allowed_effects` を反映する。
   - `src/scope.rs` に `resolve_module_scope_with_deps_rel_and_host` を追加し、`ScopeResolver::collect_imports` で `resolve_import_with_host` を使う。
   - `src/lint.rs` に `lint_project_with_provider_overlay_host_options_profiled` および `lint_project_with_provider_and_host_options` を追加する。`check_project_modules_with_provider_overlay_host_options_and_profile` に `host_modules`、`closure_only`、`allowed_effects` を渡し、`res.topological_order.is_none()` フォールバック、`exports_map` / `external_exports`、およびスコープ解決にも `host_modules` を反映する。
   - `src/lsp.rs` の `LspServer` に `host_modules`、`closure_only`、`allowed_effects` の保持と `set_host_options` を追加し、`refresh_workspace`（通常経路と構文エラー回復経路）および `refresh_standalone` で反映する。
   - `src/embed.rs` に `IdeQueryOptions`（`host_modules`、`closure_only`、`allowed_effects`）と各 `*_with_options` 内部ヘルパーを追加し、`open_memory_lsp_with_options` で `LspServer::set_host_options` を呼び出す。
3. **`dispatch_ide_query` での伝播**:
   - `src/ffi.rs` の `dispatch_ide_query` で `parse_eval_config(req, engine.eval_config())` を用いて `closure_only` と `allowed_effects`（省略時は `engine.eval_config()` の値、既定は `false` と `None`）を求め、`engine.host_modules()` とあわせて `"lint"` および全 LSP 経由 IDE クエリ（`semantic_tokens`、`document_symbols`、`hover`、`definition`、`type_definition`、`references`、`completions`、`rename`、`code_actions`、`inlay_hints`）へ渡す。

## 実装しないこと

- `format`、`annotations`、`imports`、`explain` の振る舞い変更（構文のみ、または診断レジストリ参照のみのため）。
- `exports` 問い合わせのシグネチャおよび返却形式変更（[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) 通り）。
- `golem` 側 `Golem.Emet.Embed` の変更（別リポジトリで追従する）。

## 不変条件

- `I1`: `host_modules`（例: `golem_host` と `<GolemFile>`）を登録した `EmetEngine` に対し、`emet_ide_query_cbor` の `kind = "lint"` を仮想プロジェクト（`emet.toml` + `deps/golem/` + ユーザーファイル）へ実行したとき、`E03006`、`E02102`、`E04002` を出さない。
- `I2`: 同じ仮想プロジェクトに未使用変数などの実際の lint 警告（`E07102` など）や型エラーがあるとき、`kind = "lint"` はそれらを引き続き報告する。
- `I3`: `hover`、`definition`、`type_definition`、`references`、`completions`、`document_symbols`、`semantic_tokens`、`rename`、`code_actions`、および `inlay_hints` も `engine.host_modules()` を受け取って動作し、ホスト依存プロジェクトのシンボルを解決できる。
- `I4`: `req.get("allowed_effects")`（省略時は `engine.eval_config().allowed_effects`）を指定したとき、許可外エフェクトに対して `E04010` が報告され、許可内エフェクトは通る。
- `I5`: 循環依存や未解決モジュールにより `res.topological_order.is_none()` となった場合でも、フォールバック解析および `exports_map` / スコープ解決は `host_modules` を無視しない。
- `I6`: 既存の公開関数シグネチャ（`lint_project`、`lint_project_with_provider`、`semantic_tokens` 等）は後方互換を維持する。

### 境界入力表

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `golem_host` 登録済み、`deps/golem/` 経由または直接 `import golem_host`、`kind = "lint"`、`allowed_effects` 省略 | `E03006`/`E02102`/`E04002` なし | `I1` |
| 上記プロジェクトに未使用変数 `unused` を追加 | `E07102` を報告しつつ `E03006`/`E02102`/`E04002` なし | `I2` |
| `golem_host` 登録済みプロジェクトに対する `hover`、`definition`、`completions`、`document_symbols`、`semantic_tokens`、`inlay_hints` 等 | ホスト依存モジュールとローカル定義を解決し、正常な結果を返す | `I3` |
| `<GolemFile>` 使用モジュールに対し `allowed_effects: ["GolemFile"]` vs `allowed_effects: ["Other"]` | 前者は `E04010` なし、後者は `E04010` を報告 | `I4` |
| 循環または未解決モジュールを含むが別ファイルが `import golem_host` するプロジェクト | `golem_host` に対する `E02102`/`E04002` や誤った未使用 import を出さない | `I5` |

## 受けいれ条件

- `A1`: `tests/adr0122.rs` の全テストが通過し、`I1` から `I5` を検証する。
- `A2`: `cargo test --locked --lib --bins --examples --benches` および関連結合テスト（`adr0033`、`adr0034`、`adr0035`、`adr0080`）が回帰なく通過する。
- `A3`: `cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、および `adr-guard` が通過する。
- `A4`: `docs/specifications.md` が最新の振る舞いに更新されている。

## テスト設計

結合テストを `tests/adr0122.rs` に追加する。

- `adr0122_i1_i2_lint_resolves_host_modules_and_reports_real_warnings`: `golem_host`（不透明型、関数、`<GolemFile>` エフェクト）を C ABI で登録し、`emet.toml` + `deps/golem/` + ユーザーファイルで `emet_ide_query_cbor` の `kind = "lint"` を実行し、`E03006`/`E02102`/`E04002` が出ないこと、および未使用パラメータで `E07102` が報告されることを検証する。
- `adr0122_i3_ide_queries_use_host_modules`: 同じ `golem_host` 登録済み `EmetEngine` で `hover`、`definition`、`completions`、`document_symbols`、`semantic_tokens`、`type_definition`、`references`、`rename`、`code_actions`、`inlay_hints` を呼び出し、ホスト関数/型/エフェクトおよびユーザー定義を解決できることを検証する。
- `adr0122_i4_lint_enforces_allowed_effects`: `req` の `allowed_effects` に `["GolemFile"]` を渡したときエラーなし、`["Other"]` または `[]` を渡したとき `E04010` が出ること、さらに `EmbedEngine` 側の `eval_config.allowed_effects` が `req` 省略時にも引き継がれることを検証する。
- `adr0122_i5_topological_fallback_preserves_host_modules`: 未解決モジュールにより `res.topological_order.is_none()` になるプロジェクトで `import golem_host` を含むファイルを lint し、ホスト由来の誤った `E02102`/`E04002`/`E07101` が出ないことを検証する。

## トレードオフ

`dispatch_ide_query` で既存の `parse_eval_config` を再利用するため、エンジン既定の `allowed_effects` とリクエスト側の `allowed_effects` の解決規則が `emet_load_memory_project` と一致する。
一方で、`req` に `"allowed_effects": null` を明示した場合もエンジン既定値が維持される点は `emet_load_memory_project` と同じ制約である。
`lint_project_with_provider_overlay_host_options_profiled` の引数数は増えるが、既存の `typesys.rs` の命名規約と揃えており、公開シグネチャへの破壊的変更を避けられる。

## 参考文献

- `tett23/emet`（`9ba0fe7`）: `src/ffi.rs:863-964,1279-1292`、`src/lint.rs:144-243`、`src/embed.rs:337-341,458-467,1600-1851`、`src/lsp.rs:480-491,557-570,1056-1277`、`src/scope.rs:308-323,776-795,1004-1042`
- 関連 ADR: [ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md)、[ADR 0034](0034-c-abi-host-module-data-origin-and-explain.md)、[ADR 0035](0035-module-imports-exhaustiveness-and-load-time-effects.md)、[ADR 0080](0080-inlay-type-hints-for-local-binders.md)
