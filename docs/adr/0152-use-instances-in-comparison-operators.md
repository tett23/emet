# ADR 0152: 比較の演算子と標準ライブラリの比較に、`Eq` と `Ord` のインスタンスを使う

Status: superseded-pending {"changes":[{"part":"実行、不変条件の表","by":["docs/adr/0154-pass-dictionaries-for-growing-types.md"],"kind":"replace","note":"256 種類を超える型と、複製が終わらない比較を、E09008 にせずに動かす"},{"part":"実装しないこと","by":["docs/adr/0156-use-standard-class-instances-everywhere.md"],"kind":"replace","note":"`show` など、ほかのクラスのメソッドも、中の要素のインスタンスを使う"},{"part":"実装しないこと、不変条件の表","by":["docs/adr/0157-run-standard-functions-on-every-backend.md"],"kind":"replace","note":"`List.sort`、`Map`、`Set` を、mSSA VM、ネイティブ、wasm でも拒まず、評価器と同じ結果にする"},{"part":"受けいれ条件の A6、テスト設計","by":["docs/adr/0177-judge-comparison-cost-by-instructions.md"],"kind":"replace"}],"depends":["docs/adr/0144-lower-int-and-nat-to-exact-integers.md","docs/adr/0147-compare-structured-values-natively.md"]}

## 文脈

Emet の利用者は、型の等しさと順序を、`Eq` と `Ord` のインスタンスで決められる。
しかし、演算子 `==` や `<` は、このインスタンスを使わず、値の構造で比べる。
そのため、同じ二つの値で、`eq x y` が真、`x == y` が偽になる。
`List.sort` や `Map` のキーも、`Ord` の制約を持つのに、利用者のインスタンスを使わない。

[ADR 0147](0147-compare-structured-values-natively.md) は、ネイティブと wasm の比較を、今の評価器の比較に合わせる。
演算子が利用者のインスタンスを使うようにすることは、評価器の意味を変えるので、別の ADR に残した。

この ADR は、その残りを決める。
演算子、`Eq` と `Ord` のメソッド、標準ライブラリの比較を、同じインスタンスに従わせる。

次の語を、この ADR で使う。

- **手書きのインスタンス**: `instance` の宣言で書いた `Eq` か `Ord` のインスタンス。ただし、標準ライブラリの `Down` の `Ord` は含めない。
- **導いたインスタンス**: `deriving (Eq, Ord)` で作ったインスタンス。
- **組み込みのインスタンス**: 型検査器が、`Int` やリストなどの型に登録するインスタンスと、`Down` のインスタンス。
- **構造の比較**: [ADR 0147](0147-compare-structured-values-natively.md) の「比較の意味」の表の比較。

## 調査した事項

調査は 2026-12-22 に、emet の main（`89b53e9`）で行った。
行番号は、この版のものである。
評価器と mSSA VM は、`compile_and_eval` と `compile_and_run_compiled` で動かした。
ネイティブは aarch64-apple-darwin、wasm は wasm32-wasip1 と wasmtime 50.0.1 で動かした。

### 今の比較が使うもの

次の型で、式の結果を調べた。
`K` の `Eq` は二つめのフィールドを見ず、`Ord` は一つめのフィールドの逆の順である。

```haskell
data K = K Int Int

instance Eq K where {
  eq (K a _) (K b _) = a == b
}

instance Ord K where {
  compare (K a _) (K b _) = compare b a
}

data D = D K deriving (Eq, Ord)

same :: a -> a -> Bool
same x y = x == y

viaEq :: Eq a => a -> a -> Bool
viaEq x y = eq x y
```

「インスタンスの値」は、手書きのインスタンスに従うときの値である。
`E02102` は、mSSA VM が `undefined function` で止まったことを示す。
`-` は動かしていない。

| 式 | インスタンスの値 | 評価器 | mSSA VM | ネイティブと wasm |
| --- | --- | --- | --- | --- |
| `K 1 2 == K 1 3` | 真 | 偽 | 偽 | 偽 |
| `eq (K 1 2) (K 1 3)` | 真 | 真 | `E02102` | 偽 |
| `K 1 0 < K 2 0` | 偽 | 真 | 真 | 真 |
| `compare (K 1 0) (K 2 0)` | `1` | `1` | `E02102` | `0` |
| `max (K 1 0) (K 2 0)` の一つめのフィールド | `1` | `2` | `E02102` | ネイティブは出力なし、wasm は `0` |
| `[K 1 2] == [K 1 3]` | 真 | 偽 | 偽 | - |
| `eq [K 1 2] [K 1 3]` | 真 | 偽 | `E02102` | - |
| `(K 1 2, 0) == (K 1 3, 0)` | 真 | 偽 | 偽 | - |
| `D (K 1 2) == D (K 1 3)` | 真 | 偽 | 偽 | - |
| `same (K 1 2) (K 1 3)` | 真 | 偽 | 偽 | 偽 |
| `viaEq (K 1 2) (K 1 3)` | 真 | 真 | `E02102` | 偽 |
| `List.elem (K 1 2) [K 1 3]` | 真 | 偽 | `E04105` | - |
| `List.length (List.nub [K 1 2, K 1 3])` | `1` | `2` | `E04105` | - |
| `List.sort [K 1 0, K 2 0]` の先頭の一つめのフィールド | `2` | `1` | `E02102` | - |
| `Map.size (Map.fromList [(K 1 2, 0), (K 1 3, 0)])` | `1` | `2` | `E02102` | - |
| `Set.size (Set.fromList [K 1 2, K 1 3])` | `1` | `2` | `E02102` | - |

`Map` と `Set` の `append` と、`Map` の `mconcat` も、評価器では構造で比べた。
`K 1 2` と `K 1 3` をそれぞれのキーに持つ二つを合わせると、大きさは `1` でなく `2` になった。
この二つは、`src/eval.rs:17064-17081` で `compare_vals` を呼ぶ。

ネイティブでは、要素が `Int` でも、標準ライブラリの比較が動かない。
`List.elem 2 [1, 2] ? 1 : 0` の実行形式は何も出さず、wasm は不正なモジュールになった。
[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の実装のブランチ（`a521265`）では、同じ式は `unknown builtin 'eq'`、`List.sort` は `unknown builtin 'List.sort'` の `E09008` でビルドが止まった。

`emet test` の `shouldBe (K 1 2) (K 1 3)` も失敗した。
`shouldBe` は `Eq a =>` の制約を持つが、構造で比べる。

評価器がインスタンスを使うのは、`eq` や `compare` を、比べる型そのものに使ったときだけである。
比較は、値の形だけを見る `compare_vals`（`src/eval.rs:18689`）が行う。
演算子（同 18656 行）、`List.elem`（同 13530 行）、`List.sort`（同 13690 行）、`Map.insert`（同 14213 行）も、この関数を呼ぶ。

### 型検査

型検査器は、比べる型が `Con` か `App` のときだけ、`Eq` か `Ord` の制約を作る（`src/typesys.rs:10909`）。
そのため、インスタンスの無い型の扱いは、書く場所で変わる。
`N` は、インスタンスの無い `data N = N Int` である。

| 式 | 検査 | 評価器の値 |
| --- | --- | --- |
| `N 1 == N 1`、`eq (N 1) (N 1)`、`eq [N 1] [N 1]` | `E02114` | |
| `[N 1] == [N 1]`、`(N 1, 0) == (N 1, 0)`、`Just (N 1) == Just (N 1)` | 通る | 真 |
| `same (N 1) (N 1)`（`same` は制約を持たない） | 通る | 真 |
| `inc == inc`、`[inc] == [inc]`（`inc` は関数） | 通る | 実行時の `E02101`。mSSA VM は真 |
| `F inc == F inc`（`data F = F (Int -> Int) deriving (Eq)`） | 通る | 同上 |
| `{a = 1} == {a = 1}`（名前の無いレコード） | `E02114` | |

組み込みのインスタンスにも、足りないものがある。
タプルのインスタンスは要素が 4 個までで、8 個の組の `eq` は `E02114` になった。
7 個の組の `==` は、制約が作られないので、通って真になった。
`Fin`、`Vec`、`Proxy`、`Graph` には、`Eq` のインスタンスが無い。

### インスタンスの選び方

評価器は、インスタンスを、実行時の値の型の名前だけで選ぶ（`src/eval.rs:8255`）。
次の二つでは、この選び方が誤った結果になった。

- `Eq (Box Int)` をいつも真、`Eq (Box Bool)` をいつも偽と書いた。検査は通ったが、`Box Int` の値の `eq` も偽になった。
- `newtype Age = Age Int deriving (Eq) deriving (Ord) via (Down Int)` の `Age 1 < Age 2` が真、`compare (Age 1) (Age 2)` が `-1` になった。`Down` に従えば、偽と `1` である。

ほかに、次のことを確かめた。

- 型引数だけが決まらない比較は、今も `E02114` になる。`data Box a = Box Int` に `Eq (Box Int)` と `Eq (Box Bool)` を書くと、`Box 1 == Box 2` は ``no instance for `Eq (Box ?t1)` `` で拒まれた。
- `compare` だけを書いた `Ord` のインスタンスでは、`ordering` が構造で比べた。`compare A B` が `1` の型で、`ordering A B` が `LT` になった。
- モジュールが自分の `class Eq` を宣言し、`T` のインスタンスを書くと、`T 1 == T 1` は検査を通り、真になった。型検査器は、演算子の制約を、その場所で `Eq` という名前のクラスで解く。

### 型変数と `forall`

`forall` の型の引数に、型変数を比べる関数を渡す形を調べた。
`use :: (forall a. a -> a -> Bool) -> Int` に渡す。

| 渡すもの | 結果 |
| --- | --- |
| `\x y -> x == y` | 評価器と mSSA VM で動いた |
| `Eq a =>` の付いた関数 | `E02114` |
| 引数の型を `forall a. Eq a => a -> a -> Bool` にする | `E02119` |

[ADR 0076](0076-add-rank-n-types-and-type-operators.md) は、`forall` の中の制約を拒む。

型引数を大きくしながら自分を呼ぶ関数も調べた。
`f :: Eq a => Int -> a -> Bool`、`f n x = n <= 0 ? x == x : f (n - 1) [x]` の `f 300 1` は、評価器で真になった。
`f 1 1` でも、mSSA VM の経路と、ネイティブと wasm の `emet build` は、スタックを使い切って異常終了した。
呼び出しの型ごとの複製が終わらないためだと推測する。

### 篩型の仮定

型検査器は、比較の式を、整数の等式や不等式の仮定に変える（`src/typesys.rs:5095-5109`）。
比べる型は見ない。

`needs :: (x :: K) -> (y :: {k :: K | k == x}) -> Int` を、`x == y ? needs x y : 0` の形で呼ぶと、検査を通った。
条件の無い `needs x y` は `E02111` になった。
つまり、検査は、`x == y` から `y == x` を導いている。
手書きの `eq` は、対称とは限らないので、演算子がインスタンスを使うと、この推論は正しくなくなる。

### 今のコードへの影響

演算子の比較を型ごとに数え、結果が変わる箇所を調べた。

数え方は次のとおりである。

1. `git ls-files` の `*.emet`、Rust のファイルの文字列のうち定義の形の行を持つもの、文書の ```` ```emet ```` の例を集め、中身の同じものを一つにした。
2. 型検査器の写しに記録を足し、`check_module` で一つずつ検査した。演算子の位置ごとに、解決した型と、インスタンスが導けるかを記録した。
3. 手書きのインスタンスは、`instance` で始まり、`Eq` か `Ord` を含む行を探して数えた。

対象は 2482 個で、1910 個を解析し、検査にかけた。
このうち 635 個は、誤りか警告の診断が出た。
診断の出たファイルでは、数え落とした比較がありうる。
版は、emet `89b53e9`、golem `d28157602`、mimoid `469abcf`、prose `5b85343`、resume `3282b08`、scripts `d8c2ba5` である。
mimoid の `languages/emet` には、git が追う `*.emet` は無い。
git が追わない `lib/stdlib` には、emet の標準ライブラリと同じ名前のファイルがある。

| 出どころ | 検査にかけた数 | 演算子の比較 | 数、文字、文字列など | ほかの型で、インスタンスあり | ほかの型で、インスタンスなし |
| --- | --- | --- | --- | --- | --- |
| emet の `stdlib` | 86 | 8 | 8 | 0 | 0 |
| emet の `tests/fixtures` | 1143 | 95 | 92 | 3 | 0 |
| emet の Rust の文字列 | 496 | 278 | 164 | 107 | 7 |
| emet の `examples`、`fuzz` | 5 | 0 | 0 | 0 | 0 |
| emet の文書の例 | 4 | 0 | 0 | 0 | 0 |
| golem | 172 | 288 | 285 | 2 | 1 |
| mimoid | 3 | 14 | 14 | 0 | 0 |
| scripts | 1 | 0 | 0 | 0 | 0 |
| 合計 | 1910 | 683 | 563 | 112 | 8 |

インスタンスの無い 8 箇所は、次のとおりである。

| 箇所 | 型 | 今 | この ADR の後 |
| --- | --- | --- | --- |
| golem の `noderiving.emet` | `Coin` | `E02114` | 同じ。誤りを見せるための例である |
| `tests/adr0091.rs` の 3 箇所 | `Maybe (Fin n)` | 通る | 通る。`Fin` にインスタンスを足す |
| `tests/adr0091.rs` の 1 箇所 | 7 個の組を含む組 | 通る | 通る。タプルのインスタンスを足す |
| `tests/adr0091.rs` の 3 箇所 | `Maybe ?a`、`Either String ?a` を含む型（`?a` は決まらない型） | 通る | 通る。「決まらない型」の決まりによる |

型変数を比べる箇所は 2 つで、どちらも golem の例の、`Eq a =>` の付いた関数だった。
制約の無い型変数の比較と、関数の値の比較は、一つも無かった。
`(forall` を含むソースは 30 個あり、`forall` の型の引数に渡す関数の中で型変数を比べるものも無かった。

手書きのインスタンスは、次のものだけだった。

- emet の試験の、`Color` の `Eq` が 1 個。構造の比較と同じ結果になる定義である。
- 誤りか整形を確かめる emet の試験の、`Eq Int`、`Eq (Box Int)`、`Ord Tag`。
- mimoid の `examples/showcase.emet` の `Eq Int`。このファイルは、自分の `class Eq` を宣言する。

これらのファイルで演算子が比べる値は、`Int` と `Nat` だけだった。
`std::Eq` に手書きのインスタンスを持つ型は、演算子で比べられていない。
`Eq Int` を書いたファイルは、どれも自分の `class Eq` を宣言するので、`Int` の `==` は、この ADR の後も組み込みの比較である。
golem の 195 個の `*.emet` は、origin/main の版と同じである。

つまり、数えた 683 箇所に、値が変わるものは無い。

`deriving` で `Eq` か `Ord` を導く宣言は 20 個あった。
フィールドの型は、どれもインスタンスを持つ。

残りの 572 個は、今の構文で解析できないので、字句だけを調べた。
多くは、誤りの試験、Haskell と C のソース、golem の古い構文のファイルである。
このうち 59 個に、比較の演算子に見える字句が 904 個あった。
prose の 26 個が、そのうちの 718 個を持つ。
prose の型は確かめていない。
右辺は、数、空の文字列、変数、`List.length` などの式で、構築子は無かった。

### Haskell の型

Haskell の `data Color = Red | Green deriving (Eq, Show)` を取り込み、`next Red == Green` と書くと、`E02114` になった。
Emet の側に `instance Eq Color` を書くと、`E02113`（孤児のインスタンス）になった。
[ADR 0153](0153-keep-haskell-types-distinct.md)（提案中）は、Haskell の型を Emet の型と別の型とし、暗黙の変換をやめる。
Haskell の型には、Emet の型クラスのインスタンスを用意しない。

## 実装すること

### 演算子の意味

演算子は、`std::Eq` と `std::Ord` のメソッドで決める。

| 演算子 | 制約 | 意味 |
| --- | --- | --- |
| `x == y` | `Eq a` | `eq x y` |
| `x /= y` | `Eq a` | `neq x y` |
| `x < y` | `Ord a` | `compare x y < 0` |
| `x <= y` | `Ord a` | `compare x y <= 0` |
| `x > y` | `Ord a` | `compare x y > 0` |
| `x >= y` | `Ord a` | `compare x y >= 0` |

右辺の `0` との比較は、`Int` の組み込みの比較である。
`Float` と `Double` そのものを比べる演算子だけは、この表でなく、[ADR 0146](0146-add-float-and-double-types.md) の IEEE 754 の比較とする。
NaN では、`compare` から導いた値と、IEEE 754 の値が違うためである。

演算子のクラスは、いつも `std::Eq` と `std::Ord` である。
モジュールがこの二つを取り込んでいなくても、同じ名前のクラスを宣言していても、変わらない。
自分で宣言した `class Eq` のインスタンスしか無い型の `==` は、`E02114` になる。

両辺は、メソッドを呼ぶ前に、最も外側まで評価する。
これは、今の演算子と同じである。

### 型検査

比べる型の制約は、型の形によらず、いつも作る。
制約を満たすインスタンスが無ければ、`E02114` で拒む。

- **具体的な型**: `[N 1] == [N 1]` や `(N 1, 0) == (N 1, 0)` も、`N 1 == N 1` と同じく拒む。
- **関数**: 関数の型はインスタンスを持たない。関数と、関数を含むリストやタプルの比較は拒む。
- **型変数**: 署名のある関数は、`Eq a` か `Ord a` を署名に書く。`Ord a` があれば、`==` も使える。制約の無い `same x y = x == y` は拒む。
- **署名の無い局所の関数**: 比べる型変数の制約を、その局所の関数の型に加える。使う位置ごとに、入る型のインスタンスを確かめる。制約を持つので、`forall` の型の引数には渡せない。
- **決まらない型**: `[] == []` の要素のように、検査の終わりまで決まらない型変数 `?a` は、`Eq ?a` と `Ord ?a` を満たすとみなす。ただし、`?a` を決めないとインスタンスを選べないときは拒む。`Eq (Box Int)` と `Eq (Box Bool)` を持つ型の `Box ?a` がこれに当たる。候補が `Eq (Box Int)` の一つだけでも、`?a` を `Int` とは決めずに拒む。
- **名前の無いレコード**: 今と同じく拒む。

`deriving (Eq)` と `deriving (Ord)` は、全てのフィールドの型にインスタンスがあることを、宣言の位置で確かめる。
型の引数には、`Eq a` などの制約があるとみなす。
自分を含むフィールドは、宣言しているインスタンスで満たす。

次の組み込みのインスタンスを足す。

- 5 個以上の要素を持つタプルの `Eq` と `Ord`。
- `Fin n` の `Eq` と `Ord`。順序は、`FZ` が最も小さい。

### 中の要素とフィールド

リストやデータ型の中の値も、その値の型のインスタンスで比べる。
構造の比較に戻るのは、中の型にも手書きのインスタンスが無いときだけである。

| 型 | `eq` | `compare` |
| --- | --- | --- |
| 手書きのインスタンスを持つ型 | 書かれた `eq` | 書かれた `compare` |
| `deriving ... via T` の型 | `T` に写した値の `eq` | `T` に写した値の `compare` |
| リスト、タプル、`Maybe` などの組み込みの型と、導いたインスタンスを持つ型 | [ADR 0147](0147-compare-structured-values-natively.md) の順で、要素とフィールドの `eq` が全て真 | 同じ順で、要素とフィールドの `compare` が初めて `0` でない結果の符号 |
| `Down a` | 中の値の `eq` | 引数を入れ替えた、中の値の `compare` |
| `Map k v`、`Set a` など | 昇順の一覧の `eq` | 昇順の一覧の `compare` |
| 数、`Char`、`String` など | [ADR 0147](0147-compare-structured-values-natively.md) の比較 | 同じ |

構築子の違いは、今と同じく、宣言の順で決める。
違いが決まれば、残りの要素を比べない。

`compare` の結果は、組み込みの型と導いたインスタンスでは `-1`、`0`、`1` に揃える。
手書きの `compare` を直接呼んだときは、書かれた値をそのまま返す。

### 書いていないメソッド

手書きのインスタンスに無いメソッドは、クラスの既定の定義で補う。

- `neq x y` は `not (eq x y)` とする。
- `ordering`、`min`、`max` は、`compare` から決める。`min x y` は `compare x y <= 0 ? x : y`、`max x y` は `compare x y >= 0 ? x : y` とする。等しいときは、一つめの引数を返す。

この既定の定義は、手書きのインスタンスを持つ型そのものに使う。
組み込みのインスタンスと導いたインスタンスの `min` と `max` は、[ADR 0147](0147-compare-structured-values-natively.md) の「演算子とメソッド」に従う。
浮動小数点数を含む型では、[ADR 0146](0146-add-float-and-double-types.md) の式とする。
`max x y` は、`compare x y <= 0` なら `y`、ほかは `x` である。
`min x y` は、`compare x y <= 0` なら `x`、ほかは `y` である。
要素に手書きのインスタンスがあっても、式は変わらず、`compare` だけがそのインスタンスに従う。
`Down` の `min` と `max` は、[ADR 0146](0146-add-float-and-double-types.md) の定義とする。

今の評価器は、書いていないメソッドを構造で比べる。
`<` が書かれた `compare` に従い、`max` が従わないと、同じ型に二つの順序ができる。
そのため、この二つを同時に変える。

### 標準ライブラリの比較

`Eq a =>` か `Ord a =>` の制約を持つ標準ライブラリの関数は、その制約のインスタンスで比べる。

- `List.elem`、`List.nub`、`List.group`、`List.lookup` など、`Eq` の関数は `eq` を使う。
- `List.sort`、`List.minimum`、`List.insert` など、`Ord` の関数は `compare` を使う。
- `Map` と `Set` のキーの順序と一致は、`compare` だけで決める。結果が `0` なら同じキーである。`eq` は使わない。
- `Map` と `Set` の `append` と `mconcat` も、キーを `compare` で比べる。`Semigroup` と `Monoid` の組み込みのインスタンスは、`Map k v` では `Ord k`、`Set a` では `Ord a` を求める。
- `shouldBe`、`assertEqual` などの表明は、`eq` を使う。

`Map.insert` と `Map.lookup` が違うインスタンスを使うことは無い。
型のインスタンスは、孤児と重なりの検査により、プログラムの中で一つだからである。

手書きの `compare` は、全順序とは限らない。
整列は、[ADR 0146](0146-add-float-and-double-types.md) の「比較と等しさ」の併合の手順で行う。
Rust の `sort_by` は、比較が全順序でないと panic することがあるためである。
この手順は、二つの ADR のうち、先に実装するほうが入れる。

インスタンスが法則を満たすかは、検査しない。
法則を満たさない型でも、整列は終わり、`Map` の操作は異常終了しない。
どのキーが残るかは保証しない。

### インスタンスの選択

インスタンスは、検査で決まった型から選ぶ。
実行時の値の形からは選ばない。
`Box Int` と `Box Bool` のように、構築子が同じで、インスタンスの違う型があるためである。

選ぶ処理は一つにし、評価器、mSSA VM、ネイティブ、wasm が、その結果を使う。
演算子の型は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の `operands` から得る。
標準ライブラリの関数の型は、[ADR 0054](0054-pass-standard-class-evidence.md) の、制約に入る型の記録から得る。
関数の中の型変数は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の仕組みで、呼び出しの型に置き換える。
この型の記録は、制約を加えた局所の関数の呼び出しにも作る。

ドキュメントテストの式だけは、値の型の名前で選ぶ。
[ADR 0145](0145-resolve-project-modules-in-emet-test.md) のとおり、この式の型は検査しないので、型の記録が無いためである。
名前に当てはまるインスタンスが二つ以上あれば、選ばずに、実行時の `E02114` で止める。
これは、型で選ぶ決まり（I7）の、ただ一つの例外である。
式が呼ぶ関数の中は検査するので、例外に当たらない。

### 構造の比較を使い続ける条件

比べる型が、手書きのインスタンスか `deriving ... via` に達しなければ、[ADR 0147](0147-compare-structured-values-natively.md) の比較をそのまま使う。
この場合、インスタンスで比べた結果と、構造で比べた結果は同じである。
結果が変わらないので、速さと生成するコードも変えない。

達するかは、型構築子（`List`、`Box` など）の名前で決める。
比べる型に現れる型構築子から始め、その定義のフィールドに現れる型構築子を加えることを、増えなくなるまで繰り返す。
集めた型構築子のどれかが、手書きのインスタンスか `deriving ... via` を持てば、達するとみなす。
型構築子の数は有限なので、型引数を大きくしながら自分を含む型でも、この手順は終わる。
`Eq (Box Int)` だけを手書きした `Box` は、どの型引数でも達するとみなす。
達するとみなしすぎても、遅くなるだけで、結果は変わらない。

`Eq` と `Ord` は別々に調べる。
`Ord` だけを手書きした型の `==` は、構造の比較を使い続ける。

### 実行

手書きのインスタンスに達する型の比較は、次のように実行する。

- **評価器**: [ADR 0147](0147-compare-structured-values-natively.md) の `Frame::Compare` が、手書きのインスタンスを持つ値に達したら、比較を中断してメソッドを呼び、結果を使って続ける。`Map` や整列のような組み込みの中では、今ある `eval_pure_subcall` でメソッドを呼ぶ。
- **mSSA VM、ネイティブ、wasm**: 比べる型ごとの関数を mCore で作る。mSSA VM も、この関数を使う。関数は、手書きのインスタンスを持つ要素では、そのメソッドを呼ぶ。ほかの要素では、構造の比較か、その型の関数を使う。演算子は、`Prim` の代わりに、この関数かメソッドの呼び出しになる。

比べる型そのものに手書きのインスタンスがあれば、演算子はメソッドを直接呼ぶ。
新しい `mcore-ir` のタグは加えない。

型は、実行の途中で増えることがある。
型引数を大きくしながら自分を呼ぶ関数と、`data Nest a = Nil | Cons a (Nest (a, a))` のような型が、これに当たる。

- **評価器**: 型ごとの比較の手順は、その型の値を初めて比べるときに作り、表に足す。要素の型の手順は、要素を比べるときまで作らない。値は有限なので、有限の値の比較では、作る手順の数も有限である。
- **mSSA VM、ネイティブ、wasm**: 関数は、ビルドのときに全て作る。一つの比較から 256 種類を超える型の関数が要るときと、呼び出しの型ごとの複製が終わらないときは、`E09008` で拒む。複製の打ち切りは、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の決まりに従い、mSSA VM にも当てはめる。

### パターン照合とリテラル

パターン照合は、インスタンスを使わない。
構築子のパターンは、構築子の一致だけを見る。
リテラルのパターンを使えるのは、数、`Char`、`String` などの組み込みの型だけで、組み込みの比較で照合する。
`Float` と `Double` のリテラルも、[ADR 0146](0146-add-float-and-double-types.md) の比較である。

網羅性の検査が、利用者の `eq` に左右されないようにするためである。

### 篩型の仮定

手書きのインスタンスか `deriving ... via` に達する型の比較を、等式や不等式の仮定に変えない。
この比較は、中を見ない命題として扱う。
同じ式の命題は、同じものとみなす。
`x == y` から `y == x` は導かない。
型変数の比較も、どのインスタンスが入るか分からないので、同じ扱いにする。

ほかの型の扱いは、今と同じにする。
[ADR 0146](0146-add-float-and-double-types.md) が `Float` と `Double` に決めた扱いも、変えない。

### Haskell から取り込んだ型

Haskell の型の値は、演算子で比べられない。
[ADR 0153](0153-keep-haskell-types-distinct.md) のとおり、Haskell の型は Emet のインスタンスを持たないので、`E02114` になる。
`hs::Prelude::Int` どうしの比較も、`List hs::Prelude::Int` のように、Emet の型の中に Haskell の型があるときも同じである。
Haskell の型のフィールドを持つ型に `deriving (Eq)` を書くと、宣言の位置で `E02114` になる。

利用者は、次のどちらかで比べる。

- `std::Haskell` の変換の関数で、Emet の型にしてから比べる。`Haskell.toInt a == Haskell.toInt b` のように書く。
- Emet の `newtype` で包み、その型のインスタンスを書く。`eq` の中で Haskell の関数を呼び、結果を `Haskell.toBool` で `Bool` にする。

二つめの例は、次のとおりである。
`sameColor :: Color -> Color -> Bool` は、Haskell の側に書いた、制約の無い関数である。

```emet
import std::Haskell
import h::{Color, sameColor}

newtype EmetColor = EmetColor Color

instance Eq EmetColor where {
  eq (EmetColor a) (EmetColor b) = Haskell.toBool (sameColor a b)
}
```

### 診断

新しいコードは加えず、`E02114` を使う。
比べる型そのものにインスタンスが無いときの文面は、今と同じにする。
golem の例の出力が、この文面を含むためである。

```text
error[E02114]: no instance for `Eq N`
error[E02114]: no instance for `Eq (Int -> Int)`: functions cannot be compared
error[E02114]: no instance for `Eq (List N)`: `N` has no `Eq` instance
error[E02114]: no instance for `Eq a`: add `Eq a =>` to the signature of `same`
error[E02114]: cannot derive `Eq` for `F`: a field of `F` has type `Int -> Int`, which has no `Eq` instance
error[E02114]: ambiguous `Eq` instance for `Box ?a`: add a type annotation
```

被演算子が Haskell の型のときの help は、[ADR 0153](0153-keep-haskell-types-distinct.md) に従う。

`E02114` の `emet explain` に、`deriving` を足す例と、署名に制約を足す例を加える。

### 移行

警告の期間を置かず、一度に変える。
数えた範囲では、値が変わる比較と、新しく拒まれる比較は、どちらも 0 箇所だからである。
この範囲は、検査にかけた 1910 個の中の 683 箇所である。
1910 個のうち 635 個には診断が出ており、残りの 572 個は字句だけを調べたので、これらに影響が無いとは言い切れない。
手書きのインスタンスを持つ型は、数えた範囲では、emet の試験と mimoid の例にしか無い。

リリースノートに、次のことを書く。

- 手書きのインスタンスを持つ型では、演算子、`max`、`List.sort`、`Map` などの結果が変わる。
- インスタンスの無い型を含むリストやタプルの比較は、`E02114` になる。
- 制約の無い型変数の比較は、`E02114` になる。署名に `Eq a =>` か `Ord a =>` を足す。
- `forall` の型の引数に、`\x y -> x == y` のような、型変数を比べる関数を渡せなくなる。`forall` の中の制約は `E02119` なので、制約を足す直し方は無い。比べる型ごとの関数を渡す形に書き換える。
- `instance Eq T` の中に `eq x y = x == y` と書くと、自分を呼び続ける。構造で比べたいときは、`deriving (Eq)` を使う。

### 実装の順

[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と [ADR 0147](0147-compare-structured-values-natively.md) の後に実装する。
演算子の型の記録と、型ごとの比較関数を使うためである。
型検査、評価器、mSSA VM、ネイティブ、wasm の変更は、同じリリースに入れる。

次の決定と試験の行を、この ADR の決定で置き換える。

| ADR | 場所 | 今 | この ADR の後 |
| --- | --- | --- | --- |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 「数の演算に型を付ける」の、制約の無い多相関数を複製する決まりのうち、比較の部分と、`same x y = x == y` を拒まない理由 | 受けいれて複製する | `E02114` で拒む。算術の部分は変えない |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 同じ節の、複製しても型が決まらない比較のうち、`forall` の型の引数として受け取った関数の中の比較 | `E09008` | 検査の `E02114` |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 不変条件の表の、制約の無い `same x y = x == y` の行 | `True`、`True`、`False` | `E02114`。`Eq a =>` を足した同じ関数で、今の期待の値を確かめる |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 不変条件の表の、`forall` の型の引数として受け取った関数の中の比較の行 | `E09008` | `E02114` |
| [ADR 0147](0147-compare-structured-values-natively.md) | 「比較の意味」の、要素とフィールドに利用者のインスタンスを使わない決まり | 構造で比べる | 要素の型のインスタンスで比べる |
| [ADR 0147](0147-compare-structured-values-natively.md) | 「演算子とメソッド」の、演算子の決まりと、メソッドの決まりの 2 | インスタンスは演算子に影響せず、書いていないメソッドは構造で比べる | 「演算子の意味」と「書いていないメソッド」のとおり |
| [ADR 0147](0147-compare-structured-values-natively.md) | 「型ごとの比較関数」の、mSSA VM は関数を作らない決まり | いつも比較の処理を使う | 手書きのインスタンスに達する型では、mCore の関数を使う |
| [ADR 0147](0147-compare-structured-values-natively.md) | 「実装しないこと」の、演算子がインスタンスを使うことと、`compare` から `min`、`max`、`ordering` を導くこと | 実装しない | 実装する |
| [ADR 0147](0147-compare-structured-values-natively.md) | 「実装しないこと」の、評価器と mSSA VM で関数の値を比べた結果 | 決めない | 検査で拒む |
| [ADR 0147](0147-compare-structured-values-natively.md) | 不変条件の表の、制約の無い `same x y = x == y` を `[1]` に使う行 | 真 | `E02114`。`Eq a =>` を足した同じ関数で、真を確かめる |
| [ADR 0147](0147-compare-structured-values-natively.md) | 不変条件の表の、`compare x y = 5` と書いた型の `compare [Lo] [Hi]` | `-1` | `1` |
| [ADR 0147](0147-compare-structured-values-natively.md) | 不変条件の表の、`eq a c = True` と書いた型の `Red == Green` | 偽 | 真 |
| [ADR 0147](0147-compare-structured-values-natively.md) | 不変条件の表の、`f == f`、`[f] == [f]` の行 | `E09008` | `E02114` |

### 文書

[仕様](../specifications.md)に、演算子の意味、中の要素の比較、`Map` と `Set` の順序、パターン照合、篩型の仮定を書く。
標準ライブラリの `Eq` と `Ord` の文書に、`eq x y = x == y` と書かないことを書く。

## 実装しないこと

- `Eq` と `Ord` のメソッドに、`<` などを加えること。演算子ごとに違う定義を書けると、順序の食い違う型を作れる。
- インスタンスが法則を満たすかの検査。
- `eq x y = x == y` のような、自分を呼び続ける定義の検出。数えた範囲で、`std::Eq` のインスタンスにこの形は無かった。
- Haskell のインスタンスを Emet の演算子で使うことと、Haskell の型への孤児のインスタンスを許すこと。
- `Vec`、`Proxy`、`Graph`、名前の無いレコードへの、組み込みのインスタンスの追加。
- `Map` と `Set` の、ネイティブと wasm の実装。
- `show` など、ほかのクラスのメソッドを、中の要素で使うこと。

## 型とデータ構造

```rust
// src/comparison.rs（新しいファイル）
/// 型とクラスから選んだ比較。全ての実行経路が、この選び方を使う。
/// 評価器は実行しながら足し、mCore への変換はビルドのときに 256 種類まで足す。
pub(crate) struct ComparePlans {
    /// `None` は、まだ作っていない手順。初めて比べるときに作る。
    nodes: Vec<Option<CompareNode>>,
    types: Vec<(Ty, CompareKind)>,
    /// 型の別名を展開し、篩型の条件を除いた型の名前と、種類。
    index: BTreeMap<(String, CompareKind), PlanId>,
}

impl ComparePlans {
    /// 番号だけを割り当てる。要素の型はたどらない。
    fn plan(&mut self, ty: &Ty, kind: CompareKind) -> PlanId;
    /// まだ無ければ作る。要素とフィールドの型には、`plan` で番号を割り当てる。
    fn node(&mut self, id: PlanId) -> &CompareNode;
}

/// ADR 0147 の型を、`src/compiler/compare_lowering.rs` から移す。
pub(crate) enum CompareKind { Eq, Ord }

pub(crate) struct PlanId(usize);

pub(crate) enum CompareNode {
    /// 手書きのインスタンスに達しない。ADR 0147 の比較を使う。
    Structural,
    /// 手書きのインスタンスのメソッド。
    Method { instance: InstanceId, evidence: BTreeMap<String, Ty> },
    /// `deriving ... via` の型に写して比べる。
    Via { target: PlanId },
    /// リスト、`Set` など、同じ型の要素の並び。
    Elements(PlanId),
    /// `Map k v`。昇順の、キーと値の並び。
    Entries { key: PlanId, value: PlanId },
    /// タプルとデータ型。構築子の宣言の順に、フィールドの比較。
    Fields(Vec<Vec<PlanId>>),
    /// `Down` の `compare`。引数を入れ替える。
    Swapped(PlanId),
}

/// インスタンスの宣言。型の名前だけでは区別できないので、頭の型を持つ。
pub(crate) struct InstanceId {
    module: String,
    class: String,
    head: String,
}

// src/eval.rs
struct ClassMethodDispatch {
    // 今の `BTreeMap<String, Rc<FnDef>>` を置き換える。
    instances: BTreeMap<InstanceId, Rc<FnDef>>,
    // ほかのフィールドは、今と同じ。
}
```

再帰する型の `CompareNode` は、自分の `PlanId` を指す。
手書きのインスタンスに達しない型は、「構造の比較を使い続ける条件」の手順で先に見つけ、要素をたどらずに `Structural` にする。

## 不変条件

- I1: `Float` と `Double` のほかの型で、`x == y` は `eq x y`、`x /= y` は `neq x y`、`x < y` は `compare x y < 0` と同じ結果になる。`<=`、`>`、`>=` も、演算子の表のとおりになる。
- I2: リスト、タプル、データ型、`Map`、`Set` の比較は、中の値を、その型のインスタンスで比べた結果になる。
- I3: `Eq` か `Ord` の制約を持つ標準ライブラリの関数は、その型のインスタンスで比べる。
- I4: 手書きのインスタンスと `deriving ... via` に達しない型の比較は、結果と `mcore-ir` が、[ADR 0147](0147-compare-structured-values-natively.md) の実装と同じである。「達しない」は、「構造の比較を使い続ける条件」の手順で決める。
- I5: インスタンスの無い型を含む比較と、制約の無い型変数の比較は、型のどこにあっても、検査が `E02114` で拒む。
- I6: 受けいれたプログラムの比較の結果は、評価器、mSSA VM、ネイティブ、wasm で同じである。
- I7: 使うインスタンスは、型だけで決まる。構築子の名前が同じ、ほかの型のインスタンスを使わない。ドキュメントテストの式だけは例外で、名前から一つに決まらなければ `E02114` で止まる。
- I8: 演算子の意味は、モジュールが `Eq` か `Ord` という名前のクラスを宣言しても変わらない。
- I9: 手書きのインスタンスを持つ型と型変数の比較から、同じ式のほかの等式や不等式を導かない。
- I10: 手書きのインスタンスに無いメソッドは、同じインスタンスの `eq` か `compare` から決まる。
- I11: パターン照合は、`Eq` と `Ord` のメソッドを呼ばない。
- I12: 停止するどの `compare` でも、`List.sort` と `Map` の操作は停止し、異常終了しない。

次の表の `K` と `D` は、「今の比較が使うもの」の型である。
`N` は、インスタンスの無い `data N = N Int` である。
`EmetColor` は、「Haskell から取り込んだ型」の例の型である。

経路の列は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)、[ADR 0147](0147-compare-structured-values-natively.md)、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) を実装した後に、この ADR が求める結果である。

- **動く**: 期待の値になる。
- **拒む**: 実装の無い組み込みなので、誤った値を出さずに止まる。mSSA VM は `E02102`、ネイティブと wasm は `E09008` とする。
- **検査**: 全ての経路に共通の型検査が、期待の診断で拒む。

- **対象外**: その経路では確かめない。

評価器では、「検査」のほかの行が動く。
例外は、Haskell の関数を呼ぶ `EmetColor` の行である。
評価器は Haskell の関数を動かせず、`emet test` は `E08007` で止まるので、この行はネイティブと wasm だけで確かめる。

| 入力 | 期待 | mSSA VM | ネイティブと wasm | 不変条件 |
| --- | --- | --- | --- | --- |
| `K 1 2 == K 1 3`、`K 1 2 /= K 1 3`、`K 1 2 == K 2 2` | 真、偽、偽 | 動く | 動く | I1, I6 |
| `K 1 0 < K 2 0`、`K 2 0 < K 1 0`、`K 1 0 <= K 1 9` | 偽、真、真 | 動く | 動く | I1, I6 |
| `[] == []`（要素の型は決まらない）、`[] == [K 1 2]` | 真、偽 | 動く | 動く | I2, I5, I6 |
| `[K 1 2] == [K 1 3]`、`(K 1 2, 0) == (K 1 3, 0)`、`Just (K 1 2) == Just (K 1 3)` | 全て真 | 動く | 動く | I2, I6 |
| `[K 1 2] < [K 1 3, K 0 0]`、`[K 1 0] < [K 2 0]` | 真、偽 | 動く | 動く | I2, I6 |
| `D (K 1 2) == D (K 1 3)`、`D (K 1 0) < D (K 2 0)` | 真、偽 | 動く | 動く | I2, I6 |
| `K` を持つ再帰する木の、二つめのフィールドだけが違う値の `==` | 真 | 動く | 動く | I2, I6 |
| `compare (Down (K 1 0)) (Down (K 2 0))` | `-1` | 動く | 動く | I2, I6 |
| `compare x y = 5` と書いた `Lo \| Hi` の `compare Lo Hi`、`compare [Lo] [Hi]` | `5`、`1` | 動く | 動く | I2, I6 |
| `List.elem (K 1 2) [K 1 3]`、`List.length (List.nub [K 1 2, K 1 3])` | 真、`1` | 動く | 動く | I3 |
| `List.sort [K 1 0, K 2 0]` の先頭 | `K 2 0` | 拒む | 拒む | I3 |
| `Map.size (Map.fromList [(K 1 2, 0), (K 1 3, 0)])` | `1` | 拒む | 拒む | I3 |
| `Map.keys (Map.fromList [(K 1 0, 0), (K 2 0, 0)]) == [K 2 0, K 1 0]` | 真 | 拒む | 拒む | I2, I3 |
| `Map.size (append (Map.fromList [(K 1 2, 0)]) (Map.fromList [(K 1 3, 0)]))`、同じ二つの `mconcat` の大きさ、`Set` の `append` の大きさ | 全て `1` | 拒む | 拒む | I3 |
| `Eq` だけを手書きし、`Ord` を導いた型の、`Map` のキー | `compare` に従う | 拒む | 拒む | I3 |
| `shouldBe (K 1 2) (K 1 3)` | 成功 | 拒む | 拒む | I3 |
| `[1, 2] == [1, 2]`、`Red < Blue`（導いたインスタンス）を含むプログラム | [ADR 0147](0147-compare-structured-values-natively.md) と同じ `mcore-ir` | 動く | 動く | I4 |
| `N 1 == N 1`、`[N 1] == [N 1]`、`(N 1, 0) == (N 1, 0)`、`Just [N 1] == Nothing` | `E02114` | 検査 | 検査 | I5 |
| `inc == inc`、`[inc] == [inc]` | `E02114` | 検査 | 検査 | I5 |
| `data F = F (Int -> Int) deriving (Eq)` | 宣言の位置で `E02114` | 検査 | 検査 | I5 |
| 制約の無い `same x y = x == y`、`Eq a =>` の付いた同じ関数、`Ord a =>` の付いた同じ関数 | `E02114`、通る、通る | 検査、動く、動く | 検査、動く、動く | I5 |
| 署名の無い局所の `same` を、`Int` と `String` に使う、`N` に使う | 通る、`E02114` | 動く、検査 | 動く、検査 | I5 |
| `use :: (forall a. a -> a -> Bool) -> Int` に `\x y -> x == y` を渡す | `E02114` | 検査 | 検査 | I5 |
| `data Box a = Box Int` に `Eq (Box Int)` と `Eq (Box Bool)` を書いた `Box 1 == Box 2`。`Box Int` の注釈を付けた同じ比較 | `E02114`、`Eq (Box Int)` の値 | 検査、動く | 検査、動く | I5, I7 |
| `Haskell.fromInt 1 == Haskell.fromInt 1`、`[Haskell.fromInt 1] == []`（[ADR 0153](0153-keep-haskell-types-distinct.md) の後） | `E02114` | 検査 | 検査 | I5 |
| `EmetColor` の `==`、`Haskell.toInt a == Haskell.toInt b`（同じ） | `sameColor` の値、`Int` の比較の値 | 対象外 | 動く | I1 |
| 4 個、5 個、8 個の `Int` の組の `==` | 全て真 | 動く | 動く | I2, I5 |
| `Just Fin.FZ == Nothing`（`Fin 1` の値） | 偽 | 動く | 動く | I2, I5 |
| いつも真の `Eq (Box Int)` と、いつも偽の `Eq (Box Bool)` での、`Box Int` と `Box Bool` の `==` | 真、偽 | 動く | 動く | I6, I7 |
| 別々のモジュールの同じ名前の型 `T` の、違うインスタンスでの `==` | それぞれのインスタンスの値 | 動く | 動く | I6, I7 |
| いつも真の `Eq (Box Int)` と、いつも偽の `Eq (Box Bool)` を持つ `Box` の、ドキュメントテストの式 `Box 1 == Box 2` | 実行時の `E02114` | 対象外 | 対象外 | I7 |
| `f :: Eq a => Int -> a -> Bool`、`f n x = n <= 0 ? x == x : f (n - 1) [x]` の `f 0 (K 1 2)`、`f 300 (K 1 2)` | 真、真 | `E09008` | `E09008` | I2, I6 |
| `data Nest a = Nil \| Cons a (Nest (a, a)) deriving (Eq)` の `Cons 1 (Cons (2, 3) Nil)` どうしの `==` | 真 | 動く | `E09008` | I4, I6 |
| 同じ型の、`Cons (K 1 2) Nil == Cons (K 1 3) Nil` | 真 | `E09008` | `E09008` | I2, I6 |
| `newtype Age = Age Int` の `Ord` を `via (Down Int)` で導いた `Age 1 < Age 2` | 偽 | 動く | 動く | I2, I6 |
| 自分の `class Eq` を宣言したモジュールの `1 == 1` | 真 | 動く | 動く | I8 |
| 自分の `class Eq` のインスタンスだけを持つ型の `==` | `E02114` | 検査 | 検査 | I5, I8 |
| `x == y ? needs x y : 0`（`needs` は `k == x` を求める。型は `K`） | `E02111` | 検査 | 検査 | I9 |
| 同じ形で、型が `Int` | 通る | 動く | 動く | I9 |
| `compare` だけを逆の順で書いた `A \| B` の、`ordering A B`、`max A B` | `GT`、`A` | 動く | 動く | I6, I10 |
| `n = Double.nan`、`data T = T Double deriving (Eq, Ord)` の `T n == T n`、`compare (T n) (T 1.0)`、`T n < T 1.0`（[ADR 0146](0146-add-float-and-double-types.md) の後） | 偽、`1`、偽 | 動く | 動く | I2, I6 |
| 同じ `T` の `max (T n) (T 1.0)`、`max (T 1.0) (T n)`、`min (T n) (T 1.0)`、`min (T 1.0) (T n)`（同じ） | `T n`、`T 1.0`、`T 1.0`、`T n` | 動く | 動く | I6 |
| 同じ `T` の `max (T (-0.0)) (T 0.0)` と、`compare (W x) (W y) = compare x y` だけを手書きした `data W = W Double` の `max (W (-0.0)) (W 0.0)`（同じ） | `T 0.0`、`W (-0.0)` | 動く | 動く | I6, I10 |
| `max (n, K 1 0) (1.0, K 2 0)`、`max (1.0, K 1 0) (1.0, K 2 0)`（同じ） | 一つめ、一つめ | 動く | 動く | I2, I6 |
| いつも停止しない `eq` を持つ型の、構築子のパターン照合 | 停止する | 動く | 動く | I11 |
| いつも `1` を返す `compare` を持つ型の 0 個、1 個、1000 個の `List.sort` | 停止し、個数が同じ | 拒む | 拒む | I12 |

## 受けいれ条件

- A1: 不変条件の表の行が、`EmetColor` の行のほかは評価器で期待のとおりになり、mSSA VM、ネイティブ、wasm では経路の列のとおりになる。ネイティブと wasm は、aarch64-apple-darwin、x86_64-unknown-linux-gnu、wasm32-wasip1 で確かめる。
- A2: 手書きのインスタンスを持つ型を混ぜて、型と値を作る差分試験が、評価器、mSSA VM、ネイティブ、wasm で、それぞれ 200 組以上について通る。
- A3: 「今の比較が使うもの」の表の評価器の値が、「インスタンスの値」の列と同じになる。`same` は、署名に `Eq a =>` を足して確かめる。
- A4: 既存の試験が、期待する値を変えずに通る。ただし、「実装の順」の表に挙げた行の試験は、「この ADR の後」の列に合わせて直す。
- A5: golem の検査できる `*.emet` の診断が、変更の前と後で同じである。
- A6: 手書きのインスタンスを使わない次の処理が、この ADR の直前の版より、「テスト設計」の許す幅を超えて遅くならない。

## テスト設計

`tests/adr0152.rs` に、次の試験を置く。
A1 と A3 は、これらの試験で確かめる。

- `adr0152_i1_i6_operators_follow_instances`
- `adr0152_i2_i6_elements_follow_instances`
- `adr0152_i2_i6_generated_values_match_evaluator`: A2 の差分試験。期待は、試験の側に書いた参照の比較から求める。
- `adr0152_i3_library_functions_follow_instances`
- `adr0152_i4_structural_comparisons_are_unchanged`: `mcore-ir` を、[ADR 0147](0147-compare-structured-values-natively.md) の実装で作った期待のファイルと比べる。
- `adr0152_i5_missing_instances_are_rejected`: 診断の文面と位置も比べる。
- `adr0152_i7_instances_are_selected_by_type`
- `adr0152_i8_local_classes_do_not_change_operators`
- `adr0152_i9_user_equality_is_opaque_to_refinements`
- `adr0152_i10_omitted_methods_use_class_defaults`
- `adr0152_i11_patterns_do_not_call_methods`
- `adr0152_i12_unlawful_order_terminates`

A4 は、既存の試験の実行で確かめる。
A5 は、golem の `*.emet` を変更の前と後の `emet check` で検査し、出力を比べて確かめる。

A6 は、次の処理を、リリースビルドの直前の版と変更した版で計って確かめる。

| 処理 | 経路 |
| --- | --- |
| `Int` の `==` と `<` を 100 万回使うループ | 評価器、ネイティブ |
| 最後の要素だけが違う、100 万要素の `List Int` の `==` | 評価器、ネイティブ |
| 10 万要素の `List Int` の `List.sort` | 評価器 |
| 10 万個の組からの、`Int` のキーの `Map.fromList` | 評価器 |

`List.sort` と `Map.fromList` は、ネイティブに実装が無いので、評価器だけで計る。

1. 測定の揺れを先に求める。直前の版どうしを交互に 11 回ずつ動かし、所要時間の中央値の差の割合を取る。これを 5 回繰り返し、最も大きい割合を揺れとする。
2. 揺れが 5% を超えたら、判定せず、ほかの処理を止めて計り直す。
3. 直前の版と変更した版を、同じ形で 11 回ずつ動かす。許す幅は、揺れの 2 倍と 3% の、大きいほうとする。

3% と 5% は仮の値で、実測から決めたものではない。
起案の時に測定を試みたが、マシンの負荷が高く、何もしない試験の `emet test` に 247 秒かかったので、揺れを求められなかった。
実装の前に揺れを計り、記録を `docs/benchmarks/` に置く。

## トレードオフ

### インスタンスの無い型の扱い

インスタンスの無い型は、誤りにする。
次の三つの案を比べた。

| 案 | 今のコードへの影響 | 問題 |
| --- | --- | --- |
| 誤りにする（採る） | 数えた範囲で、新しく拒まれるものは 0 箇所 | 比べる型に `deriving` が要る |
| 構造の比較に戻る | 0 箇所 | 型にインスタンスを足すと、離れた場所の比較の意味が、診断なしで変わる。関数の比較は、実行時まで誤りが分からない |
| 自動で導く | 今の `E02114` が通るようになる | 比べてほしくない型を、作者が比べられないままにできない。後から手書きのインスタンスを足すと、意味が変わる |

`N 1 == N 1` は、今も `E02114` である。
誤りにする案は、この決まりを、リストの中と型変数にも当てはめるだけである。

### 制約の無い型変数の比較

`same :: a -> a -> Bool`、`same x y = x == y` の扱いには、二つの案がある。

| 案 | 良い点 | 悪い点 |
| --- | --- | --- |
| (ア) 拒む（採る） | 署名を見れば、インスタンスが要ると分かる。Haskell と同じである。誤りは、関数の定義の位置に出る | 今動く書き方が拒まれる。[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と [ADR 0147](0147-compare-structured-values-natively.md) の行を置き換える。`forall` の型の引数に、比べる関数を渡せなくなる |
| (イ) 受けいれ、呼び出しの型ごとの複製のときにインスタンスを選ぶ | 今動くプログラムと、二つの ADR の行がそのまま残る | `same (N 1) (N 1)` の誤りは、署名に現れない条件の違反として、呼び出しの位置に出る。`forall` の型の引数の中では型が決まらず、評価器では値の名前で選ぶ例外が増え、ネイティブでは `E09008` になる |

(ア) を採るのは、数えた範囲に、制約の無い型変数の比較が 0 箇所だったからである。
失うものが見つからず、I7 の例外をドキュメントテストだけに限れる。

(イ) では、`List` の中の `N` のような具体的な型の決まりは、(ア) と同じである。
検査器は、制約の無い関数が比べる型変数を記録し、呼び出しの位置でインスタンスを確かめる。
「実装の順」の表のうち、制約の無い `same` の 2 行と、`forall` の 2 行と、複製の決まりの 1 行は、置き換えない。

### 型から選ぶことの費用

値の型の名前で選ぶ案は、型の記録が要らず、変更が小さい。
しかし、「インスタンスの選び方」の二つの誤りが残る。
ネイティブの値は型の名前を持たないので、評価器とほかの経路で、選び方も分かれる。

### 速さ

手書きのインスタンスに達する型の比較は、要素ごとにメソッドを呼ぶので、構造の比較より遅くなる。
どれだけ遅くなるかは、計っていない。
達しない型の比較は、A6 で確かめる。
数えた演算子の比較は、全て、達しない型の比較である。

### 段を分けて移す案

初めに警告を出し、次のリリースで意味を変える案もあった。
利用者が書き換える時間はできるが、その間は、`eq` と `==` の食い違いが残る。
影響を受ける箇所が見つからなかったので、採らない。
ただし、数えたのは手元のリポジトリだけである。
外の利用者のコードへの影響は、確かめていない。

### 演算子を構造の比較のままにする案

演算子を今のままにし、`eq` だけがインスタンスを使う決まりは、[ADR 0147](0147-compare-structured-values-natively.md) の決定である。
この決まりでは、`Eq a =>` の関数の結果が、本体に `==` と `eq` のどちらを書いたかで変わる。
`Map` のキーを、利用者の順序で並べる方法も無い。

## 参考文献

- [ADR 0054](0054-pass-standard-class-evidence.md)
- [ADR 0076](0076-add-rank-n-types-and-type-operators.md)
- [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)
- [ADR 0145](0145-resolve-project-modules-in-emet-test.md)
- [ADR 0146](0146-add-float-and-double-types.md)
- [ADR 0147](0147-compare-structured-values-natively.md)
- [ADR 0153](0153-keep-haskell-types-distinct.md)
