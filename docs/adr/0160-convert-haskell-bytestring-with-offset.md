# ADR 0160: Haskell の `ByteString` を、位置と長さを持つ値として変換する

Status: accepted-pending

## 文脈

`tett23/mimoid ADR 0198`（提案中）は、Haskell の `ByteString` を、バイト列そのものから、バイト列、開始の位置、長さの三つを持つ値に変える。
`B.drop` などが写しを作らずに済むようにするためである。
mimoid は、Emet へ渡す値を変換せず、どの場所でもこの三つのフィールドの値のまま渡す。

Emet の `Haskell.fromByteString` と `Haskell.toByteString` は、二つの表現が同じだと仮定する。
仮定したまま mimoid の版を上げると、三つのフィールドの値を、バイト列と思って読むことになる。

この ADR は、二つの関数の中身を決める。

## 調査した事項

Emet は main `ab32fb5` を調べた。
[ADR 0153](0153-keep-haskell-types-distinct.md) は採択済みで、実装は main にまだ無いので、作業中の枝 `impl/adr-0153` の `c49318d` も読んだ。

- Emet の `ByteString` は、ネイティブと wasm では、mimoid のバイト列そのものである。
  main の境界の変換は、`ByteString.toBytes` と `ByteString.fromBytes` を呼ぶだけである（`src/haskell_import.rs:3352-3355`、`3573-3593`）。
- [ADR 0153](0153-keep-haskell-types-distinct.md) の後は、境界で自動に変換せず、`std::Haskell` の関数だけが変換する。
  枝では、`fromByteString` と `toByteString` は、値を評価するだけの関数である（`src/compiler/byte_text_lowering/haskell_conversions.rs:30-31`）。
- `Text` は、今も Haskell の三つのフィールドの値である。
  `fromText` は構築子を作り、`toText` は位置と長さで切り出す（同 `323-353`）。
- Haskell の型の値は、変換の関数のほかでは、中を見ずに受け渡す。

三つのフィールドを持つ型 `B3` を Haskell の依存に書き、手元の `emet 0.1.0` で確かめた。
`B3` の値を、別の関数、`id`、`Map Int B3`、`data` のフィールドを通して渡すと、全て正しい値になった。
`fromByteString` と `toByteString` の新しい中身は、動かしていない。

## 実装すること

### 二つの変換の関数

| 関数 | 中身 |
| --- | --- |
| `fromByteString` | 引数を評価し、`Data.ByteString.Internal.BytesSlice` の構築子で、バイト列、`0`、バイト列の長さを包む。写さない |
| `toByteString` | 引数を評価し、位置が `0` で、長さがバイト列の長さに等しければ、中のバイト列を返す。違えば、使う部分を写す |

構築子のタグは、`Text` と同じく、名前から求める。
二つの関数の型と、評価の時点は、[ADR 0153](0153-keep-haskell-types-distinct.md) のままである。

ほかの受け渡しは変えない。
フィールド、リスト、型変数で渡る `ByteString` も、同じ三つのフィールドの値なので、変換は要らない。
`Text` の変換も変えない。
`Text` の配列は、位置を持たないバイト列のままだからである。

### 遅延の型

`tett23/mimoid ADR 0198` は、遅延の `ByteString` と `Text` を塊のリストに変え、定義するモジュールも移す。
Emet は、これらを、コンストラクタを使えない Haskell の型として、そのまま受け渡す。
main は `Data.ByteString.Lazy.ByteString` と `Data.Text.Lazy.Text` を含む型を拒むが（`src/haskell_import.rs` の `check_ineligible_con_name`）、枝の [ADR 0153](0153-keep-haskell-types-distinct.md) の実装は、この二つを一覧から外している。
この ADR を実装するときに一覧に残っていれば、外す。

### 実装の順

| ADR | 順 |
| --- | --- |
| [ADR 0153](0153-keep-haskell-types-distinct.md) | 先に実装する。変える二つの関数を、この ADR が足すためである |
| `tett23/mimoid ADR 0198` | これを含む版へ上げる変更と、この ADR を、同じ PR で実装する。片方だけでは、`ByteString` を渡すプログラムがメモリを誤って読む |
| [ADR 0151](0151-check-unexported-haskell-constructors.md) | どちらが先でもよい。`ByteString` は「宣言にコンストラクタが無い型」から「どのモジュールもコンストラクタを公開しない型」に移るが、漏れを `_` と示し、`Haskell.toByteString` を勧める結果は同じである |
| [ADR 0159](0159-evaluate-imported-haskell-values-once.md)（提案中） | どちらが先でもよい。上げる版が `tett23/mimoid ADR 0220` も含むなら、三つを同じ PR で実装する |

### 文書

[仕様](../specifications.md)の Haskell の import の節に、次を書く。

- `fromByteString` は写さず、`toByteString` は切り出した値のときだけ写すこと。
- 切り出した値は元のバイト列を残し、`Data.ByteString` の `copy` で避けられること。

## 実装しないこと

- Emet の `ByteString` に位置を持たせること。
- 遅延の `ByteString` と `Text` の変換の関数。
  Haskell の `toStrict` と `fromStrict` を通す。
- `BytesSlice` を、Emet のコードから使えるようにすること。

## 型とデータ構造

新しい型は足さない。
生成する二つの補助の関数は、次の形である。

```text
from_byte_string x = let b = force x in BytesSlice b 0 (BytesLen b)
to_byte_string x = case force x of
  BytesSlice b off len ->
    if off == 0 && len == BytesLen b then b else __emet_bytes_slice off (off + len) b
```

## 不変条件

- I1: 全てのバイト列 `b` で、`toByteString (fromByteString b) == b` である。
- I2: Haskell の `ByteString` の値は、どの道を通って Emet に来ても、`toByteString` で、Haskell での中身と同じバイト列になる。
- I3: 切り出していない値では、`fromByteString` と `toByteString` はバイトを写さない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空、`[0, 127, 255]`、1 MiB の値を往復させる | 同じ値 | I1 |
| Haskell の `B.drop 1`、`B.take 2`、空になる切り出しの結果を `toByteString` に渡す | 切り出した部分 | I2 |
| 切り出した値を、`data` のフィールド、Haskell のリスト、`Map Int ByteString`、`id` を通してから、別の Haskell の関数と `toByteString` に渡す | 直に渡したときと同じ | I2 |
| Emet の関数を Haskell から呼び、切り出した値を渡す | 切り出した部分 | I2 |
| 1 MiB の値を 1,000 回往復させ、mimoid が数える割り当てのバイト数を読む | 1 MiB 未満の増加 | I3 |

## 受けいれ条件

- A1: 不変条件の表の入力が、aarch64-apple-darwin、x86_64-unknown-linux-gnu、wasm32-wasip1 で期待のとおりになる。
- A2: 既存の試験が通る。

## テスト設計

`tests/adr0160.rs` に、次の試験を置く。

- `adr0160_i1_byte_strings_round_trip`
- `adr0160_i2_slices_reach_emet`
- `adr0160_i2_slices_pass_through_fields_and_type_variables`
- `adr0160_i2_haskell_passes_slices_to_emet`
- `adr0160_i3_whole_values_are_not_copied`

## トレードオフ

| 案 | 利点 | 採らない理由 |
| --- | --- | --- |
| 変換の関数だけで直す（この ADR） | 変更が小さい。Haskell の切り出しの速さが、Emet からも得られる | `toByteString` は、切り出した値で写しを作る |
| mimoid が、引数と結果だけをバイト列に変えて渡す | Emet を変えずに済む | フィールドの中の値と形が違い、Emet は型で見分けられない |
| Emet の `ByteString` にも位置を持たせる | `toByteString` も写さない | 組み込みの演算と C ABI を全て変えることになる |

## 参考文献

- [ADR 0110](0110-haskell-import-bytestring-text-boundary.md)
- [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md)
- [ADR 0151](0151-check-unexported-haskell-constructors.md)
- [ADR 0153](0153-keep-haskell-types-distinct.md)
- [ADR 0159](0159-evaluate-imported-haskell-values-once.md)
- `tett23/mimoid ADR 0198`（提案中）
- `tett23/mimoid ADR 0220`（提案中）
