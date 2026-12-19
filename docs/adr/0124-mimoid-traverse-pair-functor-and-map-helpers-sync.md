# ADR 0124: mimoid（`Prelude.traverse`、`Functor ((,) a)`、`Data.Map` と `Data.Text` 補完）追従

Status: accepted-pending

## 文脈

[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md) により、Emet（`3cf2731a627e851acbb5dcfc5599eb0dffaf42d7`）の内蔵コンパイラは `tett23/mimoid` `c2a6c70f708031b8a52cf21888286bac3a3fe52b` に固定された。
そのうえで [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)（`accepted-pending`）の試作 `.worktrees/impl-adr-0118`（`CombinedHaskellProgram`）を `tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8` に適用したところ、主要モジュール群の `emet check` が終了コード 0 で通過した。
通過した範囲は、`Peg.Codegen`（推移依存 17 モジュール）、`Peg.Grammar.Import.Files`（2 モジュール）、`Peg.Lsp.Json` と `JsonParser`（5 モジュール）、`Peg.Lsp.Rpc`（6 モジュール）、`Labels`（18 モジュール）、`Lint`（5 モジュール）、`Format`（12 モジュール）、`Outline`（13 モジュール）、`Constructors`（19 モジュール）、および `HighlightDefinition`（2 モジュール）である。

一方で、`peg-runtime`、`peg-grammar`、`peg-codegen`（`Peg.Codegen.Rust` を含む）、および `peg-lsp` 純粋部の全体を通じて、4 件の上流 `mimoid-hs` 標準ライブラリ不足だけが残った。
それらは、`Prelude.traverse`、`Prelude` の `Functor ((,) a)`、`Data.Map.Internal` の `Traversable (Map k)`、および `Data.Map.Strict.mapMaybe` である。
さらに、`HighlightTextMate.hs`、`Incremental.hs`、`Interpret.hs`、および `Peg/Codegen/Rust.hs` の静的確認により、`Data.Map.Strict.(!)` の再エクスポート漏れと `Data.Text.map` の不在の 2 件も確認された。

これら 6 件の補完は上流提案 `tett23/mimoid ADR 0153` で行う。
そこで本 ADR は、`tett23/mimoid ADR 0153` 実装済みコミットへの固定 rev 追従と、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 完了に向けた接続方針を定める。

## 調査した事項

`tett23/emet`（提案用 worktree `980b1772d995f751360a8aef01aeb5fd07fa8138`、`main` および `.worktrees/impl-adr-0118` の `3cf2731a627e851acbb5dcfc5599eb0dffaf42d7`）と `tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8` を確認した結果は次のとおりである。

### 1. 固定 rev の記録箇所

現在、固定 rev `c2a6c70f708031b8a52cf21888286bac3a3fe52b` は次のファイルに記録されている。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56` および `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`
- 固定 rev 検証テスト 9 ファイル: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`

### 2. 残りの上流 `mimoid-hs` 不足と `peg-hs` の該当箇所

`tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8` で残った 4 件のブロッカーと、静的確認で判明した 2 件の欠落は次のとおりである。

- `Prelude.traverse`: `HighlightTextMate.hs:53,87,106,148,424,426`、`Incremental.hs:160`、`Interpret.hs:551-554,589`
- `Functor ((,) a)`: `Interpret.hs:296,307,309-314,320,619`
- `Traversable (Map k)`: `Interpret.hs:551-554`
- `Data.Map.Strict.mapMaybe`: `packages/peg-codegen/src/Peg/Codegen/Rust.hs:1783`
- `Data.Map.Strict.(!)`（静的確認で判明）: `Interpret.hs:577,578,581,606,607`
- `Data.Text.map`（静的確認で判明）: `packages/peg-codegen/src/Peg/Codegen/Rust.hs:1815`

なお、`tett23/mimoid` `c2a6c70f708031b8a52cf21888286bac3a3fe52b` に `Data.Map.Lazy` は存在せず、`Interpret.hs:60` が `ML` としてインポートするのは `Data.Map` である（`import qualified Data.Map as ML`）。
Emet 側の `src/haskell_import.rs` や診断帰属の不具合は今回の検証では新たに観測されていない。

## 実装すること

### 1. `tett23/mimoid ADR 0153` 実装コミットへの固定 rev 追従

`tett23/mimoid ADR 0153` が実装およびマージされたコミット SHA を、`Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存の固定 rev 検証テスト 9 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`）を更新する。

### 2. `tests/adr0124.rs` による固定 rev と上流機能の結合検証

`tests/adr0124.rs` を追加し、固定 rev の全箇所一致と、`tett23/mimoid ADR 0153` が追加した 6 件（`Prelude.traverse`、`Functor ((,) a)`、`Traversable (Map k)`、`Data.Map.Strict.mapMaybe`、`Data.Map.Strict.(!)`、および `Data.Text.map`）が Emet 経由のネイティブおよび `wasm32-wasip1` で動作して結果一致することを検証する。

### 3. [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 完了への接続

本 ADR の実装をマージした後、`.worktrees/impl-adr-0118` の `CombinedHaskellProgram` 実装を新しい `mimoid` 固定 rev 上へ統合する。
そのうえで、`peg-runtime`、`peg-grammar`、`peg-codegen`（`Peg.Codegen.Rust` を含む）、および `peg-lsp` 純粋部の `emet check` とネイティブおよび `wasm32-wasip1` での E2E 検証を完了する。

## 実装しないこと

- `peg-hs` ソースコード側での回避修正（`Data.Traversable` インポートの追加、ペアの `fmap` の展開、`M.mapMaybe` の書き換え、`ML` や `M.!` の置き換え、`T.map` の書き換え）は行わない。
- Emet の `src/haskell_import.rs` における `.cabal` 解析や診断帰属ロジックの変更は、今回のブロッカーと無関係なため行わない。
- `tett23/mimoid` に存在しない `Data.Map.Lazy` に対する回避マッピングを Emet 側へ追加しない。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、既存の固定 rev 検証テスト 9 ファイル、および `tests/adr0124.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0153` 実装済み rev）を指す。
- I2: Emet 経由でコンパイルした Haskell 依存モジュールが、`Prelude.traverse`、`Functor ((,) a)`、`Traversable (Map k)`、`Data.Map.Strict.mapMaybe`、`Data.Map.Strict.(!)`、および `Data.Text.map` をネイティブと `wasm32-wasip1` の双方で実行し、同じ結果を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、文書 3 ファイル、既存テスト 9 ファイル、および `tests/adr0124.rs` の rev を比較 | すべて同一の `tett23/mimoid ADR 0153` 実装済みコミット SHA と一致する | I1 |
| `Data.Traversable` 未インポートで `traverse` をリストと `M.Map` へ適用する Haskell 依存 | ネイティブと `wasm32-wasip1` の双方でコンパイルおよび実行でき結果が一致する | I2 |
| `(+ 1) <$> (10, 41)`、`M.mapMaybe`、`M.!`、および `T.map` を含む Haskell 依存 | ネイティブと `wasm32-wasip1` の双方でコンパイルおよび実行でき結果が一致する | I2 |

## 受けいれ条件

- A1: `cargo test --locked --all-targets`（`tests/adr0124.rs` および更新済み固定 rev 検証テスト 9 ファイルを含む）が通過する。
- A2: `tett23/mimoid ADR 0153` の 6 件すべてを利用する Haskell 依存が、Emet 経由のネイティブおよび `wasm32-wasip1` の双方でコンパイルおよび実行でき、出力が一致する。
- A3: [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の `.worktrees/impl-adr-0118` において、`HighlightTextMate.hs`、`Incremental.hs`、`Interpret.hs`、および `Peg/Codegen/Rust.hs` を含む対象モジュールが `mimoid-hs` 標準ライブラリ不足で停止しなくなる。

## テスト設計

- `tests/adr0124.rs` を追加し、次のテストを実装する。
  - `adr0124_i1_a1_mimoid_rev_pinned`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存 9 テストファイルが `tett23/mimoid ADR 0153` 実装済み rev で一致することを検証する。
  - `adr0124_i2_a2_traverse_pair_functor_map_text_native_and_wasi`: `Prelude.traverse`（リストと `Map`）、`Functor ((,) a)`、`Data.Map.Strict.mapMaybe`、`Data.Map.Strict.(!)`、および `Data.Text.map` を含む Haskell 依存を Emet 経由でネイティブと `wasm32-wasip1` の双方で実行し、出力一致を検証する。
- 既存の `tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、および `tests/adr0123.rs` の固定 rev 定数を更新する。

## トレードオフ

Emet の `src/haskell_import.rs` でソース変換を行い、`Data.Traversable` のインポート注入や `M.mapMaybe` の書き換えで一時回避する案もあるが、構文上の壊れやすい特例が増え、他プロジェクト向けの一般性を損なう。
上流 `tett23/mimoid ADR 0153` で標準ライブラリ自体を補完し、Emet は固定 rev を追従する案は、既存の [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md) や [ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md) と一貫しており、Emet 本体の複雑化を防げる。

## 参考文献

- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)
- [ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)
- `tett23/mimoid ADR 0153`（`Prelude` への `traverse` と `Functor ((,) a)` 追加、および `Data.Map` と `Data.Text` の不足要素補完）
- `tett23/emet` `3cf2731a627e851acbb5dcfc5599eb0dffaf42d7`: `Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`、`tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`
- `tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8`: `packages/peg-grammar/src/Peg/Grammar/HighlightTextMate.hs:53,87,106,148,424,426`、`packages/peg-grammar/src/Peg/Grammar/Incremental.hs:160`、`packages/peg-grammar/src/Peg/Grammar/Interpret.hs:60,296,307,309-314,320,551-554,577,578,581,589,606,607,619`、`packages/peg-codegen/src/Peg/Codegen/Rust.hs:1783,1815`
