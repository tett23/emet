# ADR 0163: 記号の名前の Haskell のコンストラクタを、Emet で使えないコンストラクタとして扱う

Status: accepted-pending

## 文脈

`tett23/mimoid ADR 0223`（提案中）は、`data T = Int :+ Int` のような、記号の名前のコンストラクタを Haskell で宣言できるようにする。
標準の `Data.List.NonEmpty` の `:|` も、この形である（`tett23/mimoid ADR 0200`、提案中）。
Emet のコンストラクタの名前は大文字で始まるので、Emet では、このコンストラクタを式にもパターンにも書けない。

[ADR 0151](0151-check-unexported-haskell-constructors.md) は、公開したコンストラクタの漏れを、`B _` のように名前で示す。
そのまま実装すると、`NonEmpty` の値を分ける `case` に、`:| _ _` を足せという、書けない直しかたを勧めることになる。

この ADR は、記号の名前のコンストラクタの扱いを決める。

## 調査した事項

Emet の main `89b53e9` を読んだ。

- コンストラクタの宣言は `DataCtor <- Sp Upper CtorBody`、パターンは `PatCon <- Sp Upper …` で、`Upper` は `[A-Z] IdentCont*` である（`grammar/Emet.hpeg:339`、`568`、`852`）。
- 今の mimoid は、記号の名前のコンストラクタの宣言を構文の誤りにする。
  このため、今の Emet がこの型をどう示すかは、動かして確かめられない。

[ADR 0151](0151-check-unexported-haskell-constructors.md) は、存在型のコンストラクタを、公開していないコンストラクタと同じに扱い、名前を示さず `_` を求める。

## 実装すること

名前を Emet の `Upper` の規則で読めないコンストラクタは、[ADR 0151](0151-check-unexported-haskell-constructors.md) の「存在型のコンストラクタ」と同じに扱う。

- Emet の環境に入れない。
- 漏れの一覧に名前を出さない。
  この型は、公開していないコンストラクタがある型と同じく、名前の無い場合を持つ。
- 診断は、[ADR 0151](0151-check-unexported-haskell-constructors.md) の help のとおり、`_` を足すことを勧める。

ほかのコンストラクタの漏れがあれば、先にその名前を示す。
使えるコンストラクタが一つも無い型は、[ADR 0151](0151-check-unexported-haskell-constructors.md) の「コンストラクタを使えない型」に当たる。
`NonEmpty` がこれに当たる。

```text
error[E02103]: non-exhaustive `case` expression: missing pattern `_`
help: Haskell type `hs::Data::List::NonEmpty::NonEmpty` has no constructors that Emet can match; add a `_` branch
```

``data T = Int `C` Int`` のように、大文字の名前を中置で宣言したコンストラクタは、ふつうのコンストラクタである。

この規則は、[ADR 0151](0151-check-unexported-haskell-constructors.md) の実装の前か、同じ変更で入れる。
`docs/specifications.md` の、網羅性の検査の規則にも書く。

## 実装しないこと

- Emet に、記号の名前のコンストラクタを書く構文を足すこと。
- `NonEmpty` を Emet の型に変換する関数を足すこと。
  中身は、`Data.List.NonEmpty` の `head` や `toList` を呼んで取り出せる。
- 記号の名前のコンストラクタを import の一覧に書いたときの、専用の診断。

## 型とデータ構造

変えない。
[ADR 0151](0151-check-unexported-haskell-constructors.md) の `needs_wildcard` を真にする条件に、この場合を加える。

## CLI の呼び出しとヘルプ

変えない。

## 不変条件

- I1: Emet の診断、補完、ホバーは、Emet で書けないコンストラクタの名前を示さない。
- I2: 記号の名前のコンストラクタを持つ型を調べる `case` は、`_` か変数のパターンが無ければ `E02103` になる。
- I3: 記号の名前のコンストラクタの値を、Emet を通して Haskell に戻すと、受け取った値と同じである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `data T = Int :+ Int` の値を `case v of {}` で調べる | `E02103`、漏れは `_`。help は `_` だけを示す | I1, I2 |
| `data T = A Int \| Int :+ Int` で、`A` の枝だけを書く | `E02103`、漏れは `_` | I1, I2 |
| 同じ型を `case v of {}` で調べる | `E02103`、漏れは `A _` | I1 |
| 同じ型で、`A` と `_` の枝を書く | 期待した値。`E07100` は無い | I2 |
| ``data T = Int `C` Int`` で、`C` の枝を書く | 網羅。期待した値 | I2 |
| `:+` で作った値を、別の Haskell の関数に渡す | 期待した値 | I3 |

## 受けいれ条件

- A1: 不変条件の表の全ての入力が、aarch64-apple-darwin のネイティブと wasm32-wasip1 で期待のとおりになる。
  mimoid を、`tett23/mimoid ADR 0223` を含む版に上げる変更で確かめる。
- A2: `tests/adr0151.rs` が通る。

## テスト設計

`tests/adr0163.rs` に次の試験を置く。

- `adr0163_i1_symbolic_constructors_are_not_named`
- `adr0163_i2_symbolic_constructors_need_a_wildcard`
- `adr0163_i3_symbolic_values_pass_through`

mimoid の版を上げる前は、コンストラクタの名前から条件を決める関数だけを、単体の試験で確かめる。

## トレードオフ

名前を示し、「Emet では書けない」と添える案もある。
Haskell の宣言を見に行く手がかりにはなるが、直しかたは `_` を足すことだけなので、名前は要らない。

[ADR 0151](0151-check-unexported-haskell-constructors.md) は採択済みで本文を変えられないので、別の ADR に分ける。

## 参考文献

- [ADR 0151](0151-check-unexported-haskell-constructors.md)
- [ADR 0153](0153-keep-haskell-types-distinct.md)
- `tett23/mimoid ADR 0200`（提案中）
- `tett23/mimoid ADR 0223`（提案中）
