# ADR 0098: mimoid 最新 HEAD（755c177）への更新とマルチスレッド実行・並列コンパイル対応

Status: accepted-pending

## 文脈

現在の `emet` は [Cargo.toml](../../Cargo.toml#L14) で `tett23/mimoid` を `bd58e52` に固定している。
一方、`tett23/mimoid` の最新 `origin/main`（`755c17731763d79c7d50194cfd0f4f3ecce73952`）では、Wasm 共有メモリとネイティブ原子参照カウントおよびスレッド安全サンク評価を導入したマルチスレッド並行ランタイム（`tett23/mimoid ADR 0095`）をはじめ、汎用 Perceus RC（`ADR 0104`）、`mSSA` ゼロアロケーション化とクレート分割（`ADR 0105`）、スカラー SIMD と unboxing 拡張（`ADR 0106`）、および `lower_algebraic_effects` ワークリスト化（`ADR 0111`）がマージされている。

本 ADR は、`mimoid` の固定リビジョンを `755c177` へ更新して `mSSA` とバックエンドの高速化を取り込むとともに、`mimoid::ConcurrencyMode::MultiThread` を `emet` のビルドおよび C FFI コンパイル設定へ公開し、あわせて複数モジュール入力の並列パース・並列コンパイル基盤を整備して処理時間を短縮する仕様を定める。

## 調査した事項

`tett23/mimoid`（`755c177`）および現行 `emet` を調査し、マルチスレッド機能による高速化の適用範囲と境界を確認した。

- `tett23/mimoid` の `ADR 0095` は、コンパイラ自身の並列化ではなく、生成されたネイティブ機械語および Wasm バイトコード側で原子参照カウント・`THUNK_STATE_EVALUATING` サンク評価・Wasm 共有メモリ（`0x03 shared`）および `WorkStealingDeque` を有効化する `mimoid::ConcurrencyMode`（`crates/mimoid-ir/src/options.rs:226`、`src/lib.rs:41`）を提供する。
- 一方で、単一ファイルのインタプリタ評価（[src/eval.rs](../../src/eval.rs)）および単一ファイルの LSP クエリ（16 ms 予算）は `mimoid` ランタイムを経由しないため、`ConcurrencyMode::MultiThread` の原子命令化による高速化対象外（むしろ単一スレッド時は `ConcurrencyMode::SingleThread` の方が同期費用がない）である。
- 高速化が有効な領域は、(1) 最新 `mimoid`（`ADR 0105` / `0106` / `0111`）自体によるコンパイルと単一スレッド生成コードの高速化、(2) `BuildConfig`・`EmbedCompileOptions`・`emet_compile_cbor` への `ConcurrencyMode::MultiThread` 公開による並列呼び出し・共有メモリ Wasm / ネイティブ実行の高速化、および (3) `std::thread::scope` を用いた複数 `.emet` モジュールの並列パース（[src/embed.rs](../../src/embed.rs)）である。
- `Cargo.toml` の `mimoid` リビジョンを `bd58e52` から `755c177` へ更新すると、[src/ffi.rs](../../src/ffi.rs#L2162-L2172) の `mimoid_val_type_str` に `MimoidValType::Simd128` および `MimoidValType::Simd256` の分岐追加が必要となる。

## 実装すること

### 1. `tett23/mimoid` 固定リビジョンの `755c177` への更新

- [Cargo.toml](../../Cargo.toml#L14) および `Cargo.lock` の `mimoid` 依存を `rev = "755c17731763d79c7d50194cfd0f4f3ecce73952"` へ更新する。
- [src/ffi.rs](../../src/ffi.rs#L2162-L2172) の `mimoid_val_type_str` に `MimoidValType::Simd128 => "simd128"` と `MimoidValType::Simd256 => "simd256"` を追加する。

### 2. `ConcurrencyMode` の公開とコンパイル設定への接続

- [src/compiler/mod.rs](../../src/compiler/mod.rs#L288-L305) の `BuildConfig` と [src/embed.rs](../../src/embed.rs#L223-L235) の `EmbedCompileOptions` に `pub concurrency: mimoid::ConcurrencyMode`（既定値 `SingleThread`）を追加し、`mimoid::CompileOptions.concurrency` へ伝播する。
- [src/ffi.rs](../../src/ffi.rs#L2084-L2160) の `parse_compile_options` で `"concurrency": "single_thread" | "multi_thread"` を、CLI（`emet build` / `emetc`）で `--concurrency single-thread|multi-thread` を受理する。

### 3. マルチモジュールプロジェクトの並列パースとコンパイル時間計測

- [src/embed.rs](../../src/embed.rs) のプロジェクト読み込み経路において、パース済みキャッシュに未登録で独立したソースファイル群が閾値（例：4 ファイル）以上ある場合に `std::thread::scope`（外部クレート追加なし）で並列パースし、決定的なモジュール ID 順で結合する。
- 更新前（`bd58e52`）と更新後（`755c177` + 並列化 + `MultiThread`）のコンパイル時間および並列実行時間を比較計測し、結果を `docs/benchmarks/` へ記録する。

## 実装しないこと

- 単一スレッド既定モード（`BuildConfig::default()` / `EmbedCompileOptions::default()`）での `MultiThread` の強制有効化（単一スレッド経路での原子命令オーバーヘッドを避けるため明示指定のみとする）。
- `src/eval.rs`（Rust インタプリタ）のマルチスレッド評価化。
- `Cargo.toml` への `rayon` 等外部並列クレートの追加。

## 型とデータ構造

[src/compiler/mod.rs](../../src/compiler/mod.rs#L288) の `BuildConfig` および [src/embed.rs](../../src/embed.rs#L223) の `EmbedCompileOptions` に以下のフィールドを追加する。

```rust
pub concurrency: mimoid::ConcurrencyMode, // 既定値: SingleThread
```

## 不変条件

- I1: `concurrency: SingleThread`（既定値）および `MultiThread` のいずれでコンパイルしても、純粋関数群の実行結果が一致し、`MultiThread` モードの Wasm 出力は共有メモリ（`shared`）を持つ。
- I2: 複数ファイルの並列パースは、逐次パースと同一の `Module` AST および同一の決定的な診断列（順序含む）を返す。
- I3: `mimoid_val_type_str` は `Simd128` および `Simd256` を含むすべての `mimoid::ValType` バリアントを網羅する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `--concurrency multi-thread` で純粋モジュールを `wasm32` 出力 | 共有メモリを持つ Wasm を生成し、既存結果と一致する | I1 |
| 8 ファイル以上の仮想プロジェクトを並列・逐次で読み込み | AST と診断列が完全に一致する | I2 |
| `MimoidValType::Simd128` / `Simd256` の文字列化 | `"simd128"` / `"simd256"` を返す | I3 |

## 受けいれ条件

- A1: `tests/adr0098.rs` と `cargo test --lib --locked` を含む全テスト、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、および PR CI が通過する。
- A2: コンパイルおよびマルチスレッド並列実行の前後比較計測結果が `docs/benchmarks/` に記録される。

## テスト設計

- `tests/adr0098.rs` に `adr0098_i1_multithread_compile_option_and_shared_wasm` と `adr0098_i2_parallel_project_parse_matches_sequential` を追加する。
- `src/ffi.rs` の単体テストに `adr0098_i3_mimoid_val_type_str_maps_simd` を追加する。

## トレードオフ

- 既定値を `SingleThread` に保つことで単一スレッド利用時の原子命令コストをゼロに抑えつつ、並列実行が必要な AOT / 共有 Wasm 用途でのみ `MultiThread` を選択できるようにする。

## 参考文献

- `tett23/mimoid` `docs/adr/0095-multithreaded-concurrent-runtime.md`
- `tett23/mimoid` `docs/adr/0105-compile-speed-and-crate-splitting.md`
- `tett23/mimoid` `docs/adr/0111-optimize-closure-target-fixpoint-in-lower-algebraic-effects.md`
