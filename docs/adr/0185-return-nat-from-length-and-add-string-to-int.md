# ADR 0185: `length` の戻り値を `Nat` にし、`String.toInt`、`String.all`、`String.any` を足す

Status: accepted-pending

## 文脈

golem は、組版の関数を Emet で書く。
以前の golem は Haskell で書いた自前の Emet を使い、今は emet を呼ぶ。

この入れ替えで、golem の仕様書にある標準関数の一部が使えなくなった。
`String.toInt`、`String.all`、`String.any` は無く、`List.length` と `String.length` は `Nat` でなく `Int` を返す。
[ADR 0036](0036-golem-stdlib-list-and-string-functions.md) は、golem の `.emet` が使う 11 個の関数を足したが、この五つは範囲に入っていなかった。

golem のメンテナーは、抜けた機能を golem でなく emet に実装すると決めている。
この ADR は、五つの関数の型と動きを決める。

## 調査した事項

基準は `main` のコミット `bfa49e0` である。
今の golem が使う emet も、このコミットである。

### 今の動き

`.gm` から呼んだ関数を golem で組んで確かめた。

| 書いたもの | 結果 |
| --- | --- |
| `String.toInt s` | `E02102`: unbound qualified symbol `String.toInt` |
| `String.all isDigit s`、`String.any isDigit s` | `E02102` |
| `f :: String -> Nat`、`f s = String.length s` | `E02101`: expected `Nat`, found `Int` |
| `f :: String -> Nat`、`f s = List.length [s]` | `E02101`: 同上 |

golem の仕様書は、二つの `length` の戻り値を `Nat` とし、残りの三つも一覧に載せている（[130 行めと 144 行め](https://github.com/tett23/golem/blob/9563e94729c0d8895a374d3b658ae9cc7af9d80f/docs/golem-emet/specifications.md#L130-L157)、156 行め、157 行め）。
`golem root ADR 0160` も、`String.all` と `String.any` を持つと決めている。

`String.toInt` に近い関数として、`Read.readInt` がある（[ADR 0099](0099-where-equation-exhaustiveness-and-read-int.md)）。
`readInt` は前後の空白を除いてから読むので、`String.toNat` とは受けいれる文字列が違う（[Read.emet の 10 行め](https://github.com/tett23/emet/blob/bfa49e0f21c6788ad16b9b8d7877b921278bcab7/stdlib/Read.emet#L10-L11)）。

### `Nat` に変えたときに止まるもの

`length` の二つの関数を、`Int` を返す写しと `Nat` を返す写しに置き換え、型検査の誤りの差を数えた。
置き換えたのは、名前を書いた `List.length` と `String.length` と、`Prelude` の無修飾の `length` である。

| 範囲 | ファイル | 使う箇所 | `Nat` にすると新しく止まるファイル |
| --- | ---: | ---: | ---: |
| golem の `.emet`（関数、拡張、マニュアル、見本） | 19 | 38 | 0 |
| emet の `stdlib`、`tests/fixtures`、`examples`、`fuzz/seeds`、`scripts/bench` と、golem の『Emet の本』の例 | 18 | 29 | 3 |

二行めの 18 個のうち 7 個は、単独では今も別の誤りで止まる。
Rust のテストの中に文字列で書いたプログラムは、`tests/fixtures` に写しのあるものだけを数えた。

止まる 3 個は、どれも `String.length` を関数の値として渡し、別の引数の関数と型を合わせている。
`Profunctor.dimap String.length show inc "ab"` では、型変数が先に `Nat` に決まり、`inc :: Int -> Int` と合わない。

同じ理由で、`List.foldl` の初期値に `length` の結果を置くラムダも止まる。
`List.foldl (\a b -> a + b) (length xs) xs` は、`xs :: List Int` のとき、`Int` を返す `length` なら通り、`Nat` なら `E02101` になった。
引数にそのまま渡す、リストの要素にする、`Just` に包む、`List.map` に渡す使い方は、`Nat` でも通った。

## 比べた案

| 案 | 内容 | 判断 |
| --- | --- | --- |
| 1. 二つの `length` を `Nat` にする | `Nat` は `Int` に広がるので、多くの使い方は変わらない | 採る |
| 2. `Int` のままにし、`Int.toNat :: Int -> Maybe Nat` を足す | 既存のプログラムは一つも止まらない | 採らない |
| 3. golem の仕様を `Int` に直す | emet は変えない | 採らない |

案 2 では、負にならない個数を使うたびに、`Nothing` の場合を書くことになる。
今も golem の `.emet` には、`String.toNat (String.fromInt n)` と文字列を経由して `Nat` に直す箇所がある。

案 3 は、費用が最も小さい。
しかし、個数を `Nat` の引数に渡す関数（`List.at` など）が emet にもあるのに、個数を数える関数の結果を渡せないままになる。

## 実装すること

### `length` の型

次の型にする。値と計算の手間は変えない。

```haskell
List.length   :: List a -> Nat   -- `Prelude` の無修飾の `length` も同じ
String.length :: String -> Nat
```

止まる 3 個の固定データの元のテストは、`Int` の写しを通すように直す。

### 足す関数

`std::String` に、三つの関数を足す。

```haskell
String.toInt :: String -> Maybe Int
String.all   :: (Char -> <|e> Bool) -> String -> <|e> Bool
String.any   :: (Char -> <|e> Bool) -> String -> <|e> Bool
```

- `toInt` は、文字列の全体が、一つ以上の ASCII の数字か、その前に `-` を一つ置いたものなら `Just` を返す。ほかは `Nothing` を返す。空白を除かず、`+` を受けない。
- 数字の部分の規則は `String.toNat` と同じである。先頭の `0` を許し、`-0` は `0` になる。
- `all` と `any` は、左の字から順に関数を当て、結果が決まれば残りの字に当てない。空の文字列では、`all` は `True`、`any` は `False` を返す。

三つとも、[ADR 0157](0157-run-standard-functions-on-every-backend.md) に従い、評価器、mSSA VM、ネイティブ、wasm で動かす。
仕様書の標準ライブラリの節を同じ変更で直す。

## 実装しないこと

- `Vec`、`Text`、`Bytes`、`ByteString`、`NonEmpty`、`Sequence` の `length` を `Nat` にすること。golem の仕様に無く、使われていない。
- `List.take` と `String.take` の引数を `Int` から `Nat` に狭めること。負の数を渡す既存のプログラムが止まる。
- `Int` を `Nat` に直す関数を足すこと。
- `Read.readInt` の動きを変えること。

## 不変条件

- I1: `xs` の `List.length` と `s` の `String.length` は `Nat` の値で、変更の前の `Int` の値と等しい。
- I2: `String.toNat s` が `Just n` なら、`String.toInt s` は `Just n` で、`String.toInt ("-" ++ s)` は `Just (0 - n)` である。
- I3: `String.toNat` が `Nothing` を返す `t` について、`-` で始まらない `t` と、`"-" ++ t` の `String.toInt` は `Nothing` である。
- I4: `String.all f s` は `List.all f (String.chars s)` と、`String.any f s` は `List.any f (String.chars s)` と、値もエフェクトの起きる順と回数も同じである。
- I5: I1 から I4 は、評価器、mSSA VM、ネイティブ、wasm で成り立つ。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `List.length []`、`String.length ""` | `0` | I1 |
| `f :: String -> Nat`、`f s = String.length s` に `"漢字"` | `2` | I1 |
| `List.length [1] - 5` | `Int` の `-4` | I1 |
| `String.toInt` に `"12"`、`"-12"`、`"007"`、`"-0"` | `Just 12`、`Just (-12)`、`Just 7`、`Just 0` | I2 |
| `String.toInt` に `""`、`"-"`、`"--1"`、`"+1"`、`" 1"`、`"1.5"`、`"１"` | `Nothing` | I3 |
| `String.all p ""`、`String.any p ""` | `True`、`False` | I4 |
| エフェクトを起こす `p` で、2 字めで結果が決まる 3 字の文字列 | エフェクトは 2 回 | I4 |

## 受けいれ条件

- A1: 上の「今の動き」の表の四つのプログラムが、型検査を通って値を返す。
- A2: `stdlib` のすべてのファイルと、既存のテストが通る。直すのは、`length` の型の変更で止まるテストだけである。

## テスト設計

- `adr0185_i1_length_is_a_nat_with_the_same_value`: 0、1、1000 要素のリストと文字列で確かめる。
- `adr0185_i2_i3_to_int_follows_to_nat`: 数字と `-` と空白からなる短い文字列を網羅し、`String.toNat` の結果と比べる。
- `adr0185_i4_all_and_any_follow_the_list_functions`: 当てた字を記録するエフェクトで、順と回数を比べる。
- `adr0185_i5_every_backend_returns_the_same_values`: 境界の表を四つの経路で動かす。
- `adr0185_a1_golem_functions_type_check`: 四つのプログラムを検査し、評価する。

## トレードオフ

`length` の結果から型変数が決まるプログラムは、`Nat` に決まって止まることがある。
emet と golem の中では 3 個だったが、外のプログラムは数えていない。
直すには、`Int` を返す関数で包むか、足し合わせる関数にシグネチャを書く。

モジュールによって `length` の型が分かれる。
`List` と `String` は `Nat`、ほかは `Int` になる。

## 参考文献

- [golem の Emet の仕様書](https://github.com/tett23/golem/blob/9563e94729c0d8895a374d3b658ae9cc7af9d80f/docs/golem-emet/specifications.md)
- [golem root ADR 0160](https://github.com/tett23/golem/blob/9563e94729c0d8895a374d3b658ae9cc7af9d80f/docs/adr/0160-emet-function-language-core.md)
