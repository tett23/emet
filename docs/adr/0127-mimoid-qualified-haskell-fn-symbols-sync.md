# ADR 0127: mimoid（公開 Haskell 関数シンボルの常時モジュール修飾）追従

Status: accepted-pending

## 文脈

[ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md) により、Emet の内蔵コンパイラは `tett23/mimoid` `66476f65f6cb443a185c2b7211dcc1b29bec4eba` に固定された。
そのうえで [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の `.worktrees/impl-adr-0118`（`af809412a160cc7427f40b41274610e73b0d3429`、`CombinedHaskellProgram` の未コミット変更を含む、`peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8`）を既定の `8 MiB` スレッドスタック（`ulimit -s` の変更なし）で検証した。
この検証では、4 パッケージ結合ビルド（`peg-runtime`、`peg-grammar`、`Peg.Codegen.Rust` を含む `peg-codegen`、および `peg-lsp` 純粋部の `Interpret`、`Json`、`JsonParser`、`Rpc`）が `aarch64-apple-darwin`（`14 MiB` 実行形式、`dyld` エラーなし）および `wasm32-wasip1`（`7.5 MiB`、`hs_init`、`libHSrts`、`libc.so`、および `libc.dylib` なし）の双方で成功した。
加えて、`parseGrammar`（正常入力および空入力）、`check`、`generateFromSource`（実 `peg-hs gen` と `4,271` 文字でバイト一致）、`Peg.Lsp.Rpc.maxContentLength`（`33504271`）、`Peg.Lsp.Interpret.interpreted`（既定 `wasmtime` スタックで `1`、終了コード `0`）、`Peg.Codegen.Rust.generateRustFromSource`（1 ルール文法で `58349`、終了コード `0`）、生成パーサ `CalcSample.hs` と `peg-runtime`（ネイティブおよび `wasm32-wasip1` で `63`、終了コード `0`）、および重複モジュールや `peg-clib`、`peg-hooks`、`peg-cli` の `E03006` 拒否がすべて通過している。

しかし、`tett23/mimoid` `66476f65f6cb443a185c2b7211dcc1b29bec4eba` における公開 Haskell 関数シンボル命名の不具合により、複数モジュール間の同名公開関数が衝突する最後の正しさブロッカーが残っている。
具体的には、`Peg.Runtime.Json.renderJson` と `Peg.Lsp.Json.renderJson` が双方とも非修飾の `renderJson` へ降下して `__hs_combined__renderJson` で衝突し、`Peg.Lsp.Json.renderJson` が `Peg.Runtime.Json.renderJson` で上書きされた。
その結果、`wasm32-wasip1` では `wasm trap: wasm unreachable instruction executed`（終了コード `134`）、`aarch64-apple-darwin` では終了コード `1` となった。

この修正は上流提案 `tett23/mimoid ADR 0156` で行う。
そこで本 ADR は、`tett23/mimoid ADR 0156` 実装済みコミットへの固定 rev 追従、同名公開関数衝突の回帰テスト追加、および [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 完了に向けた接続方針を定める。

## 調査した事項

`tett23/emet` 提案用 worktree `29309956e048ef3b93528791cb3727abd0b0f594` において、固定 rev `66476f65f6cb443a185c2b7211dcc1b29bec4eba` の記録箇所を確認した結果は次のとおりである。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56`
- `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`
- 既存の固定 rev 検証テスト 11 ファイル: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`

さらに、`tett23/emet` `.worktrees/impl-adr-0118`（`af809412a160cc7427f40b41274610e73b0d3429`、`src/haskell_import.rs` の未コミット変更を含む）におけるシンボル橋渡し処理を確認した。
`src/haskell_import.rs:2728-2779` では、Emet 側に公開する識別子 `exp.name` と、降下済みコア関数を呼び出すシンボル `prefixed_core_symbol`（`meta.defined_in_hs.contains(&exp.core_symbol)` のとき `format!("{prefix}{}", exp.core_symbol)`）をすでに分離して扱っている。
そのため、`tett23/mimoid ADR 0156` により `exp.core_symbol` が常に `<mod_sym>__<raw>` となれば、Emet 側の `src/haskell_import.rs` を大きく作り直すことなく `Peg.Runtime.Json.renderJson` と `Peg.Lsp.Json.renderJson` を別々のコアシンボルへ接続できる。

また、`tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8` の 4 パッケージ対象 38 ファイルを走査したところ、`renderJson`（`Peg.Runtime.Json`、`Peg.Lsp.Json`）以外にも、`parse`（`Peg.Grammar.SelfHosted`、`Peg.Grammar.SelfHostedSyntax`、`Peg.Lsp.JsonParser`）および `parseRecover`（`Peg.Grammar.SelfHosted`、`Peg.Grammar.SelfHostedSyntax`）が複数モジュールで重複定義および公開されている。
なお、`countedItems`、`labeledNode`、`labeledToken`、および `labeledTokens` はそれぞれ単一モジュールでの定義に対する再エクスポートであり、重複定義ではない。

あわせて、`tett23/emet ADR 0118` の検証では、`wasmtime` の既定呼び出しスタック上で深いサンク強制連鎖が `call stack exhausted` に達することも観測された（`generateFromSource` は `max-wasm-stack=16777216`、`generateRustFromSource` は `max-wasm-stack=67108864` で終了コード `0`、ネイティブ `8 MiB` は既定のまま通過）。
この件は本 ADR の対象外として記録にとどめる。

## 実装すること

### 1. `tett23/mimoid ADR 0156` 実装コミットへの固定 rev 追従

`tett23/mimoid ADR 0156` が実装およびマージされたコミット SHA を、`Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に、`README.md`、`README.ja.md`、`docs/specifications.md`（`431` 行目の rev 表記および本 ADR へのリンク `adr/0127-mimoid-qualified-haskell-fn-symbols-sync.md` の追記）、および既存の固定 rev 検証テスト 11 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`、`tests/adr0126.rs`）を更新する。

### 2. `tests/adr0127.rs` による固定 rev と同名公開関数共存の検証

`tests/adr0127.rs` を追加し、固定 rev の全箇所一致と、同一コンパイル空間内の複数 Haskell モジュール（単一依存内の複数モジュール、および `CombinedHaskellProgram` 相当の複数依存）が同名の公開関数（`renderJson` および `parse`）を異なる型と実装で定義したときに衝突せず正しく実行できることを検証する。
具体的には、ネイティブおよび `wasm32-wasip1` の双方で、双方のモジュールをインポートした Emet プログラムをビルドおよび実行し、各モジュールの戻り値が互いに上書きされないこと、および生成 IR 上で各モジュールのコアシンボルがモジュール修飾されていることを確認する。

### 3. [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 完了への接続

本 ADR の実装をマージした直後に、`.worktrees/impl-adr-0118` を新しい `mimoid` 固定 rev 上へ統合する。
そのうえで、既定の `8 MiB` ホストスタック上で、`Peg.Runtime.Json.renderJson` と `Peg.Lsp.Json.renderJson` を含む結合 4 パッケージのネイティブおよび `wasm32-wasip1` のフル E2E 検証を実行して [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) をマージする。

## 実装しないこと

- Emet の `src/haskell_import.rs` 側で Haskell ソースを書き換えて関数名をリネームする回避策は行わない（`tett23/mimoid ADR 0156` で `mimoid-hs` 側に集約するため）。
- `peg-hs` ソースコード側の関数名変更は行わない。
- `wasmtime` の既定スタックサイズにおける `call stack exhausted`（`generateFromSource` および `generateRustFromSource`）への最適化や `docs/specifications.md` の既存 `v2KnownFlagsMask` ズレ（[ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md) で範囲外とした件）は、本 ADR の範囲外とする。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md:431`、既存の固定 rev 検証テスト 11 ファイル、および `tests/adr0127.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0156` 実装済み rev）を指す。
- I2: 同一プロジェクト内の複数 Haskell モジュール（単一依存および複数依存）が、異なる型または実装を持つ同名の公開関数（`renderJson`、`parse` 等）をエクスポートしても、Emet のビルドはコアシンボルを衝突させず、各モジュールの呼び出しが自身の実装を返す。
- I3: Emet 側で生成される `HaskellExportBridge.raw_core_symbol` は常にモジュール修飾済みシンボル（`<mod_sym>__<raw>`）となり、非修飾名同士の上書きが発生しない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、文書 3 ファイル、既存テスト 11 ファイル、および `tests/adr0127.rs` の rev を比較 | すべて同一の `tett23/mimoid ADR 0156` 実装済みコミット SHA と一致する | I1 |
| 単一の `lang = "haskell"` 依存内の 2 モジュールが同名の `renderJson`（異なる型および戻り値）と `parse` を公開し、Emet から双方を呼ぶ | ネイティブおよび `wasm32-wasip1` で双方が衝突せず期待値を返す | I2, I3 |
| 2 つの `lang = "haskell"` 依存がそれぞれ `renderJson` と `parse` を公開し、`CombinedHaskellProgram` 経由で Emet から双方を呼ぶ | ネイティブおよび `wasm32-wasip1` で双方が衝突せず期待値を返す | I2, I3 |
| [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の 4 パッケージ結合で `Peg.Runtime.Json.renderJson` と `Peg.Lsp.Json.renderJson` の双方を呼び出す | トラップせず双方の実装が正しい出力を返す | I2, I3 |

## 受けいれ条件

- A1: `cargo test --locked --all-targets`（`tests/adr0127.rs` および更新済み固定 rev 検証テスト 11 ファイルを含む）が通過する。
- A2: 複数 Haskell モジュール間で同名の公開関数（`renderJson` および `parse`）を異なる型と実装で定義する Emet プロジェクトが、ネイティブおよび `wasm32-wasip1` の双方で互いに上書きせず正しい出力を返す。
- A3: [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の `.worktrees/impl-adr-0118` を本 ADR の固定 rev へ統合し、結合 4 パッケージで `Peg.Runtime.Json.renderJson` と `Peg.Lsp.Json.renderJson` が双方とも正常動作することを確認できる。

## テスト設計

- `tests/adr0127.rs` を追加し、次のテストを実装する。
  - `adr0127_i1_a1_mimoid_rev_pinned`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存テスト 11 ファイルが `tett23/mimoid ADR 0156` 実装済み rev で一致することを検証する。
  - `adr0127_i2_i3_a2_multi_module_same_name_exports`: 単一の `lang = "haskell"` 依存内の 2 モジュールが、`renderJson`（異なる型と戻り値）および `parse` をそれぞれ公開する Emet プロジェクトを `aarch64-apple-darwin`（またはホストネイティブ）と `wasm32-wasip1` でビルドおよび実行し、各呼び出し結果が混線しないことと、出力 IR のコアシンボルにモジュール修飾が付くことを検証する。
  - `adr0127_i2_i3_a2_multi_dep_same_name_exports`: 2 つの `lang = "haskell"` 依存がそれぞれ `renderJson` と `parse` を公開する構成（[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の `CombinedHaskellProgram` 導入後を想定）で、双方の呼び出しが混線せずに完了することを検証する。
- 既存の `tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`、および `tests/adr0126.rs` の固定 rev 定数を更新する。

## トレードオフ

Emet の `src/haskell_import.rs` でソーステキストの関数名を書き換える回避策や、モジュールごとに別々の `mimoid-hs` コンパイル空間へ分離する回避策もある。
しかし、前者は Haskell 構文や再エクスポートを壊す危険が高く、後者は複数依存間の共有型や推移的インポートを分断して [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の `CombinedHaskellProgram` の前提に反する。
上流 `tett23/mimoid ADR 0156` でコアシンボルの常時モジュール修飾を行い、Emet が固定 rev を追従する案は、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0124](0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md)、および [ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md) の方針と一貫しており、Emet 本体の差分を最小に保てる。

## 参考文献

- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)
- [ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)
- [ADR 0124](0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md)
- [ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md)
- `tett23/mimoid ADR 0156`（公開 Haskell トップレベル関数シンボルのモジュール修飾と `apply_exports` の解決整合）
- `tett23/emet` `29309956e048ef3b93528791cb3727abd0b0f594`: `Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`、`tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`
- `tett23/emet` `.worktrees/impl-adr-0118`（`af809412a160cc7427f40b41274610e73b0d3429`、`src/haskell_import.rs:2728-2779`）
- `tett23/peg-hs` `758ba17ac10421e1ed44ac19466b00e566a635e8`: `packages/peg-runtime/src/Peg/Runtime/Json.hs:65-66`、`packages/peg-lsp/src/Peg/Lsp/Json.hs:69-70`、`packages/peg-grammar/src/Peg/Grammar/SelfHosted.hs:22-27,32-37`、`packages/peg-grammar/src/Peg/Grammar/SelfHostedSyntax.hs:256-261,271-276`、`packages/peg-lsp/src/Peg/Lsp/JsonParser.hs:44-49`、`packages/peg-grammar/src/Peg/Grammar/Types.hs:91-92`、`packages/peg-runtime/src/Peg/Runtime/Syntax.hs:303-304,311-312,315-316`
