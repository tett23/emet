# ADR 0037: `wasm32-wasip1` ターゲット向け静的ライブラリ（`staticlib`）対応

Status: superseded [{"part":"rust-musl への wasm32-wasip1 のビルドの追加","by":["docs/adr/0065-shorten-pr-ci-critical-path-jobs.md"]}]

## 文脈

`tett23/golem` は、ネイティブ実行ファイルに加えて `golem.wasm`（`wasm32-wasip1`）を構築しており、`emet` の `libemet.a`（`staticlib`）を C ABI（Application Binary Interface）経由で静的にリンクすることを求めている（`tett23/golem` ADR 0659 P8）。
すでに [Cargo.toml](../../Cargo.toml)（11 行）は `crate-type = ["rlib", "staticlib", "cdylib"]` を宣言し、[build.rs](../../build.rs)（27–38 行）は `peghs` 無効時なら `wasm32` ターゲットを許容しているが、現行 `emet` のプラットフォーム抽象層は `linux` と `macos` のみを条件コンパイル対象としているため、`cargo build --target wasm32-wasip1` がコンパイルエラーになる。

本 ADR は、外部クレート依存を増やさずに `src/runtime/` のプラットフォーム分岐を `wasm32-wasip1`（`target_os = "wasi"`）へ対応させ、`cargo build --target wasm32-wasip1` で `staticlib`（`libemet.a`）を警告およびエラーなしで生成できるようにする仕様を定める。

## 調査した事項

現行 `emet`（`bd2498b`）に対して `CARGO_INCREMENTAL=0 cargo check --target wasm32-wasip1 --lib --locked` を実行し、次のコンパイル失敗と条件コンパイル箇所を特定した。

- **コンパイルエラー全 17 件（[src/runtime/os.rs](../../src/runtime/os.rs) 16 件、[src/runtime/x509.rs](../../src/runtime/x509.rs) 1 件）**：
  - [src/runtime/os.rs](../../src/runtime/os.rs) の `OsError`（13–15 行）は `pub struct OsError { pub errno: i32 }` である。各プラットフォーム関数が `#[cfg(target_os = "linux")]` および `#[cfg(target_os = "macos")]` のみに限定されており、`target_os = "wasi"` では関数本体が空となり `E0308`（戻り値型不一致）および `E0425`（`EAGAIN` 等の未定義シンボル）が発生している。
    - `SigNote::new`（2234 行）、`read_is_nonblocking`（2257 行）、`write_is_nonblocking`（2271 行）、`wake`（2290, 2292 行）、`wait`（2304 行）、`try_wait`（2327, 2334, 2337 行）。
    - `pid`（2360 行）、`monotonic_nanos`（2372 行）、`wall_time_secs`（2384 行）、`random_bytes`（2396 行）、`sleep_ms`（2409 行）、`hostname`（2422 行）、`RawTermiosGuard::enter`（2444 行、`fd: i32` フィールドが 2435 行にあり WASI 側では未使用警告対象となる）。
  - [src/runtime/x509.rs](../../src/runtime/x509.rs)（692–697 行）の `CertPool::load_system_roots` が `linux` と `macos` 限定になっており、`target_os = "wasi"` で `E0308` となる。
- **ビルド構成および他モジュール確認（[src/ffi.rs](../../src/ffi.rs)、[src/lib.rs](../../src/lib.rs)、[Cargo.toml](../../Cargo.toml)）**：
  - `Cargo.toml` 依存は `mimoid` のみ（`default-features = false`）であり、`src/ffi.rs` および `src/lib.rs` には OS 固有の `cfg` 分岐は存在しない。
  - [Cargo.toml](../../Cargo.toml)（11 行）は `rlib`、`staticlib`、および `cdylib` を同時に宣言しているため、`cargo build --target wasm32-wasip1` の既定呼び出し（または `--lib` 指定）時に `cdylib` も合わせてビルドおよびリンクされうる点に留意が必要である。

## 実装すること

### 1. `target_os = "wasi"` 向けランタイム抽象実装（`src/runtime/os.rs`, `src/runtime/x509.rs`）

外部クレート（`libc`、`wasi`、`getrandom` 等）を追加せず、すべてのプラットフォーム分岐を確定的単一仕様として `target_os = "wasi"` へ実装する。

- **WASI 利用可能プリミティブの実装（[src/runtime/os.rs](../../src/runtime/os.rs)）**：
  - `wall_time_secs`：`std::time::SystemTime::now().duration_since(UNIX_EPOCH)` でエポック秒を返し、失敗時は `OsError { errno: EINVAL }` を返す。
  - `monotonic_nanos`：`OnceLock<std::time::Instant>` 基準からの経過ナノ秒を返し、`u64` オーバーフロー時は `OsError { errno: EOVERFLOW }` を返す。
  - `sleep_ms`：`std::thread::sleep(Duration::from_millis(ms))` を呼び出して `Ok(())` を返す。
  - `random_bytes`：WASI preview1 のネイティブインポート宣言 `#[link(wasm_import_module = "wasi_snapshot_preview1")] unsafe extern "C" { fn random_get(buf: *mut u8, buf_len: usize) -> u16; }` を最小限に直書きして呼出し、戻り値が `0` 以外なら `OsError { errno: i32::from(code) }` を返す（これにより `wasi-libc` や外部クレート依存なしで自己完結し、かつゼロ埋めフォールバックを一切行わない）。
- **WASI 非対応 OS 機能の明示的エラーおよび空表現（[src/runtime/os.rs](../../src/runtime/os.rs), [src/runtime/x509.rs](../../src/runtime/x509.rs)）**：
  - WASI 非対応定数 `const ENOSYS: i32 = 52;`（WASI errno `nosys`）を `target_os = "wasi"` 配下に定義する。
  - `SigNote` の `new`、`wake`、`wait`、`try_wait`、ならびに `pid` および `RawTermiosGuard::enter` はすべて一様に `Err(OsError { errno: ENOSYS })` を返す（`SigNote::read_is_nonblocking` および `write_is_nonblocking` は `false` を返し、`RawTermiosGuard::fd` は `#[cfg(not(target_os = "wasi"))]` または `#[cfg_attr(target_os = "wasi", allow(dead_code))]` を付けて `dead_code` 警告ゼロにする）。
  - `hostname` は `None` を返す。
  - `CertPool::load_system_roots`（[src/runtime/x509.rs](../../src/runtime/x509.rs)）は `target_os = "wasi"` では空の `CertPool` を返す。

### 2. `wasm32-wasip1` `staticlib` ビルド検証と CI チェック（`.github/workflows/ci.yml`）

- `CARGO_INCREMENTAL=0 cargo build --target wasm32-wasip1`（および `--release`、`--lib`）の実行で警告およびエラーなしで `target/wasm32-wasip1/{debug,release}/libemet.a` が生成され、かつ `rust-lld` / `llvm-nm` / `ar` によって `emet_engine_new`、`emet_load_memory_project`、`emet_call_cbor`、`emet_ide_query_cbor`、`emet_buffer_free`、および [ADR 0034](0034-c-abi-host-module-data-origin-and-explain.md) で追加した新規 C ABI シンボル群が `libemet.a` 内に定義され、未解決 `wasi-libc` 依存が存在しないこと（WASI インポートは標準ライブラリ由来の `wasi_snapshot_preview1` のみ）を検証する。
- [.github/workflows/ci.yml](../../.github/workflows/ci.yml) の `rust-test` ジョブ（`tests/adr0037.rs` が常に動作可能にするため `rustup target add wasm32-wasip1` を実行）および `rust-musl` ジョブへ `cargo build --locked --target wasm32-wasip1` の検証を組み込み、既存の並列ジョブ構成と `300` s 以下の PR CI 予算（[ADR 0030](0030-lsp-and-ci-performance-budgets.md)）を維持したまま WASI ビルド破壊を自動検知する。

## 実装しないこと

- 外部 WASI クレート（`wasi`、`libc`、`getrandom` 等）の [Cargo.toml](../../Cargo.toml) への追加（`mimoid` 以外の依存ゼロ契約を維持する）。
- `peghs` フィーチャ（`--features peghs`）の `wasm32-wasip1` 対応（GHC Haskell `libpeghs` はネイティブ専用であり、[build.rs](../../build.rs) の拒否を維持する）。
- GHC `golem.wasm` との結合および Wasm 内 C コールバック疎通試験（`tett23/golem` ADR 0659 順序 2 の責務とする）。

## 不変条件

- I1: `cargo build --target wasm32-wasip1 --locked`（デバッグおよびリリース双方、`--lib` 含む）が警告およびエラーなしで成功し、`libemet.a`（`staticlib`）を生成する。
- I2: 生成された `wasm32-wasip1` 向け `libemet.a` は、`Cargo.toml` への新規外部クレート追加なしおよび `wasi-libc` 非依存で構築され、`emet_engine_new` をはじめとする `include/emet.h` 公開 C ABI シンボルを含む。
- I3: 既存の `linux`、`macos`、および静的 `x86_64-unknown-linux-musl` ターゲットのランタイム動作（`tests/adr0010.rs`、`tests/adr0012.rs` 等）は一切変化しない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `cargo build --target wasm32-wasip1 --locked` | 警告およびエラー `0` で終了し、`target/wasm32-wasip1/debug/libemet.a` が生成される | I1, I2 |
| `llvm-nm` または `ar -t` で `libemet.a` を検査（および `-D warnings` でクリップ） | `emet_engine_new` 等の `emet_*` シンボルが定義され、`dead_code` 警告が発生しない | I1, I2 |
| `cargo test --locked --all-targets`（ホスト環境） | 既存の OS、暗号、埋め込み C ABI テストがすべて通過する | I3 |

## 受けいれ条件

- A1: [src/runtime/os.rs](../../src/runtime/os.rs) および [src/runtime/x509.rs](../../src/runtime/x509.rs) の `target_os = "wasi"` 対応により、`cargo build --target wasm32-wasip1 --locked`（および `--release`）が警告なしで `staticlib`（`libemet.a`）を生成し、`Cargo.toml` 依存は `mimoid` のみである（判定 P8 達成）。
- A2: [.github/workflows/ci.yml](../../.github/workflows/ci.yml) に `rustup target add wasm32-wasip1` と静的ライブラリビルド検証が組み込まれ、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の PR CI 予算（`300` s 以下）と整合する。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) を更新し、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルドがすべて通過する。

## テスト設計

- 統合テスト `tests/adr0037.rs` で次の識別子名テストを実装する。
  - `adr0037_i1_wasm32_wasip1_staticlib_builds_cleanly`（`cargo build --target wasm32-wasip1 --locked` が警告とエラーなしで成功し `libemet.a` が生成されることを検証）
  - `adr0037_i2_wasi_staticlib_exports_c_abi_and_cargo_only_mimoid`（`Cargo.toml` の外部依存が `mimoid` のみであること、および `libemet.a` に公開 C ABI シンボルが含まれることを検証）
  - `adr0037_i3_native_os_and_musl_runtime_tests_preserved`（ホスト OS の `SigNote`、`monotonic_nanos`、`wall_time_secs`、`random_bytes`、`CertPool` 契約維持を検証）
  - `adr0037_a1_wasi_runtime_compiles_without_warnings_and_produces_staticlib`（`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings` とリリース `libemet.a` 生成を検証）
  - `adr0037_a2_ci_workflow_verifies_wasm32_wasip1_build`（`.github/workflows/ci.yml` に `wasm32-wasip1` ターゲット追加とビルド検査が存在することを検証）
  - `adr0037_a3_docs_specs_readme_and_musl_synced`（文書整合と既存 `musl` 契約を検証）

## トレードオフ

- **非対応 POSIX 機能の `ENOSYS` エラー化**：`wasm32-wasip1` では端末生モードや POSIX シグナル通知パイプやプロセス ID が存在しないため、非対応機能へは一様に `OsError { errno: ENOSYS }` を返す最小実装に留める。これにより外部 WASI クレートを入れずに Golem の `golem.wasm` 静的結合が可能になる。

## 参考文献

- [ADR 0010: Linux 完全 libc 非依存システムコール境界、インメモリ vDSO 解決、および macOS 信頼検証統合](0010-linux-syscall-vdso-and-macos-trust.md)
- [ADR 0011: Go 準拠 DNS リゾルバの DoS およびスプーフィング対策と解決網羅テスト](0011-dns-resolver-dos-and-spoofing-hardening.md)
- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- `tett23/golem` `docs/adr/0659-embed-tett23-emet.md`（P8）
