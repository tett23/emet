# ADR 0038: `mimoid` HEAD（`ADR 0026`–`ADR 0032`）への追従および `CompileOptions` 構築更新

Status: superseded [{"part":"実装すること の 1. Cargo.toml、ルート Cargo.lock、および fuzz/Cargo.lock の mimoid 追従","by":["docs/adr/0061-sync-mimoid-head.md"]},{"part":"不変条件 I1 の固定リビジョン","by":["docs/adr/0061-sync-mimoid-head.md"]}]

## 文脈

現行の [Cargo.toml](../../Cargo.toml)（14 行目）、[Cargo.lock](../../Cargo.lock)（15 行目）、および [fuzz/Cargo.lock](../../fuzz/Cargo.lock)（90 行目）は、依存クレート `tett23/mimoid` を `30a6d1ce8483a292af57dcb5aee35ff46f3b9d65`（`tett23/mimoid ADR 0024` および `ADR 0025` 到達時点）に固定している。
その後、`tett23/mimoid` の `origin/HEAD` は `840acc992e32eb277ff0b87a64a1049c68bde672` まで進み、JSON 深さ制限と入力検証強化（`ADR 0026`）、実行時ディスパッチおよび Wasm アロケータの高速化（`ADR 0027`）、組み込みプロファイラ（`ADR 0028`）、到達可能コンストラクタのみの `AbiManifest` 出力（`ADR 0029`）、`mSSA` デッドコード除去と `ValType` 伝播（`ADR 0030`）、シンボル ID インターン化（`ADR 0031`）、および CPS トランポリン継続フレーム統合（`ADR 0032`）が導入された。

このうち `mimoid::CompileOptions` への新規公開フィールド `enable_profiling` 追加により、[src/embed.rs](../../src/embed.rs) の埋め込みコンパイル経路がそのままではコンパイルエラーとなる。
本 ADR は、`tett23/mimoid` の確定リビジョン `840acc992e32eb277ff0b87a64a1049c68bde672` への追従、影響箇所の破壊的変更対処、`fuzz/Cargo.lock` の同期、および更新後の全ターゲット検証契約を定める（採択時に [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md) への補足関係を記録する）。

## 調査した事項

ローカルチェックアウト済みの `tett23/mimoid`（`840acc992e32eb277ff0b87a64a1049c68bde672`）および現行 `emet`（`9118053`）の差分と一時検証環境（プローブ worktree 上のコンパイルとテスト実行）を調査し、次の一次事実を確かめた。

- **`tett23/mimoid` の公開 API、依存関係、および `MCOR` 形式の差分**：
  - `tett23/mimoid` のルート `Cargo.toml`（1–14 行目）は `[dependencies]` が空のまま維持されており、`default = ["emet-frontend"]`、`emet-frontend = []`、および `c-abi = []` の構成も変わっていない。
  - `src/frontend_ir.rs` は `30a6d1ce8483a292af57dcb5aee35ff46f3b9d65` から `840acc992e32eb277ff0b87a64a1049c68bde672` の間で変更されておらず、`MCOR` v1 および v2 のワイヤ形式、`MCORE_BIN_KNOWN_FLAGS_V2`（`0x001F`）、および式タグ `0..=29` に非互換はない。
  - `src/lib.rs` では `CompileOptions`（203–229 行目）に `pub enable_profiling: bool`（`Default` は `false`）が、`CompileOutput`（485–494 行目）に `pub profile: Option<CompileProfile>` がそれぞれ追加された。
    さらに `AbiManifest::from_ssa`（271–302 行目、フィルタは 289–295 行目）は `!mcore::is_internal_ctor_name(name)` および `ssa.reachable_ctors` による選別を行い、到達コード内で参照されない組み込みコンストラクタおよび内部コンストラクタ（`__TrampEnv` 等）を `AbiManifest.ctors` から除外する。
  - `src/profiler.rs`（10–35 行目）の `ProfileTimer` は `#[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]` で `std::time::Instant` を条件コンパイルしており、`wasm32-wasip1`（`target_os = "wasi"`）向け `staticlib` ビルドを阻害しない。
- **`emet` 側のコンパイルエラー、ロックファイル、およびテストへの影響**：
  - [src/embed.rs](../../src/embed.rs) の `EmbedEngine::link_and_compile_mcore_binaries`（729–743 行目）および `LoadedProgram::compile`（853–867 行目）が `..mimoid::CompileOptions::default()` を使わずに `mimoid::CompileOptions` を初期化しているため、`rev` を `840acc992e32eb277ff0b87a64a1049c68bde672` へ変更すると双方で `error[E0063]: missing field 'enable_profiling' in initializer of 'CompileOptions'` が発生する。
    一方、[src/compiler/mod.rs](../../src/compiler/mod.rs) の `mimoid_options_from_build_config`（261–274 行目）はすでに `..mimoid::CompileOptions::default()` を指定しておりエラーにならない。
  - [fuzz/Cargo.lock](../../fuzz/Cargo.lock)（88–90 行目）にも旧リビジョン `30a6d1ce8483a292af57dcb5aee35ff46f3b9d65` の `mimoid` が記録されており、ルート `Cargo.toml` と合わせて `cargo update --manifest-path fuzz/Cargo.toml -p mimoid` で更新できる。
  - [tests/adr0027.rs](../../tests/adr0027.rs) の `adr0027_i1_cargo_mimoid_latest_rev_musl_and_float64_c_abi`（70 行目）は旧リビジョンを `expected_rev` として固定検証しており、さらに `adr0027_a3_docs_specifications_formal_table_and_readme_synced`（903–904 行目）は [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md) の `Status: accepted` を検証している。
    なお、プローブ環境で [src/embed.rs](../../src/embed.rs) の 2 箇所へ `..mimoid::CompileOptions::default()` を補って検証したところ、`cargo clippy --all-targets --locked -- -D warnings`、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings`、`cargo build --target wasm32-wasip1 --lib --locked`、および `adr0027_i1` を除く全テストスイート（`adr0001`〜`adr0037`、`adr0025` の `AbiManifest` および `emet_compile_cbor` テスト、`adr0037` の `wasm32-wasip1` リリースビルドテストを含む）が通過することを確認した。

## 実装すること

### 1. `Cargo.toml`、ルート `Cargo.lock`、および `fuzz/Cargo.lock` の `mimoid` 追従

[Cargo.toml](../../Cargo.toml)（14 行目）の `mimoid` `rev` を `840acc992e32eb277ff0b87a64a1049c68bde672` へ更新し、`cargo update -p mimoid` および `cargo update --manifest-path fuzz/Cargo.toml -p mimoid` によってルート [Cargo.lock](../../Cargo.lock) と隔離ファズワークスペースの [fuzz/Cargo.lock](../../fuzz/Cargo.lock) の双方を同一リビジョンへ再固定する。
更新後も `default-features = false`、ルートの `[dependencies]` が `mimoid` のみであること、および `Cargo.lock` が `emet` と `mimoid` のみで構成される契約を維持する。

### 2. [src/embed.rs](../../src/embed.rs) における `CompileOptions` 構築の更新

[src/embed.rs](../../src/embed.rs) の `EmbedEngine::link_and_compile_mcore_binaries`（729–743 行目）および `LoadedProgram::compile`（853–867 行目）にある `mimoid::CompileOptions` 初期化式へ `..mimoid::CompileOptions::default()` を追加し、`enable_profiling` 既定値（`false`）を引き継ぐとともに将来的な `CompileOptions` フィールド追加への耐性を揃える。
`emit_ir_dumps: false` を含む既存の埋め込み向けオプション値はすべて維持する。

### 3. [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md) のステータス更新、テスト移管、および文書同期

本 ADR 採択時に [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md) のステータスを `superseded`（`実装すること` の第 1 節に対する `"kind": "supplement"`、修正先 `docs/adr/0038-mimoid-head-sync-and-compile-options.md`）へ更新し、[tests/adr0027.rs](../../tests/adr0027.rs) の変更影響を受ける 2 テストを `adr0038_i1_adr0027_i1_cargo_mimoid_latest_rev_musl_and_float64_c_abi`（`expected_rev` を `840acc992e32eb277ff0b87a64a1049c68bde672` へ更新）および `adr0038_a3_adr0027_a3_docs_specifications_formal_table_and_readme_synced`（[ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md) の `superseded` 化と同期）へ改名する。
合わせて [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の記述と ADR 一覧を同期する。

## 実装しないこと

- `mimoid::CompileOptions::enable_profiling` および `CompileOutput::profile`（`tett23/mimoid ADR 0028`）を `emet` の CLI フラグ、`EmbedCompileOptions`、または `emet_compile_cbor` の公開 ABI へ露出すること（本 ADR では既定値 `false` を維持し、必要になった時点で別 ADR として設計する）。
- `tett23/mimoid` 側の内部最適化パス変更に伴う `emet` 独自の IR 生成ロジックや `formal/McoreIr.lean` の変更（`MCOR` v1/v2 仕様に変化がないため既存の形式検証契約を維持する）。

## 不変条件

- I1: [Cargo.toml](../../Cargo.toml)、[Cargo.lock](../../Cargo.lock)、および [fuzz/Cargo.lock](../../fuzz/Cargo.lock) はすべて `tett23/mimoid` の確定リビジョン `840acc992e32eb277ff0b87a64a1049c68bde672` を `default-features = false` で固定し、ルートの外部依存を `mimoid` のみに保ちつつ `Cargo.lock` に `emet` と `mimoid` 以外のクレートを含めない。
- I2: [src/embed.rs](../../src/embed.rs) の両コンパイル経路（`EmbedEngine::link_and_compile_mcore_binaries` および `LoadedProgram::compile`）および [src/compiler/mod.rs](../../src/compiler/mod.rs) は `enable_profiling = false` 既定で `mimoid::CompileOptions` を構築し、到達コードで未使用または内部限定のコンストラクタ（`__TrampEnv` 等）を `AbiManifest.ctors` に露出せず、使用するデータ型のコンストラクタならびに `Float64` およびホスト型署名だけを `AbiManifest` に保持する。
- I3: 更新後の `emet` は、`wasm32-wasip1` の `staticlib`（`target/wasm32-wasip1/{debug,release}/libemet.a`）、静的 `x86_64-unknown-linux-musl`（動的 C ライブラリ非依存）、既存の全ターゲット向けコード生成、および深層非末尾再帰ワークロードのコンパイルと Wasm 出力契約を維持する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| [Cargo.toml](../../Cargo.toml)、[Cargo.lock](../../Cargo.lock)、[fuzz/Cargo.lock](../../fuzz/Cargo.lock) の構成検査 | 3 ファイルすべてが `840acc992e32eb277ff0b87a64a1049c68bde672` を指し、依存は `mimoid` のみとなる | I1 |
| コンストラクタ未使用関数および利用コンストラクタ付きモジュール（`LoadedProgram::compile` および `EmbedEngine::link_and_compile_mcore_binaries`） | 未使用組み込みや `__TrampEnv` は `AbiManifest.ctors` に含まれず、利用コンストラクタと `Float64` エクスポートのみ保持される | I2 |
| `wasm32-wasip1` staticlib ビルド、ネイティブと Wasm ターゲット、および非末尾再帰モジュールの `MCOR` コンパイル | 警告なしで成果物を生成し、有効な Wasm ヘッダおよび ELF ヘッダを出力する | I3 |

## 受けいれ条件

- A1: `cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings`、および `cargo build --target wasm32-wasip1 --lib --locked` がすべて警告およびエラーなしで通過する。
- A2: `cargo test --locked --all-targets` の全スイート（新設の `tests/adr0038.rs` と名前更新後の [tests/adr0027.rs](../../tests/adr0027.rs) を含む）およびリリースバイナリでの LSP 予算検証（`scripts/ci/validate-budgets.sh`、`16` ms 以下および模擬 CI `300` s 以下）がすべて通過する。
- A3: [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md) の `superseded` 記録、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が同期し、`adr-guard`、リンク検査、および翻訳整合検査が通過する。

## テスト設計

- 統合テスト `tests/adr0038.rs` を先に失敗する形で書いてから実装する。識別子名のテストは次のとおりとする。
  - `adr0038_i1_cargo_mimoid_head_rev_and_fuzz_lock_zero_deps`（[Cargo.toml](../../Cargo.toml)、[Cargo.lock](../../Cargo.lock)、および [fuzz/Cargo.lock](../../fuzz/Cargo.lock) の新リビジョン固定、`default-features = false`、および `Cargo.lock` の 2 パッケージ限定を検証）
  - `adr0038_i2_embed_compile_options_default_and_abi_ctors_reachable_pruning`（[src/embed.rs](../../src/embed.rs) の `..mimoid::CompileOptions::default()` 使用、未使用組込および内部コンストラクタ除外、ならびに利用コンストラクタ保持を検証）
  - `adr0038_i3_wasi_staticlib_musl_and_cps_trampoline_deep_recursion`（`wasm32-wasip1` と `x86_64-unknown-linux-musl` 向けビルド、および CPS トランポリン統合後の非末尾再帰モジュールコンパイル出力を検証）
  - `adr0038_a1_clippy_all_targets_and_wasi_staticlib_clean`（`wasm32-wasip1` の `--lib` `clippy` 警告ゼロと `libemet.a` 生成を確認）
  - `adr0038_a2_all_existing_suites_and_lsp_budget_preserved`（`LoadedProgram::compile`、`emet_compile_cbor`、および `docs/budgets.md` と関連設定の整合を検証）
  - `adr0038_a3_docs_specs_readme_and_adr0027_superseded_synced`（`ADR 0038`、`ADR 0027` の `superseded` 遷移、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の整合を検証）
- 合わせて [tests/adr0027.rs](../../tests/adr0027.rs) の `adr0027_i1_cargo_mimoid_latest_rev_musl_and_float64_c_abi` および `adr0027_a3_docs_specifications_formal_table_and_readme_synced` を、本 ADR による変更に伴い `adr0038_i1_adr0027_i1_cargo_mimoid_latest_rev_musl_and_float64_c_abi` および `adr0038_a3_adr0027_a3_docs_specifications_formal_table_and_readme_synced` へ改名して新リビジョンと `superseded` 状態へ追従させる。

## トレードオフ

- `mimoid::CompileOptions` に追加された `enable_profiling` を今回は `..mimoid::CompileOptions::default()` により `false` に据え置き、公開 CLI や `EmbedCompileOptions` へ露出しないことで、最小差分で確実に互換性を回復できる一方、将来 `emet` 側から `mimoid` 内部のパス計測値を取得したくなった場合は別 ADR によるオプション拡張が必要となる。
- `AbiManifest::ctors` が到達可能コンストラクタのみへ絞り込まれる（`tett23/mimoid ADR 0029`）ため、将来のホスト連携で未使用コンストラクタ名を参照したい場合には `AbiManifest` ではなく既存の公開型情報（[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) の `exports` 等）側を用いる前提がより明確になる。

## 参考文献

- [ADR 0025: `mimoid` クレートのライブラリ統合、`MCOR` v2 対応、および埋め込み AOT コンパイル API](0025-mimoid-library-backend-and-mcor-v2.md)
- [ADR 0027: `mimoid` 最新 PoC（`ADR 0019`–`ADR 0023`）への追従と `MCOR` v2 拡張統合](0027-mimoid-poc-sync-and-mcor-v2-extensions.md)
- [ADR 0037: `wasm32-wasip1` ターゲット向け静的ライブラリ（`staticlib`）対応](0037-wasm32-wasip1-staticlib-support.md)
- `tett23/mimoid` `docs/adr/0026-independent-coverage-fuzzing-and-input-hardening.md`〜`0032-cps-trampoline-frame-consolidation.md`（`840acc992e32eb277ff0b87a64a1049c68bde672`）
