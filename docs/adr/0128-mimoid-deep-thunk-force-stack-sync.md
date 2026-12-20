# ADR 0128: mimoid（深いサンク強制と文字列連結のスタック消費削減）追従

Status: accepted-pending

## 文脈

[ADR 0127](0127-mimoid-qualified-haskell-fn-symbols-sync.md) および [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) により、Emet の内蔵コンパイラは `tett23/mimoid` `af958d02e85949973180b9a657d05c744cbb6edf` に固定され、`peg-runtime`、`peg-grammar`、`peg-codegen`（`Peg.Codegen.Rust` を含む）、および `peg-lsp` 純粋部の結合ビルドと E2E 検証が完了した。
しかし、`docs/specifications.md:437` に記録されたとおり、深いサンク強制と文字列連結を伴うコード生成関数は既定の呼び出しスタックでは完了しない。
具体的には、`Peg.Codegen.generateFromSource` が `wasmtime` で `--wasm max-wasm-stack=16777216`（`16 MiB`、ネイティブは既定 `8 MiB` で通過）を必要とし、`Peg.Codegen.Rust.generateRustFromSource`（`58,349` バイト出力）が `aarch64-apple-darwin` で `12 MiB` 以上（`ulimit -s 12288`、既定 `8 MiB` は `SIGSEGV`）および `wasmtime` で `--wasm max-wasm-stack=33554432`（`32 MiB`）以上を必要とする。

この問題の根本原因の修正は、上流提案 `tett23/mimoid ADR 0157` で行う。
`tett23/mimoid ADR 0157` は、Wasm `build_rt_force` の反復 `pending_head` ループ化、`Force(LetThunk { name, value, body: Var(name) })` 簡約と飽和 `Prelude.seq` の直接降下、ならびに `Data.Text.Internal.concatTexts`、`Data.Text.unlines`、`Data.Text.intercalate`、および `Prelude.lengthFrom` の正格反復化を実施する。
そこで本 ADR は、`tett23/mimoid ADR 0157` 実装済みコミットへの固定 rev 追従、既定スタックでの `peg-hs` コード生成と合成長大リスト検証の回帰テスト追加、および `tests/adr0118.rs` と文書群の更新方針を定める。

## 調査した事項

`tett23/emet` 提案用 worktree `5f6b6cae6708a8e7ddea186152c202c8253cf611` において、固定 rev `af958d02e85949973180b9a657d05c744cbb6edf` の記録箇所を確認した結果は次のとおりである。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56`
- `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:123`、`README.ja.md:128`、`docs/specifications.md:431`
- 既存の固定 rev 検証テスト 12 ファイル: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`、`tests/adr0127.rs:12`

また、`tests/adr0118.rs:556` では `Peg.Codegen.generateFromSource` の Wasm 実行時に `run_wasmtime(&wasm_path, &["--wasm", "max-wasm-stack=16777216"])` を指定しており、`wasmtime` 既定スタックでは実行できていない。
`docs/specifications.md:437` にも、`generateFromSource`（`wasmtime` `16 MiB`）および `generateRustFromSource`（ネイティブ `12 MiB`、`wasmtime` `32 MiB`）のスタック要件が現在の制約として記載されている。

さらに、合成再現プログラム（`tett23/emet` `7ffa95577ee226a2de9a5c1ac556698e6c6f4a4b`、`peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8`、`wasmtime 50.0.1` 既定スタック）では次の現象を観測した（詳細は `tett23/mimoid ADR 0157` を参照）。

- `T.unlines (replicate 200 "line")` は `wasmtime` 既定スタックで通過する（`rc=0`, `1000`）が、`N = 300` で `call stack exhausted`（`rc=134`）となる。
- `T.unlines (replicate 10000 "line")` は `aarch64-apple-darwin` の既定 `8 MiB` スタックでも `SIGSEGV`（`rc=139`）となる（`N = 4000` は `2 MiB` スタックで `rc=139`）。
- `Prelude.seq` を用いた `strictLen 0 (map (+1) (replicate 20000 1))` はネイティブ `8 MiB` で通過する（`rc=0`, `20000`）が、`wasmtime` 既定スタックでは `N = 4000` で `call stack exhausted`（`rc=134`）となる。

## 実装すること

### 1. `tett23/mimoid ADR 0157` 実装コミットへの固定 rev 追従

`tett23/mimoid ADR 0157` が実装およびマージされたコミット SHA を、`Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に、`README.md`、`README.ja.md`、`docs/specifications.md`（`431` 行目の rev 表記、`437` 行目のスタック制約記述の更新、および本 ADR へのリンク `adr/0128-mimoid-deep-thunk-force-stack-sync.md` の追記）、ならびに既存の固定 rev 検証テスト 12 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`、`tests/adr0126.rs`、`tests/adr0127.rs`）を更新する。

### 2. `tests/adr0128.rs` の追加と `tests/adr0118.rs` の既定スタック化

`tests/adr0128.rs` を追加し、固定 rev の全箇所一致、合成長大リストと文字列連結（`T.unlines`、`T.concat`、`T.intercalate`、`Prelude.length`、および `Prelude.seq` 経由 `strictLen` の `N = 20,000`）、ならびに `peg-hs` の `Peg.Codegen.generateFromSource` および `Peg.Codegen.Rust.generateRustFromSource` が既定スタック（ネイティブ `8 MiB` および `wasmtime` 既定スタック）で通過することを検証する。
あわせて、`tests/adr0118.rs:556` の `max-wasm-stack=16777216` 引数を撤去し、既定の `wasmtime` スタックで `generateFromSource` が通ることを回帰検査する。

## 実装しないこと

- Emet 側の `tests/adr0118.rs` や実行スクリプトで `max-wasm-stack` や `ulimit -s` を引き上げて回避することは行わない。
- Emet の `src/haskell_import.rs` で Haskell 標準ライブラリや `peg-hs` ソースを書き換える回避策は行わない（`tett23/mimoid ADR 0157` で上流に集約するため）。
- `tett23/mimoid ADR 0157` の対象外であるマルチスレッド `__mimoid_force` の反復化や、ユーザーコード側の非末尾 `foldr` 最適化は本 ADR の範囲外とする。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md:431`、既存の固定 rev 検証テスト 12 ファイル、および `tests/adr0128.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0157` 実装済み rev）を指す。
- I2: `lang = "haskell"` で取り込んだ合成モジュール上の `T.unlines`、`T.concat`、`T.intercalate`、`Prelude.length`、および `Prelude.seq` 経由 `strictLen`（`N = 0`、`1`、`20,000`）は、ネイティブ既定 `8 MiB` スタックと `wasmtime` 既定スタックの双方でスタックオーバーフローを起こさず期待値を返し、ネイティブと Wasm の結果が一致する。
- I3: [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の 4 パッケージ結合において、`Peg.Codegen.generateFromSource` および `Peg.Codegen.Rust.generateRustFromSource` は、ネイティブ既定 `8 MiB` スタックおよび `wasmtime` 既定スタック（`--wasm max-wasm-stack` 指定なし）の双方で終了コード `0` となり、ネイティブと Wasm の出力がバイト一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、文書 3 ファイル、既存テスト 12 ファイル、および `tests/adr0128.rs` の rev 比較 | すべて同一の `tett23/mimoid ADR 0157` 実装済みコミット SHA と一致する | I1 |
| `N = 0` および `N = 1` の `T.unlines`、`T.concat`、`T.intercalate`、`Prelude.length` | ネイティブ `8 MiB` と `wasmtime` 既定スタックで一致した期待値を返す | I2 |
| `N = 20,000` の `T.unlines`、`T.concat`、`T.intercalate`、`Prelude.length`、`strictLen` | ネイティブ `8 MiB` と `wasmtime` 既定スタックで終了コード `0` かつ期待値を返す | I2 |
| `Peg.Codegen.generateFromSource`（`tests/adr0118.rs` 相当） | ネイティブ `8 MiB` と `wasmtime` 既定スタックで終了コード `0` かつ実 `peg-hs gen` とバイト一致する | I3 |
| `Peg.Codegen.Rust.generateRustFromSource`（1 ルール文法、`58,349` バイト出力） | ネイティブ `8 MiB` と `wasmtime` 既定スタックで終了コード `0` かつネイティブと Wasm で出力がバイト一致する | I3 |

## 受けいれ条件

- A1: `cargo test --locked --all-targets`（`tests/adr0128.rs` および更新済み固定 rev 検証テスト 12 ファイルを含む）が通過する。
- A2: 合成 Haskell モジュールでの長大リストおよび文字列連結（`N = 20,000`）が、ネイティブ既定 `8 MiB` スタックと `wasmtime` 既定スタックの双方で通過する。
- A3: `tests/adr0118.rs`（`max-wasm-stack` オプションなし）および `Peg.Codegen.Rust.generateRustFromSource` が、ネイティブ既定 `8 MiB` スタックと `wasmtime` 既定スタックの双方で終了コード `0` かつ出力一致で通過する。
- A4: `docs/specifications.md:437` から `generateFromSource` と `generateRustFromSource` のスタック上限緩和要件が解消され、本 ADR の決定内容と一致している。

## テスト設計

- `tests/adr0128.rs` を追加し、次のテストを実装する。
  - `adr0128_i1_a1_mimoid_rev_pinned`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存テスト 12 ファイルが `tett23/mimoid ADR 0157` 実装済み rev で一致することを検証する。
  - `adr0128_i2_a2_deep_list_and_text_default_stack`: `N = 0`、`1`、`20,000` の `T.unlines`、`T.concat`、`T.intercalate`、`Prelude.length`、および `Prelude.seq` 経由 `strictLen` をネイティブ（`8 MiB`）と `wasmtime` 既定スタックで実行し、結果一致と終了コード `0` を検証する。
  - `adr0128_i3_a3_peg_hs_codegen_default_stack`: `tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8` の 4 パッケージ結合環境（環境変数で `peg-hs` ソース位置が指定されたときに実行、既存 `tests/adr0118.rs` と同様）で `Peg.Codegen.generateFromSource` および `Peg.Codegen.Rust.generateRustFromSource` をネイティブ `8 MiB` と `wasmtime` 既定スタックで実行し、出力のバイト一致を検証する。
- `tests/adr0118.rs:556` から `["--wasm", "max-wasm-stack=16777216"]` を削除し、既定の `wasmtime` スタックで実行する。
- 既存の固定 rev 検証テスト 12 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`、`tests/adr0126.rs`、`tests/adr0127.rs`）の固定 rev 定数を更新する。

## トレードオフ

Emet 側のテストや文書で `max-wasm-stack=33554432` や `ulimit -s 12288` を標準前提とする案は、より大きな `.hpeg` 文法が渡された時点で再び破綻するため採らない。
`tett23/mimoid ADR 0157` へ修正を集約し、Emet は固定 rev を追従して回帰テストで守る方式は、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0124](0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md)、[ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md)、および [ADR 0127](0127-mimoid-qualified-haskell-fn-symbols-sync.md) の方針と一貫し、Emet 本体の差分を最小に保てる。

## 参考文献

- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)
- [ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)
- [ADR 0124](0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md)
- [ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md)
- [ADR 0127](0127-mimoid-qualified-haskell-fn-symbols-sync.md)
- `tett23/mimoid ADR 0157`（深いサンク強制連鎖と標準ライブラリ文字列連結のスタック消費削減）
- `tett23/emet` `5f6b6cae6708a8e7ddea186152c202c8253cf611`: `Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:123`、`README.ja.md:128`、`docs/specifications.md:431,437`、`tests/adr0118.rs:556`、`tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`、`tests/adr0127.rs:12`
- `tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8`: `packages/peg-codegen/src/Peg/Codegen/Rust.hs:157`、`packages/peg-codegen/src/Peg/Codegen.hs:269,286,332`
