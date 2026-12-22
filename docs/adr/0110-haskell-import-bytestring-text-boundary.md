# ADR 0110: Haskell import 境界への ByteString と Text の型マッピングと変換ラッパの追加

Status: superseded [{"part":"ByteString と Text の境界の変換","by":["docs/adr/0153-keep-haskell-types-distinct.md"],"kind":"replace","note":"自動の変換をやめ、std::Haskell の関数の中身に使う"}]

## 文脈

[ADR 0103](0103-import-haskell-modules-via-mimoid.md) で導入した Haskell モジュール直接 import 機構は、Emet と Haskell の境界で値の表現を相互変換する責務を持つ。
しかし、[peg-hs の Emet Haskell import 到達範囲調査（2026-12-18）](../research/2026-12-18-peg-hs-haskell-import-coverage.md) で、`Data.ByteString.ByteString` を境界で受け渡すと型検査とビルドを通過した上で実行時に `SIGSEGV`（`exit=139`）で異常終了することが判明した。

同じ調査で、`Data.Text.Text` についても境界マッピングが定義されていないことが確認された。
実用的な Haskell ライブラリを Emet から安全に呼び出すには、`HsBoundaryTy` に `ByteString` と `Text` の型マッピングおよび安全な境界変換ラッパを追加する必要がある。

## 調査した事項

[src/haskell_import.rs](../../src/haskell_import.rs#L38-L54) の `HsBoundaryTy` 列挙型には、`Int`、`Bool`、`Char`、`Unit`、`Float`、`List`、`Maybe`、`Either`、`Tuple`、`Data`、`Poly` の 11 バリアントのみが定義されている。
`ByteString` と `Text` に対応するバリアントは存在しない。

`HsBoundaryTy` への変換関数である [hs_ty_to_boundary](../../src/haskell_import.rs#L623-L678) は、`data_map` に登録されていない型コンストラクタを `HsBoundaryTy::Poly` へフォールバックさせる。
一方、Emet 側の型式を変換する [type_expr_to_boundary_ty](../../src/haskell_import.rs#L362-L419) は未知のコンストラクタを `HsBoundaryTy::Data` に写す。

境界変換を生成する [conv_hs_to_emet と conv_emet_to_hs](../../src/haskell_import.rs#L1342-L1505) は、`HsBoundaryTy::Poly` に対して値変換を行わず、`conv_hs_to_emet` でサンクの強制（`force_thunk_boundary`）だけを行う。
さらに、`hs_ty_to_emet`（[src/haskell_import.rs](../../src/haskell_import.rs#L586-L594)）は `ByteString` と `Text` をそのまま `EmetTy::Con` へ写すため、型検査は Emet の組み込み型と一致して通過する。

ところが、実行時表現は `mimoid` 側と Emet 側で異なる。
`mimoid` 側の `Data.ByteString.Internal.ByteString`（`tett23/mimoid` `languages/haskell/lib/Data/ByteString/Internal.hs:19-25`）は `prim'bytesNew` や `prim'bytesLen` などのプリミティブ（`FrontendPrimOp::Bytes*`）が直接扱う `Bytes` 値として表現される。
また、`Data.Text.Internal.Text`（`tett23/mimoid` `languages/haskell/lib/Data/Text/Internal.hs:18`）は `data Text = Text Array Int Int`（`Array` は `Data.ByteString.Internal.ByteString` の型シノニム）の 3 フィールドの代数的データ型として表現される。

一方、Emet 側の `ByteString`（[stdlib/ByteString.emet](../../stdlib/ByteString.emet#L9-L11)）と `Text`（[stdlib/Text.emet](../../stdlib/Text.emet#L1-L7)）はそれぞれ独自の組み込み表現を持つ。
標準ライブラリには相互変換のための組み込み関数 `ByteString.fromBytes :: Bytes -> ByteString`、`ByteString.toBytes :: ByteString -> Bytes`、`Text.Encoding.encodeUtf8 :: Text -> ByteString`、および `Text.Encoding.decodeUtf8Lenient :: ByteString -> Text`（[stdlib/Text/Encoding.emet](../../stdlib/Text/Encoding.emet#L1-L5)）が用意されている。
この表現の不一致を素通ししたことが、`ByteString` 境界での実行時 `SIGSEGV` の原因である。

## 実装すること

1. `HsBoundaryTy` へのバリアント追加と型マッピングの統一:
   `HsBoundaryTy` に `ByteString` と `Text` を追加し、`hs_ty_to_boundary` および `type_expr_to_boundary_ty` で修飾名と非修飾名の双方（`ByteString`、`Data.ByteString.ByteString`、`Data.ByteString.Internal.ByteString`、および `Text`、`Data.Text.Text`、`Data.Text.Internal.Text`）をそれぞれのバリアントへ写す。
2. `ByteString` 境界変換ラッパの生成:
   `conv_emet_to_hs` では Emet の `ByteString` に対して `ByteString.toBytes` を呼び出して Haskell 側の `Bytes` 表現へ変換し、`conv_hs_to_emet` ではサンクを強制した後に `ByteString.fromBytes` を呼び出して Emet の `ByteString` へ変換する。
3. `Text` 境界変換ラッパの生成:
   `conv_emet_to_hs` では `Text.Encoding.encodeUtf8` と `ByteString.toBytes` で UTF-8 バイト列の `Bytes` を得て、`Data.Text.Internal.Text` コンストラクタ（配列、オフセット `0`、バイト長）を構築する。
   `conv_hs_to_emet` ではサンクを強制した `Data.Text.Internal.Text` をパターンマッチで配列、`off`、`len` の 3 フィールドに分解し、配列を `ByteString.fromBytes` で変換した上で `ByteString.slice off len` と `Text.Encoding.decodeUtf8Lenient` を適用して Emet の `Text` を得る。
4. コンテナ型と代数的データ型への再帰適用:
   `List`、`Maybe`、`Either`、タプル、およびユーザー定義の代数的データ型フィールドに `ByteString` や `Text` が含まれる場合も、既存の再帰変換経路を通じて要素ごとに変換ラッパを適用する。

## 実装しないこと

- `Data.ByteString.Lazy.ByteString` および `Data.Text.Lazy.Text` の境界マッピングと変換。
- `mimoid-hs` の `derive.rs:269` における `deriving` 再パース不備や、`StrictHaskell2010` による GHC 拡張拒否の解消。
- Emet と `mimoid-hs` における `ByteString` および `Text` の内部表現の統一。

## 型とデータ構造

[src/haskell_import.rs](../../src/haskell_import.rs#L38-L54) の `HsBoundaryTy` に次の 2 バリアントを追加する。

```rust
pub enum HsBoundaryTy {
    Int,
    Bool,
    Char,
    Unit,
    Float,
    ByteString,
    Text,
    List(Box<HsBoundaryTy>),
    Maybe(Box<HsBoundaryTy>),
    Either(Box<HsBoundaryTy>, Box<HsBoundaryTy>),
    Tuple(Vec<HsBoundaryTy>),
    Data {
        name: String,
        qualified_name: String,
        args: Vec<HsBoundaryTy>,
    },
    Poly,
}
```

## 不変条件

- I1: Emet と Haskell の境界で正格 `ByteString` をどちらの向きに渡しても、コンパイルとネイティブ実行が `SIGSEGV` なく完了し、バイト列の長さと各バイトの値が保存される。
- I2: Emet と Haskell の境界で正格 `Text` をどちらの向きに渡しても（Haskell 側で非ゼロのオフセットを持つスライスを含む）、UTF-8 文字列の内容が保存される。
- I3: `ByteString` または `Text` が `List`、`Maybe`、`Either`、タプル、あるいは代数的データ型のフィールドとして境界を通過する場合も、すべての要素とフィールドの値が保存される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空の `ByteString`（長さ 0）を Emet と Haskell 間で往復する | 長さ 0 の空 `ByteString` が返り、`exit=0` で終了する | I1 |
| `0x00` と `0xFF` を含む `ByteString` を Emet から Haskell へ渡し加工して返す | すべてのバイト値と長さが一致する | I1 |
| 空の `Text`（`""`）を Emet と Haskell 間で往復する | 空の `Text` が返り、`exit=0` で終了する | I2 |
| 非 ASCII 文字を含む `Text`（`"aé界"`）と Haskell 側の非ゼロオフセット `Text` スライスを受け渡す | 期待する部分文字列が UTF-8 として一致する | I2 |
| `Maybe ByteString`（`Nothing` と `Just bs`）および `List Text` を境界で受け渡す | コンテナ構造と各要素の値が保たれる | I3 |

## 受けいれ条件

- A1: `tests/adr0110.rs` が不変条件 `I1` から `I3` までを検証し、`cargo test --locked --test adr0110` がすべて通過する。
- A2: `ByteString` と `Text` を境界で受け渡すプロジェクトをネイティブバイナリとしてビルドおよび実行したとき、`exit=0` で期待出力を返し、`SIGSEGV`（`exit=139`）が発生しない。

## テスト設計

`tests/adr0110.rs` に次のテスト関数を実装する。
`adr0110_i1_bytestring_roundtrip_preserves_bytes` は、空および任意バイト列を含む `ByteString` を Emet と Haskell 間で往復させ、長さと各バイトの一致を検証する。
`adr0110_i2_text_roundtrip_and_nonzero_offset_slice` は、マルチバイト UTF-8 文字列および非ゼロオフセットの `Data.Text.Internal.Text` スライスが正しく変換されることを検証する。
`adr0110_i3_nested_bytestring_text_in_containers` は、`List`、`Maybe`、タプル、および独自代数的データ型に入れ子になった `ByteString` と `Text` の境界変換を検証する。
`adr0110_a2_native_exe_no_sigsegv` は、ネイティブ実行バイナリで `ByteString` と `Text` の受け渡しを実行し、終了コード `0` と標準出力を検証する。

## トレードオフ

境界変換ラッパを `src/haskell_import.rs` で生成する方式は、`mimoid-hs` や Emet 本体の `ByteString` と `Text` の内部表現を変更せずに最小限の改修で境界の安全性を確保できる。
一方で、境界を通過するたびに `ByteString.toBytes` や `ByteString.fromBytes`、および UTF-8 変換の計算量 O(n) が発生する。
将来的に大量のバイト列をゼロコピーでやり取りする要件が生じた場合は、内部表現の統合または共有バッファの直接参照を別 ADR で検討する。

## 参考文献

- [peg-hs の Emet Haskell import 到達範囲調査（2026-12-18）](../research/2026-12-18-peg-hs-haskell-import-coverage.md)
- [ADR 0103: mimoid 経由での無拡張 Haskell モジュール直接 import と相互再帰](0103-import-haskell-modules-via-mimoid.md)
- [src/haskell_import.rs](../../src/haskell_import.rs)
- [stdlib/ByteString.emet](../../stdlib/ByteString.emet)
- [stdlib/Text.emet](../../stdlib/Text.emet)
- [stdlib/Text/Encoding.emet](../../stdlib/Text/Encoding.emet)
- `tett23/mimoid` コミット `b6314784cd68d07c44837608b78df65d9150c761`（`languages/haskell/lib/Data/ByteString/Internal.hs`、`languages/haskell/lib/Data/Text/Internal.hs`）
