# ADR 0126: mimoid（Mach-O `__DATA` と `__DATA_CONST` 動的サイズ化および既定スタック確保）追従

Status: accepted-pending

## 文脈

[ADR 0124](0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md) により、Emet の内蔵コンパイラは `tett23/mimoid` `984a8d4ea05daf28fe8030482c9717351fd33402` に固定された。
そのうえで [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の `.worktrees/impl-adr-0118`（`eeca5b7bbc5c82ed0328b46f33b805802e097bfc`、`peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8`）を検証したところ、`peg-runtime`、`peg-grammar`、`peg-codegen`（`Peg.Codegen.Rust` を含む）、および `peg-lsp` 純粋部（`Interpret`、`Json`、`JsonParser`、`Rpc`）が `emet check` を終了コード `0` で通過した。
また、重複モジュール、`peg-clib`、`peg-hooks`、および `peg-cli` が `E03006` で拒否されることも確認した。

さらに、実行時検証でも主要経路が通過している。
`ulimit -s 65520` と `wasmtime` を用いた `wasm32-wasip1` 実行で、`parseGrammar`（空入力で `EMPTY_LEFT`、通常入力で `CHECK_OK`）、`Peg.Lsp.Interpret.interpreted`（`INTERP_RIGHT`）、および `Peg.Codegen.generateFromSource`（ファイル名置換後に実 `peg-hs gen` とバイト一致）が動作し、Wasm 出力に `hs_init`、`libHSrts`、および `libc` を含まないことを確認した。
加えて、生成パーサ `MiniCalc.hs` と `peg-runtime` の組み合わせは、既定スタック上で `check`、ネイティブ実行形式、および `wasm32-wasip1` のすべてが終了コード `0` かつ標準出力 `4202` で完了した。

しかし、4 パッケージを結合した大規模バイナリに対して、`tett23/mimoid` `984a8d4ea05daf28fe8030482c9717351fd33402` 由来の 2 件のブロッカーだけが残っている。
第 1 は、Mach-O の `__DATA` と `__DATA_CONST` のセグメントサイズが `0x4000`（`16,384` バイト）に固定されており、`.data = 21,032 B` の結合バイナリが `dyld` で異常終了することである。
第 2 は、既定のスレッドスタック（`8 MiB`）上で `emet build` が `thread 'main' has overflowed its stack`（終了コード `134`）で停止することである。

これら 2 件の修正は上流提案 `tett23/mimoid ADR 0155` で行う。
そこで本 ADR は、`tett23/mimoid ADR 0155` 実装済みコミットへの固定 rev 追従と、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 完了に向けた接続方針を定める。

## 調査した事項

`tett23/emet` 提案用 worktree `ec716a4e460d11ad8c7c78e77cb231ece520c0ca` において、固定 rev `984a8d4ea05daf28fe8030482c9717351fd33402` の記録箇所を確認した結果は次のとおりである。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56`
- `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`
- 既存の固定 rev 検証テスト 10 ファイル: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`

また、2 件のブロッカーの実行観測結果は次のとおりである。

- Mach-O ロード失敗: 結合 4 パッケージのネイティブ出力（`.data = 21,032 B`）を実行すると `dyld[61742]: section '__data' end address 0x100B61228 is beyond containing segment's end address 0x100B60000` で終了コード `134` となった。
- 既定スタック失敗: 結合 4 パッケージ（`core_funcs=3861`、`ssa_funcs=13708`、`mcor_bytes=3,531,805 B`）の `emet build` は `aarch64-apple-darwin` と `wasm32-wasip1` の双方（debug と release）で `thread 'main' has overflowed its stack`（終了コード `134`）となり、`--emit mcore-ir` は既定スタックで成功した。`ulimit -s 65520` を付けると両ターゲットでビルドに成功した（`typecheck` `39.9s`、`thunk_transforms` `6.8s`、`simplify_core` `7.9s`、合計約 `56s`）。

なお、[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md) 由来の既存ズレとして、`formal/McoreIr.lean:538-559` の `v2KnownFlagsMask` が `127`（`0x007F`）のまま、`docs/specifications.md:422-423,441` にも `0x007F` / `127` の記述が残っている（`docs/specifications.md:433` は `0x00FF` と記述）。
この点は本 ADR の範囲外とし、別のフォローアップ ADR または修正で扱う。

## 実装すること

### 1. `tett23/mimoid ADR 0155` 実装コミットへの固定 rev 追従

`tett23/mimoid ADR 0155` が実装およびマージされたコミット SHA を、`Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に、`README.md`、`README.ja.md`、`docs/specifications.md`（`431` 行目の rev 表記と本 ADR へのリンク `adr/0126-mimoid-macho-data-segment-and-stack-sync.md` の追記）、および既存の固定 rev 検証テスト 10 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`）を更新する。

### 2. `tests/adr0126.rs` による固定 rev と修正の結合検証

`tests/adr0126.rs` を追加し、固定 rev の全箇所一致と、`tett23/mimoid ADR 0155` が解消した 2 件の動作を検証する。
具体的には、`obj.data_size` が `16,384` バイトを超える Mach-O 出力が `aarch64-apple-darwin` 上で `dyld` エラーなく実行できること、および既定 `8 MiB` スレッドから `emet build`（`aarch64-apple-darwin` と `wasm32-wasip1`）を実行してスタックオーバーフローせず完了することを確認する。

### 3. [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 完了への接続

本 ADR の実装をマージした直後に、`.worktrees/impl-adr-0118` を新しい `mimoid` 固定 rev 上へ統合する。
そのうえで、`ulimit -s` を変更しない既定スタック上で、結合 4 パッケージのネイティブおよび `wasm32-wasip1` のフル E2E 検証を実行して [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) をマージする。

## 実装しないこと

- Emet の `src/` 側で `ulimit` 案内や独自ワーカー生成を追加する回避策は行わない（`tett23/mimoid ADR 0155` でライブラリ境界に集約するため）。
- `formal/McoreIr.lean:538-559` の `v2KnownFlagsMask`（`127` 対 `255`）および `docs/specifications.md:422-423,441` の `0x007F` 対 `0x00FF` の整合修正は、本 ADR の範囲外とし別作業で扱う。
- `peg-hs` ソースコード側の回避修正（データ量削減やモジュール分割）は行わない。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md:431`、既存の固定 rev 検証テスト 10 ファイル、および `tests/adr0126.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0155` 実装済み rev）を指す。
- I2: Emet 経由で生成した `aarch64-apple-darwin` Mach-O 実行形式は、`__data` が `16,384` バイト（`PAGE_SIZE`）を超えても `dyld` のセグメント境界エラーなく実行できる。
- I3: 既定 `8 MiB` スレッドから実行した `emet build`（`aarch64-apple-darwin` および `wasm32-wasip1`）は、`ulimit -s` を変更せずに大規模モジュール（`core_funcs` が数千規模）でスタックオーバーフローを起こさない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、文書 3 ファイル、既存テスト 10 ファイル、および `tests/adr0126.rs` の rev を比較 | すべて同一の `tett23/mimoid ADR 0155` 実装済みコミット SHA と一致する | I1 |
| `.data` が `16,384` バイトを超える Emet プログラムを `aarch64-apple-darwin` で `emet build` して実行 | `dyld` エラーなしで終了コード `0` を返す | I2 |
| 深いネストまたは大規模なモジュールを既定 `8 MiB` スレッド上で `emet build`（ネイティブと `wasm32-wasip1`） | `stack overflow` なしで終了コード `0` を返す | I3 |

## 受けいれ条件

- A1: `cargo test --locked --all-targets`（`tests/adr0126.rs` および更新済み固定 rev 検証テスト 10 ファイルを含む）が通過する。
- A2: `aarch64-apple-darwin` 環境で、`.data` が `16,384` バイトを超える Mach-O 実行形式が `dyld` エラーなく実行できる。
- A3: `ulimit -s` を変更しない既定スタック上で、Emet のネイティブおよび `wasm32-wasip1` ビルドが大規模結合モジュール（`tett23/emet ADR 0118` の 4 パッケージ構成）でスタックオーバーフローせずに完了し、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の E2E 検証へ接続できる。

## テスト設計

- `tests/adr0126.rs` を追加し、次のテストを実装する。
  - `adr0126_i1_a1_mimoid_rev_pinned`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存テスト 10 ファイルが `tett23/mimoid ADR 0155` 実装済み rev で一致することを検証する。
  - `adr0126_i2_a2_macho_large_data_executes`（`#[cfg(all(target_os = "macos", target_arch = "aarch64"))]`）: `.data` が `16,384` バイトを超えるプログラムを `emet build` で生成し、実行して終了コード `0` を検証する。
  - `adr0126_i3_a3_large_module_builds_on_default_stack`: `8 * 1024 * 1024` バイトのスレッドから大規模または深いネストのプログラムを `emet build`（ホストネイティブおよび `wasm32-wasip1`）でビルドし、スタックオーバーフローせずに終了コード `0` を返すことを検証する。
- 既存の `tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、および `tests/adr0124.rs` の固定 rev 定数を更新する。

## トレードオフ

Emet の CLI エントリ側だけで大きなスレッドスタックを割り当てる回避策もあるが、ライブラリとして Emet や `mimoid` を呼ぶ経路やテストハーネスでは引き続きオーバーフローが残る。
上流 `tett23/mimoid ADR 0155` で Mach-O 出力とライブラリ境界スタックの両方を修正し、Emet が固定 rev を追従する案は、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、および [ADR 0124](0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md) の方針と一貫している。
また、[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md) で残った `formal/McoreIr.lean` の `v2KnownFlagsMask` 修正を本 ADR に混ぜないことで、差分を [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の 2 ブロッカー解消に集中させられる。

## 参考文献

- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)
- [ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)
- [ADR 0124](0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md)
- `tett23/mimoid ADR 0155`（Mach-O `__DATA` と `__DATA_CONST` の動的セグメントサイズ化およびライブラリ境界での大規模モジュール向けスタック確保）
- `tett23/emet` `ec716a4e460d11ad8c7c78e77cb231ece520c0ca`: `Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:121`、`README.ja.md:126`、`docs/specifications.md:422-423,431,433,441`、`formal/McoreIr.lean:538-559`、`tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`
- `tett23/emet` `.worktrees/impl-adr-0118`（`eeca5b7bbc5c82ed0328b46f33b805802e097bfc`）、`tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8`
