# ADR 0186: `Rat` 型の底の負の冪を、値の作られ方によらず計算する

Status: accepted-pending

## 文脈

`x :: Rat` のとき、`x ** (-2)` は `1 / x ** 2` になるはずである。
しかし、同じ関数が、渡された値の作られ方によって、値を返したり止まったりする。

emet の数の型は `Nat <: Int <: Rat` と広がる（[ADR 0001](0001-language-core-syntax-and-evaluation.md)）。
評価器は、`Nat` の値を `Rat` の引数に渡しても、値を `Rat` の形に直さない。
そのため、`Rat` 型の変数が、実行時には `Nat` の形の値を持つことがある。

負の冪は、この形の違いで結果が変わる。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) は、`Int` の負の指数を失敗と決めた。
評価器は、底の型でなく値の形を見て、この決まりを当てている。

この ADR は、負の冪を計算するか止めるかを、底の静的な型で決めるようにする。

## 調査した事項

基準は `main` のコミット `bfa49e0` である。
次の二つの関数を、評価器で呼んだ。

```haskell
r :: Rat -> Rat
r x = x ** (0 - 2)

p :: Rat -> Int -> Rat
p x k = x ** k
```

| 式 | 結果 |
| --- | --- |
| `r (2 / 1)` | `1/4` |
| `r 2` | `E02101`: negative exponent for Nat/Int power |
| `p (2 / 1) (0 - 1)` | `1/2` |
| `p 2 (0 - 1)` | `E02101` |
| `case Just 2 of { Just y -> r y; Nothing -> 0 }` | `E02101` |
| `f :: Rat`、`f = 2.0 ** (0 - 2)` | `1/4` |
| `f :: Rat`、`f = 2 ** (0 - 2)` | `E02101` |
| `f :: Int`、`f = 2 ** (3 - 1)` | `4` |

`.gm` の原稿から `Rat` の引数に `2` を渡すと、`r` は `0.25` を返す。
ホストから来た値は、引数の型に合わせて直されるからである。

止める場所は、整数の冪の計算である（[numeric.rs の 263 行め](https://github.com/tett23/emet/blob/bfa49e0f21c6788ad16b9b8d7877b921278bcab7/src/numeric.rs#L257-L265)）。
`NumericValue::checked_pow` が、底の値の形で整数の冪と有理数の冪を選ぶ（[418 行め](https://github.com/tett23/emet/blob/bfa49e0f21c6788ad16b9b8d7877b921278bcab7/src/numeric.rs#L418-L436)）。

冪の式の型は、底と指数の型の広いほうである（[typesys.rs の 12058 行めから](https://github.com/tett23/emet/blob/bfa49e0f21c6788ad16b9b8d7877b921278bcab7/src/typesys.rs#L12056-L12070)）。
`Int` の底と `Int` の指数なら `Int` になる。

演算子の数の型を評価器に伝える仕組みは、固定幅の整数と浮動小数点数のためにすでにある（[eval/integers.rs の `NumberTy`](https://github.com/tett23/emet/blob/bfa49e0f21c6788ad16b9b8d7877b921278bcab7/src/eval/integers.rs#L24-L43)）。
型変数の型も、呼び出しの証拠から求めている。

golem の決まりは、これより広い。
`golem root ADR 0160` は、`.emet` の `**` を原稿の式と同じ規則にすると決めた。
原稿の式の `2 ** -2` は `0.25` で、golem の仕様書は「指数が `Int` なら `Rat`」と書いている（[91 行め](https://github.com/tett23/golem/blob/9563e94729c0d8895a374d3b658ae9cc7af9d80f/docs/golem-emet/specifications.md#L91)）。

## 比べた案

| 案 | `r 2` | `f :: Rat`、`f = 2 ** (0 - 2)` | `f :: Int`、`f = 2 ** (3 - 1)` | 判断 |
| --- | --- | --- | --- | --- |
| 1. 底の静的な型が `Rat` なら有理数で計算する | `1/4` | 止まる | `4` | 採る |
| 2. 指数が `Int` なら、式の型を `Rat` にする（golem の仕様） | `1/4` | `1/4` | 型の誤り | 採らない |
| 3. 式に求められる型が `Rat` なら、底を `Rat` に広げる | `1/4` | `1/4` | `4` | 採らない |
| 4. 変えない | 止まる | 止まる | `4` | 採らない |

案 2 は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と食い違う。
`Int` の指数を持つ整数の冪がすべて `Rat` になり、`Rat` を拒むネイティブと wasm では使えなくなる。

案 3 は、式を束縛に分けると結果が変わる。
`f = 2 ** k` は計算できても、`where { y = 2 ** k }` に移すと `y` は `Int` になり、止まる。

## 実装すること

`**` の底の静的な型が `Rat` のとき、底の値を `Rat` に直してから冪を計算する。
静的な型は、型検査が終わったときの底の式の型とする。
底の型が型変数のときは、固定幅の整数と同じく、呼び出しの証拠から求めた型を使う。

指数が負で底が `0` なら、`Rat` の値の `0` と同じく `E04103` で止める。

底の静的な型が `Nat` か `Int` のときの動きは変えない。
負の指数は `E02101` で止まる。
この診断に、底を `Rat` にする書き方の help を足す。

```text
error[E02101]: negative exponent for Nat/Int power
  = help: write the base as a `Rat`, such as `2.0 ** k`
```

`Rat` を計算しないネイティブと wasm では、今と同じく `Rat` の冪を `E09002` で拒む。
仕様書の演算子の節に、底の型で決まることを書く。

## 実装しないこと

- 整数のリテラルを底にした `2 ** -2` を計算すること。`2.0 ** -2` と書く。
- `**` の式の型の規則を変えること。
- 関数の引数に渡した `Nat` や `Int` の値を、いつも `Rat` の形に直すこと。渡すたびに、値の全体をたどる費用がかかる。
- `Rat` 型の `%` を直すこと。`m :: Rat -> Rat`、`m x = x % 2` は、型検査を通り、`m 3` は `1` を返し、`m (6 / 2)` は `E02101` で止まる。型の誤りにするかを、別に決める必要がある。
- golem の仕様書を直すこと。golem で行う。

## 不変条件

- I1: 底の静的な型が `Rat` の式では、底の値が等しければ、値の形が `Nat`、`Int`、`Rat` のどれでも冪の結果は等しい。
- I2: 底の静的な型が `Rat` で、底が `0` でなければ、`x ** (0 - n)` は `1 / x ** n` に等しい。
- I3: 底の静的な型が `Nat` か `Int` の式の結果と失敗は、変更の前と同じである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `r 2`、`r (2 / 1)`、`r 2.0` | `1/4` | I1, I2 |
| `r (0 - 2)` | `1/4` | I1 |
| `r 1`、`p 2 0`、`p 0 0` | `1` | I1 |
| `p 0 (0 - 1)` | `E04103` | I1 |
| `Just 2` から取り出した値を `r` に渡す | `1/4` | I1 |
| `f :: Int`、`f = 2 ** (0 - 2)` | `E02101` | I3 |
| `f :: Rat`、`f = 2 ** (0 - 2)` | `E02101` と help | I3 |
| `f :: Int`、`f = 2 ** (3 - 1)` | `4` | I3 |

## 受けいれ条件

- A1: 「調査した事項」の表の `r 2`、`p 2 (0 - 1)`、`case` の三つの式が、それぞれ `1/4`、`1/2`、`1/4` を返す。
- A2: [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の、冪を確かめるテストが変更なしで通る。

## テスト設計

- `adr0186_i1_the_form_of_the_base_does_not_matter`: -3 から 3 の底と -3 から 3 の指数を、三つの形で網羅する。
- `adr0186_i2_negative_powers_are_reciprocals`: 分母のある底も加えて確かめる。
- `adr0186_i3_integer_bases_are_unchanged`: 整数の底の結果と診断を、表のとおりに確かめる。
- `adr0186_a1_rat_parameters_take_integers`: 表の三つの式を評価する。

## トレードオフ

`f :: Rat` の本体に `2 ** -2` と書いた人は、まだ止まる。
原稿の式では計算できるので、golem の利用者には二つの場所の違いが残る。
help の文で、直し方を示す。

golem の決定とは、この点で食い違ったままになる。
この ADR を採るなら、golem の側で `root ADR 0160` の `**` の規則を直す必要がある。

## 参考文献

- [golem root ADR 0160](https://github.com/tett23/golem/blob/9563e94729c0d8895a374d3b658ae9cc7af9d80f/docs/adr/0160-emet-function-language-core.md)
