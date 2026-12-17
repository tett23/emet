# [ADR 0098](../adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md): `mimoid` 更新、マルチスレッド実行、および並列読み込みの計測記録

- **日付**: `2026-12-18`
- **基準コミット**: `d07c8279d1487f9bab7290ae7aae5b462b787e15`（`bd58e52` 固定状態）および実装後の作業ツリー（`mimoid` `755c17731763d79c7d50194cfd0f4f3ecce73952`）
- **実行環境**: `Darwin 27.0.0 arm64`（`Apple M1 Max`、論理 CPU `10`）、`wasmtime` 実行環境、および `LIBPEGHS`（`emet-peg-hs-5d4e8fc/lib/shared/libpeghs.dylib`）
- **バイナリ**: `cargo build --release --locked --bin emet` で構築した `emet`（更新前後それぞれ 3 回計測の中央値）および同リリースビルドの `libemet.rlib` をリンクしたインプロセス計測（5 回計測の中央値）

## 測り方

8 モジュール構成（`src/main.emet` および `src/mod1.emet` から `src/mod7.emet`、二分木生成と走査）の Emet プロジェクトに対し、更新前（`bd58e52`）と更新後（`755c177`、`--concurrency single-thread` および `--concurrency multi-thread`）の `emet build --profile-json` による Wasm コンパイル所要時間と、`wasmtime run --invoke main`（`multi-thread` 時は `-W threads=y -W shared-memory=y`）および `--target aarch64-apple-darwin --emit exe` の実行所要時間を計測した。

さらに、`EmbedEngine::load_memory_project`（`4` ファイル以上で `std::thread::scope` による並列パースを有効化）と `EmbedEngine::load_memory_project_with_parallel_parse(..., false)`（逐次パース）、ならびに `LoadedProgram::compile` の `SingleThread` と `MultiThread` を同一プロセス内で比較計測した。

## 結果

### 1. 更新前後および `ConcurrencyMode` 別の CLI ビルドと実行の比較（8 モジュール）

| 項目 | 更新前 (`bd58e52`, `single-thread`) | 更新後 (`755c177`, `single-thread`) | 更新後 (`755c177`, `multi-thread`) |
| --- | --- | --- | --- |
| `emet build` 全体時間 (ms) | `4762.194` | `1663.192` | `1756.586` |
| `module_resolve_us` (us) | `702887` | `360528` | `381413` |
| `typecheck_us` (us) | `3436675` | `1280625` | `1355755` |
| `backend_total_us` (us) | `3932` | `3921` | `4358` |
| Wasm `wasmtime` 実行時間 (ms) | `26.065` | `23.334` | `24.070` |
| ネイティブ実行時間 (ms) | `9.819` | `7.691` | `7.486` |

更新後の Wasm 実行出力はいずれも `458752`、ネイティブ実行終了コードは `0` で一致した。

### 2. インプロセス読み込み（逐次 vs 並列パース）およびコンパイル比較

| 計測対象 | 逐次 / `SingleThread` 中央値 (ms) | 並列 / `MultiThread` 中央値 (ms) | 比率 |
| --- | --- | --- | --- |
| `load_memory_project`（8 モジュール、各 15 行程度） | `71.227` | `70.019` | `1.02x` |
| `load_memory_project`（16 モジュール、各 15 行程度） | `147.094` | `141.527` | `1.04x` |
| `load_memory_project`（17 モジュール、各 30 関数） | `820.552` | `1056.282` | `0.78x` |
| `LoadedProgram::compile`（8 モジュール、Wasm 出力） | `4.540` | `4.276` | `1.06x` |

更新前後の 8 モジュール CLI ビルド全体時間は `4762.194` ms から `1663.192` ms（`-65.1%`、`2.86x` 高速化）へ短縮した。
一方、大きな 17 モジュール群のインプロセス読み込みでは、`libpeghs` の GHC threaded RTS に対する多数ワーカー同時呼び出しで競合が生じ、`0.78x` となった。
また、`MultiThread` モードは共有メモリ（`0x03 shared`）および原子参照カウント命令を有効化するが、単一スレッドの純粋木走査での実行オーバーヘッドは Wasm で `+0.736` ms（`23.334` ms 対 `24.070` ms）、ネイティブでは誤差範囲内に収まった。
