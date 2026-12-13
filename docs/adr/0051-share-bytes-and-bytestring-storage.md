# ADR 0051: Bytes と ByteString の不変バッファを共有する

Status: accepted-pending

## 文脈

[ADR 0045](0045-bytestring-and-text-types.md) は、独立した型 `ByteString` と、既存の `Bytes` との変換関数を定めた。
同 ADR の境界入力の表は、1 MiB の値を扱う変換で新しいバッファを割り当てないことを求める。
`Bytes` の連結リストから連続したバイト列を得るには、要素を走査して連続バッファを作る必要がある。
そこで、実行時の二つの型が同じ連続バッファを参照できるようにする。

## 調査した事項

Emet のコミット `b3424d1` では、評価器の [`pack_bytes` と `unpack_bytes`](../../src/eval.rs) が `Bytes` を `Nat` の連結リストに詰め直し、取り出すときには `Vec<u8>` を作る。
`Bytes.length`、`Bytes.index`、`Bytes.slice` の評価もこの取り出しを通る。
[同ファイル](../../src/eval.rs) の `value_to_runtime` と `runtime_to_value` が、内部値と公開 Rust 値を変換する。

[FFI の `value_to_json`](../../src/ffi.rs) は公開の `Value::Data` を `$data` として符号化する。
[`File.readBytes` のホスト実装](../../src/runtime/mod.rs) も公開の `Value` を介して値を返す。
また、[`FrozenVal`](../../src/eval.rs) はテストワーカー間で値を運ぶため、凍結値が共有するバッファにはスレッド間で受け渡せる参照が必要である。

## 実装すること

本 ADR は、[ADR 0045](0045-bytestring-and-text-types.md) の「実装すること」の第 1 節にある packed 表現の所有方法と、I2 の境界入力の表にある `Bytes` との変換の扱いを具体化する。
直接評価器と mSSA VM の内部では、`Bytes` と `ByteString` に同じスライス型を使う。
内部値のタグは型ごとに分け、型検査でも引き続き別の型として扱う。
凍結と復元でも、同じバッファと範囲を引き継ぐ。

`ByteString.fromBytes` と `ByteString.toBytes` は、元のバッファの参照と範囲を引き継いで、変換先の型で包む。
変換はバイト数に依存しない。
`Bytes.slice` は、既存の範囲の解釈に従って同じバッファ上の範囲を作る。
`Bytes.length`、`Bytes.null`、`Bytes.index` は内部スライスを直接参照する。
長さを変える連結や、公開値への変換では、必要に応じて新しい領域を確保する。

公開 Rust API では、`Bytes` の `Value::Data` と既存の `List Nat` フィールドを維持する。
C ABI では、`Bytes` の `$data` と [ADR 0045](0045-bytestring-and-text-types.md) が定めた `ByteString` の `$bytestring` を維持する。
外部から渡された公開値を取り込むときにバイトを検証し、内部バッファを作ってよい。
公開値へ戻すときは、現在のスライス範囲の要素だけを変換する。
Emet の `Bytes` API と `File.readBytes` のシグネチャおよび公開値の形式を維持する。

## 実装しないこと

共有バッファを Rust API や C ABI で直接受け渡すインタフェースは今回の対象外とする。
`Text` とバイト列の間の変換は [ADR 0045](0045-bytestring-and-text-types.md) の符号化と復号の規則に従う。

## 型とデータ構造

次の疑似コードは、共有対象と内部値のタグを示す。

```text
ByteSlice = { buf: Arc<[u8]>, start: usize, end: usize }
TextSlice = { buf: Arc<str>, start: usize, end: usize }

RuntimeVal = ... | Bytes(ByteSlice) | ByteString(ByteSlice) | Text(TextSlice)
FrozenVal  = ... | Bytes(ByteSlice) | ByteString(ByteSlice) | Text(TextSlice)
VmVal      = ... | Bytes(ByteSlice) | ByteString(ByteSlice) | Text(TextSlice)
```

範囲はバッファに対する半開区間で、`start <= end <= buf.len()` を満たす。
`TextSlice` の両端は UTF-8 の文字境界とする。
[ADR 0045](0045-bytestring-and-text-types.md) の `Rc` は `Arc` に置き換え、凍結値が実行時のバッファを共有できるようにする。

## 不変条件

- I1: 内部の `Bytes` と `ByteString` の相互変換は、元と同じバッファおよび範囲を変換先の型で参照する。
- I2: 部分スライスと凍結・復元は同じバッファを参照し、各値は自分の範囲のデータだけを返す。
- I3: 公開の `Bytes` と `ByteString` は従来の定義どおり別々の形式で符号化され、受け渡しの前後でデータが一致する。
- I4: Emet の型検査は `Bytes` と `ByteString` の間の暗黙の変換を拒否する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空の内部 `Bytes` を相互変換 | 同じバッファと空の範囲を参照する | I1 |
| 1 MiB の値から切り出した内部スライスを変換して凍結・復元 | 同じバッファと範囲を参照する | I1, I2 |
| 複数バイトの文字を含む部分 `Text` を凍結・復元 | 同じバッファと UTF-8 の文字境界を保つ | I2 |
| 両端を切り出した `Bytes` と `ByteString` を Rust API と C ABI で往復 | 各形式で切り出した範囲の値を復元する | I3 |
| `Bytes` を要求する関数に `ByteString` を直接渡す | 型不一致になる | I4 |

## 受けいれ条件

- A1: 直接評価器と mSSA VM で、1 MiB の内部 `Bytes` から切り出した範囲を相互変換して元と同じバッファを参照し、公開値に戻したときに同じ範囲のバイト列を返す。
- A2: 既存の `Bytes` 操作、`File.readBytes`、Rust API と C ABI の回帰テスト、および [ADR 0045](0045-bytestring-and-text-types.md) のテストが通る。

## テスト設計

`adr0051_i1_a1_shared_buffer` は直接評価器と mSSA VM の内部テストに置く。
空、一バイト、1 MiB の入力を使い、部分範囲を両方向に変換し、`Arc::ptr_eq` と範囲を照合する。
公開値に戻したときのバイト列も比較する。

`adr0051_i2_freeze_and_slice` は `Bytes.slice` で範囲を作り、凍結値を別のスレッドに渡して復元する。
バッファの同一性と範囲を照合し、複数バイトの文字を含む `Text` でも文字境界を確かめる。

`adr0051_i3_a2_public_round_trip` は部分スライスが Rust API の公開値と C ABI の既存の形式で往復することを確かめる。
既存の `Bytes` API とファイル読み込みのテストも実行する。
`adr0051_i4_distinct_types` は両方向の暗黙変換が型エラーになることを確かめる。

## トレードオフ

参照カウント付きの共有により、変換のたびにバイトをコピーするコストがなくなる。
`Arc` の参照カウントはアトミックに更新する。
小さな部分スライスを長期間保持すると、元の大きなバッファも保持し続ける。
公開形式を維持するため、ホストとの境界でリストを作るコストは残る。

## 参考文献

- [ADR 0045](0045-bytestring-and-text-types.md)
- [評価器](../../src/eval.rs)
- [mSSA VM](../../src/compiler/mssa.rs)
- [C ABI](../../src/ffi.rs)
