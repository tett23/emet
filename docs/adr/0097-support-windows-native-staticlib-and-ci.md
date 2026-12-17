# ADR 0097: Windows ネイティブターゲット向け静的ライブラリ対応と CI 検証

Status: accepted-pending

## 文脈

`tett23/golem` は Windows ネイティブ実行環境（`windows.yml`、`tett23/golem root ADR 0668`）をサポートしており、Golem 側の Haskell 製 Emet インタプリタを削除して `tett23/emet` へ完全に切り替えるには、`tett23/emet` の静的ライブラリ（`staticlib`）を Windows ターゲット向けにビルドできることが前提となる（`tett23/golem` `docs/research/2026-12-18-golem-emet-removal-plan.md`）。

現行の `tett23/emet` には [src/peg_json.rs](../../src/peg_json.rs#L1237) に一部の `#[cfg(windows)]` 分岐があるものの、[src/runtime/os.rs](../../src/runtime/os.rs#L780) や [src/parser_backend.rs](../../src/parser_backend.rs#L192) が Unix 専用モジュールを参照しており、CI ワークフローにも Windows 向けビルドおよび `staticlib` 検証が存在しない。
そこで本 ADR は、`tett23/emet` が `x86_64-pc-windows-gnu`（GHC MinGW ツールチェーン互換）および `x86_64-pc-windows-msvc` 向けに `staticlib` をビルドでき、C FFI と組み込みパーサーが Windows 上で動作する仕様を定める。

## 調査した事項

現行コードベースを調査し、Windows ターゲットビルドに関する以下の一次事実を確認した。

- [Cargo.toml](../../Cargo.toml#L11) は `crate-type = ["rlib", "staticlib", "cdylib"]` を指定しており、crates.io 外部クレートへの依存はない。
- [src/runtime/os.rs](../../src/runtime/os.rs#L780)、[L1072](../../src/runtime/os.rs#L1072)、[L1472](../../src/runtime/os.rs#L1472) は `std::os::unix::ffi::{OsStrExt, OsStringExt}` を無条件または Unix 前提で使用している。
- [src/peg_json.rs](../../src/peg_json.rs#L226-L250) および [src/parser_backend.rs](../../src/parser_backend.rs#L192) は `all(unix, not(target_env = "musl"))` と `#[cfg(windows)]` による分岐を持つが、Windows ターゲットでのコンパイルおよび `staticlib` 出力の継続的検査は `.github/workflows/ci.yml` に存在しない。
- `tett23/golem` の `windows.yml` は GHC MinGW（`x86_64-pc-windows-gnu` 互換）上でネイティブ静的ライブラリをリンクする。

## 実装すること

### 1. Windows ターゲット向け条件付きコンパイルの整備

- [src/runtime/os.rs](../../src/runtime/os.rs) の `std::os::unix` 依存を `#[cfg(unix)]` に閉じ、Windows ターゲットでは `std::fs` / `std::env` / `std::process` 等の標準ライブラリ経路または埋め込み専用のスタブ経路（`File` 等の組み込みエフェクトが `allowed_effects` で許可されない場合も含め安全にコンパイルできる経路）へ分岐させる。
- [src/peg_json.rs](../../src/peg_json.rs) および [src/parser_backend.rs](../../src/parser_backend.rs) の動的ライブラリ読み込み（`libpeghs.dll` / `LoadLibrary` 等）およびフォールバック経路が `x86_64-pc-windows-gnu` と `x86_64-pc-windows-msvc` の双方で警告なくコンパイルできることを保証する。

### 2. `staticlib` ビルドと C ABI シンボルの保証

- `cargo build --target x86_64-pc-windows-gnu --lib --locked`（および `x86_64-pc-windows-msvc`）がエラーおよび警告なしで完了し、`libemet.a`（gnu）または `emet.lib`（msvc）を生成することを保証する。
- 生成された `staticlib` が [include/emet.h](../../include/emet.h) に宣言された C ABI 関数群（`emet_engine_new`、`emet_load_memory_project`、`emet_call_cbor`、`emet_ide_query_cbor`、`emet_explain_cbor`、`emet_compile_cbor` 等）を公開することを検証する。

### 3. CI への Windows `staticlib` ビルド検証の追加

- `.github/workflows/ci.yml` に Windows ターゲット（`windows-latest` または `x86_64-pc-windows-gnu` クロスコンパイル）で `cargo check` / `cargo build --lib --locked` および基本単体テストを実行するジョブを追加し、非文書変更 PR ごとに検証する。

## 実装しないこと

- `tett23/mimoid` の JIT / AOT ネイティブ Windows バックエンド（PE/COFF 実行ファイル生成）の新規実装（本 ADR は `emet` 本体と `mimoid` ライブラリクレートの Windows ターゲット上でのコンパイルおよび `staticlib` 生成に限定する）。
- Golem 側の `scripts/fetch-emet.sh` および `windows.yml` の変更（Golem 側 ADR で扱う）。

## 不変条件

- I1: `x86_64-pc-windows-gnu` および `x86_64-pc-windows-msvc` ターゲットで `cargo build --lib --locked` が警告ゼロで成功し、`staticlib` 成果物（`libemet.a` または `emet.lib`）を出力する。
- I2: Windows 上での `emet_engine_new`、`emet_load_memory_project`、`emet_call_cbor`、`emet_ide_query_cbor`、および CRLF を含むソース入力の正規化（[src/cst.rs](../../src/cst.rs#L3547)）が既存の Unix 実装と同一の結果を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `cargo build --target x86_64-pc-windows-gnu --lib --locked` | 終了コード `0`、`libemet.a` を生成する | I1 |
| `cargo build --target x86_64-pc-windows-msvc --lib --locked` | 終了コード `0`、`emet.lib` を生成する | I1 |
| CRLF 改行と `\` パス区切りを含む仮想プロジェクトを C ABI で読み込み・評価 | Linux/macOS と同一の値と診断を返す | I2 |

## 受けいれ条件

- A1: `tests/adr0097.rs` が Windows `staticlib` ビルド設定、Unix 固有モジュールの隔離、および CRLF/パス境界を検証して通過する。
- A2: PR CI の Windows ジョブ、`cargo fmt --check`、および `cargo clippy --all-targets --locked -- -D warnings` が通過する。

## テスト設計

- `tests/adr0097.rs` に以下のテストを追加する。
  - `adr0097_i1_windows_targets_build_staticlib_and_export_c_abi`: Windows ターゲット（利用可能なツールチェーンに応じて `x86_64-pc-windows-gnu` / `msvc` の `cargo check` または `build --lib`）と `include/emet.h` シンボルの整合を検証する。
  - `adr0097_i2_crlf_and_backslash_paths_normalized_identically`: CRLF 入力と仮想パス境界がプラットフォームに依存せず同一の診断と評価結果を返すことを検証する。

## トレードオフ

- `x86_64-pc-windows-msvc` に加えて GHC MinGW 環境向けの `x86_64-pc-windows-gnu` を対象に含めることで、Golem 側の `cabal` + MinGW ビルドへ直接 `libemet.a` を静的リンクできる。

## 参考文献

- `tett23/golem` `docs/research/2026-12-18-golem-emet-removal-plan.md`
- `tett23/golem` `docs/adr/0668-native-windows-ci.md`
- [ADR 0037: `wasm32-wasip1` ターゲット向け静的ライブラリ（`staticlib`）対応](0037-wasm32-wasip1-staticlib-support.md)
