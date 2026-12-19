# ADR 0119: mimoid（peg-hs 向け純粋標準ライブラリシンボル補完）への Emet 追従

Status: accepted-pending

## 文脈

[root ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)（`c39dbe6`）、[root ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)（`5a12e8d`）、および [root ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)（`26bbb76`）の完了により、`peg-hs`（`671b3a6`）のコアパッケージ群は構文解析と安全糖衣検証を通過し、`peg-runtime` 単体はネイティブおよび `wasm32-wasip1` で実行可能になった。

しかし、[2026-12-19 のビルドギャップ調査](../research/2026-12-19-peg-hs-build-gaps-after-adr0117.md) で判明したとおり、`peg-grammar`、`peg-codegen`、および `peg-lsp` は `mimoid-hs`（`5461df6`）の `BASE_LIBRARY` における純粋標準ライブラリシンボルの不足と未再エクスポートによってコンパイルできない。
これらの純粋シンボルは Emet 側で個別に再実装せず、上流 `tett23/mimoid`（計画 ADR: `tett23/mimoid ADR 0139`）の `BASE_LIBRARY` で補完する方針が保守性に優れる。

そこで本 ADR では、`tett23/mimoid ADR 0139` の実装済みリビジョンへ Emet の `Cargo.toml` 固定 rev を更新し、不足していた純粋標準ライブラリシンボルを Emet の `lang = "haskell"` 依存および `hs::` 名前空間から利用できることを検証する要件を定める。

## 調査した事項

`tett23/mimoid`（`5461df6169866caa2138de9234c82baba53793d2`）の `languages/haskell/lib/` を直接確認した結果、不足または未再エクスポートの純粋シンボルは次の 6 モジュール・47 件である。
なお、`tett23/mimoid ADR 0139` 自体は本調査時点の `mimoid` `5461df6` にはまだ存在しない上流計画番号である。

| モジュール | 欠落区分 | シンボル一覧 | 件数 |
| --- | --- | --- | ---: |
| `Data.Text` | 未定義・未エクスポート | `all`, `any`, `breakOn`, `breakOnEnd`, `cons`, `count`, `drop`, `dropEnd`, `dropWhile`, `dropWhileEnd`, `filter`, `foldr`, `head`, `lines`, `span`, `split`, `splitAt`, `stripEnd`, `stripPrefix`, `stripStart`, `stripSuffix`, `take`, `takeWhile`, `takeWhileEnd`, `unwords`, `words` | 26 |
| `Data.Map.Strict` | `Data.Map.Internal` には定義・エクスポート済みだが `Data.Map.Strict` のエクスポート節に未記載 | `elems`, `fromList`, `keys`, `map`, `member`, `null`, `toAscList`, `toList` | 8 |
| `Data.Map.Strict`（および `Data.Map.Internal`） | 両モジュールで未定義・未エクスポート | `filter`, `fromListWith`, `fromSet`, `keysSet`, `mapWithKey` | 5 |
| `Data.Set` | 未定義・未エクスポート | `disjoint` | 1 |
| `Data.Char` | 未定義・未エクスポート | `isAsciiUpper` | 1 |
| `Data.List` | 未定義・未エクスポート | `inits`, `mapAccumL` | 2 |
| `Data.ByteString` | 未定義・未エクスポート（純粋関数のみ） | `breakSubstring`, `isPrefixOf`, `null`, `splitAt` | 4 |

また、`Data.Map.Strict`（`languages/haskell/lib/Data/Map/Strict.hs:3-13`）が公開しているシンボルは現状 `Map`, `empty`, `singleton`, `insert`, `insertWith`, `lookup`, `findWithDefault`, `delete`, `union` のみであり、`Data.Map.Internal` に既にある `elems` 等 8 件を再エクスポートしていないことも確認した。

## 実装すること

1. 上流 `tett23/mimoid` において `tett23/mimoid ADR 0139` が実装・マージされた後、Emet の `Cargo.toml`（14〜15 行）、`Cargo.lock`、および `fuzz/Cargo.lock` の `mimoid` / `mimoid-hs` 固定 rev を当該コミットへ更新する。
2. 既存テスト（`tests/adr0027.rs`, `tests/adr0038.rs`, `tests/adr0113.rs`, `tests/adr0116.rs`, `tests/adr0117.rs`）および `README.md` / `README.ja.md` / `docs/specifications.md` に記された固定 rev を同期更新する。
3. 追従後の `mimoid-hs` を用いて、表の 6 モジュール・47 件の純粋シンボルが `lang = "haskell"` 依存からコンパイル・実行でき、ネイティブと `wasm32-wasip1` の双方で同一の結果を返すことを確認する自動テスト `tests/adr0119.rs` を追加する。

## 実装しないこと

- `Data.ByteString` の I/O 関数（`readFile`, `hGetSome`, `hPut`）およびホストディスパッチ修正（[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) で扱う）。
- `hs::System::Directory` の `is_lib: false` 修正および `emet build --emit exe` の `+x` 権限修正（[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) で扱う）。
- Emet 側での Haskell 標準ライブラリ関数の独自ポリフィル実装。
- `peg-hs` コアパッケージ全体の E2E 統合（[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) で扱う）および GHC 比較ベンチマーク（`docs/roadmap.md` の後続課題）。

## 型とデータ構造

型および境界表現（[ADR 0110](0110-haskell-import-bytestring-text-boundary.md)、[ADR 0114](0114-native-lowering-for-bytestring-and-text.md)）の変更は行わない。
追加されるシンボルはすべて既存の `Text`、`ByteString`、`Map`、`Set`、`Char`、およびリスト型の上に定義される。

## 不変条件

- `I1`: 追従後の `mimoid-hs` `BASE_LIBRARY` において、`Data.Text`（26 件）、`Data.Map.Strict`（再エクスポート 8 件と新規 5 件）、`Data.Set`（`disjoint`）、`Data.Char`（`isAsciiUpper`）、`Data.List`（`inits`, `mapAccumL`）、および `Data.ByteString` 純粋部（`breakSubstring`, `isPrefixOf`, `null`, `splitAt`）がすべてエクスポートされ、型検査・ネイティブビルド・`wasm32-wasip1` ビルドを通過する。
- `I2`: `I1` の各シンボルを境界入力（空文字列・空バイト列・空マップ・空集合・境界インデックス・部分一致なし等）で実行したとき、ネイティブ実行と `wasmtime` による `wasm32-wasip1` 実行の結果が一致する。
- `I3`: `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` の `mimoid` / `mimoid-hs` 固定 rev が同一の `tett23/mimoid` コミットを指す。

### 境界入力表

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空 `Text` に対する `words` / `lines` / `unwords` / `stripPrefix` / `stripSuffix` / `splitAt 0` / `dropEnd 0` / `takeWhileEnd` | GHC 標準仕様と同じ空または恒等結果を返し、ネイティブと Wasm で一致する | `I1, I2` |
| 空 `Map` および重複キー付きリストに対する `fromListWith` / `fromSet` / `keysSet` / `mapWithKey` / `filter` / `toAscList` | 正格値保持・キー昇順・期待件数が保たれ、ネイティブと Wasm で一致する | `I1, I2` |
| 空集合および互いに素・共通要素ありの `Set` に対する `disjoint` | 空集合とは `True`、共通要素ありとは `False` を返す | `I1, I2` |
| `'A'`・`'Z'`・`'a'`・`'0'` に対する `isAsciiUpper` | `'A'` と `'Z'` のみ `True`、他は `False` を返す | `I1, I2` |
| 空リストおよび 3 要素リストに対する `inits` / `mapAccumL` | `inits [] == [[]]` および累積値・変換リストの組を正しく返す | `I1, I2` |
| 空 `ByteString` と非空針バイト列に対する `breakSubstring` / `isPrefixOf` / `null` / `splitAt` | 一致なし・境界位置・`null` 判定が正しく、ネイティブと Wasm で一致する | `I1, I2` |
| ビルド設定ファイル（`Cargo.toml`, `Cargo.lock`, `fuzz/Cargo.lock`） | `mimoid` と `mimoid-hs` が単一の固定 rev で一致する | `I3` |

## 受けいれ条件

- `A1`: `tett23/mimoid ADR 0139` の実装済み rev が Emet の `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定されている。
- `A2`: `tests/adr0119.rs` により、`I1` の全 47 件が `lang = "haskell"` 依存からコンパイルでき、ネイティブと `wasm32-wasip1` の双方で期待結果が一致することを自動テストで確認できる。
- `A3`: 既存の `tests/adr0103.rs`、`tests/adr0110.rs`、`tests/adr0111.rs`、`tests/adr0112.rs`、`tests/adr0115.rs`、`tests/adr0116.rs`、`tests/adr0117.rs` が回帰なく通過する。
- `A4`: `README.md`、`README.ja.md`、および `docs/specifications.md` の `mimoid` 固定 rev 記述が更新されている。

## テスト設計

結合テストは `tests/adr0119.rs` に配置し、各テスト名は `adr0119_i<番号>_...` または `adr0119_a<番号>_...` とする。

- `adr0119_i1_i2_a2_data_text_missing_symbols_parity`: `Data.Text` の追加 26 シンボルを境界入力（空文字列・区切り連続・前後空白・範囲外 `take`/`drop`/`splitAt`）で呼び出し、ネイティブと `wasm32-wasip1` の結果一致を検証する。
- `adr0119_i1_i2_a2_containers_char_list_bs_symbols_parity`: `Data.Map.Strict` の再エクスポート 8 件および新規 5 件、`Data.Set.disjoint`、`Data.Char.isAsciiUpper`、`Data.List.{inits,mapAccumL}`、ならびに `Data.ByteString.{breakSubstring,isPrefixOf,null,splitAt}` を境界入力で呼び出し、ネイティブと `wasm32-wasip1` の結果一致を検証する。
- `adr0119_i3_a1_mimoid_rev_consistency`: `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` の `mimoid` / `mimoid-hs` rev 一致を検証する。

## トレードオフ

Emet 側で不足関数をラップして回避する案は上流待ちを省けるが、`mimoid-hs` の標準ライブラリと二重管理になり、無改造の `peg-hs` をそのまま読み込む目的とも反する。
そのため本 ADR では、上流 `tett23/mimoid ADR 0139` の実装完了後に固定 rev を追従する方式を採る。
一方で、I/O 系やネイティブホストディスパッチの課題は変更性質が異なるため [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) へ分離し、純粋標準ライブラリの追従と独立にレビュー・検証できるようにする。

## 参考文献

- `tett23/emet`: [2026-12-19 のビルドギャップ調査](../research/2026-12-19-peg-hs-build-gaps-after-adr0117.md)、[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)、[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)、[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)
- `tett23/mimoid`（`5461df6169866caa2138de9234c82baba53793d2`）: `languages/haskell/lib/{Data/Text.hs,Data/Map/Strict.hs,Data/Map/Internal.hs,Data/Set.hs,Data/Char.hs,Data/List.hs,Data/ByteString.hs}`（上流計画: `tett23/mimoid ADR 0139`）
- `tett23/peg-hs`（`671b3a6e13bb5f19a1448b9944cf271add9ded14`）: `packages/peg-grammar/src/`、`packages/peg-codegen/src/`、`packages/peg-lsp/src/`
