# ADR 0150: or パターンと、名前の無いレコードのパターンの網羅性を正しく調べる

Status: superseded [{"part":"実装すること","by":["docs/adr/0187-reject-unreachable-branches-and-repeated-pattern-variables.md"],"kind":"replace","note":"選ばれない枝の E07100 を警告から誤りにする。判定は変えない"}]

## 文脈

次の関数は、全ての値を扱う。

```emet
h :: Maybe Bool -> Int
h (Just (True | False)) = 3
h Nothing = 4
```

しかし、型検査は ``E02103: missing case `Just _` `` で拒む。
`Just True` と `Just False` の二つの等式に分けると通る。

or パターンは、[ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md) で、網羅性の検査を保ったまま分岐を短く書くために入れた。

逆に、次の関数は、`{ x = 1, y = 2 }` のほかの値を扱わないのに、検査を通る。

```emet
g :: { x :: Int, y :: Int } -> Int
g { x = 1, y = 2 } = 7
```

この ADR は、入れ子にした or パターンと、名前の無いレコードのパターンの網羅性を、正しく判定する。

## 調査した事項

調査は 2026-12-22 に、main（`d264f3b`）のコードで行った。
行番号は `src/pattern.rs` の、この版のものである。
このファイルは、前の main（`4d3ab5a`）と同じである。
二つの結果の表は、`4d3ab5a` と `src/pattern.rs`、`src/typesys.rs` が同じ版で、型検査だけを動かして得た。

### or パターンの結果

| パターン | 正しい判定 | 今の判定 |
| --- | --- | --- |
| `Just (True \| False)`、`Nothing` | 網羅 | `E02103`、`Just _` |
| `case` の同じ枝 | 網羅 | `E02103`、`Just _` |
| `(True \| False, _)` | 網羅 | `E02103`、`(_, _)` |
| `Just (True \| False, True \| False)`、`Nothing` | 網羅 | `E02103`、`Just (_, _)` |
| `[]`、`(True \| False) : xs` | 網羅 | `E02103`、`(_ : _)` |
| `Just ([] \| (y : ys))`、`Nothing` | 網羅 | `E02103`、`Just _` |
| `W { b = (True \| False) }` | 網羅 | `E02103`、`W _` |
| `Just (Nothing \| Just (True \| False))`、`Nothing` | 網羅 | `E02103`、`Just _` |
| `Just ((True \| False) \| True)`、`Nothing` | 網羅 | `E02103`、`Just _` |
| `Just (A \| B)`、`Nothing`（構築子は `A`、`B`、`D`） | 漏れは `Just D` | `E02103`、`Just _` |
| `Just (True \| False)`、`Nothing`、`_` | 最後は到達しない | 警告が無い |
| `Just (True \| False)`、`Just _`、`Nothing` | 2 番目は到達しない | 警告が無い |

次の形は、正しく判定した。

- 引数の全体の or パターン。`True | False`、`A | (B | D)`、二つの引数の両方
- 外側の or パターン。`Just True | Just False`
- 同じ場所に、or でない構築子の行が一つでもあるもの。`Just (A | B)` と `Just D`
- 整数の `Just (1 | 2)` と `Just _`、`Just (1 | _)`

最後の行が示すとおり、整数のパターンには影響が無い。

### or パターンの原因

検査は、列ごとに、その型の構築子の全体を調べる（`infer_column_domain`、474-494 行）。
引数の列では、型検査器が渡す型から決める。
構築子や組の中の列には型を渡さない（551、579、643 行）ので、行の先頭のパターンから決める。

このとき、先頭が構築子の行だけを見て、or パターンの行を飛ばす（488-492 行）。
全ての行が or パターンか変数なら、構築子の全体が限りない型とみなす。
限りない型では、変数の行が無いかぎり、必ず漏れがあると判定する。

同じ列に現れた構築子を集める関数（`collect_present_heads`、466-474 行）は、or パターンの中も見る。
型を決めるときだけ、中を見ていない。

到達しない枝の検査も同じ関数を使うので、逆に、到達しない枝を見つけられない。

### 名前の無いレコードの結果

`b` と `c` は `Bool`、`x` と `y` は `Int` のフィールドである。

| パターン | 正しい判定 | 今の判定 |
| --- | --- | --- |
| `{ x = 1, y = 2 }` | 漏れがある | 網羅 |
| `{ b = True }`。引数と `case` の両方 | 漏れは `{ b = False }` | 網羅 |
| `{ b = True \| q }` | 漏れは `{ b = False }` | 網羅 |
| `Just ({ b = True })`、`Nothing` | 漏れは `Just ({ b = False })` | 網羅 |
| `{ b = True, c = _ }`、`{ c = True, b = False }` | 漏れは `{ b = False, c = False }` | 網羅。2 番目に `E07100` |
| `{ b = True, c = _ }`、`{ c = _, b = False }` | 網羅 | 2 番目に `E07100` |
| `{ x = 1, y = 2 }`、`_` | 網羅 | 2 番目に `E07100` |
| `{ x, y }` | 網羅 | 網羅 |

照合しない値を渡すと、評価器は `non-exhaustive pattern match` で止まる。

原因は、`NormPat::from_ast` が、名前の無いレコードのパターンを、何にでも合う `Wildcard` に変えることである（320 行）。
フィールドのパターンは捨てられる。

`data` のレコードには、この誤りが無い。
構築子の宣言の順にフィールドを並べ、書かれていないフィールドだけを `Wildcard` にする（321-339 行）ためである。
次の五つで、正しい判定になることを確かめた。

- `W { b = True, n = 1 }` だけの関数
- `b` が `True` と `False` の二つの等式
- 等式ごとに違うフィールドだけを書いた関数
- フィールドを宣言と違う順に書いた関数
- `Just` の中のレコード

### 型の誤りがあるとき

型検査が誤りを見つけても、網羅性の検査は動く。
`f :: { b :: Bool } -> Int` に `f True = 1`、`f { b = False } = 2` と書くと、型の誤り `E02101` のほかに、網羅性の検査も結果を出す。
そのため、一つの列に、構築子と名前の無いレコードが混ざることがある。

### 漏れの例の括弧

`Maybe (Maybe Bool)` を `Nothing`、`Just Nothing`、`Just (Just True)` で分けると、漏れの例は `Just Just False` と出る。
引数を持つ構築子が引数になっても括弧を付けないので、Emet のパターンとして読めない。
名前の無いレコードを構築子の引数に書くときも、括弧が要る。
`Just { b = True }` は、名前の付いたレコードのパターンと読まれ、``E02108: constructor `Just` is not a record`` になる。

### 修正の確かめ

`src/pattern.rs` の写しを変え、上の二つの表の全ての入力で、正しい判定になることを確かめた。
正しく判定していた形の結果は、変わらなかった。

`d264f3b` の写しでも、「実装すること」のとおりに変え、次の入力で確かめた。

- 1 行目が `_` の列、1 行目が or パターンの列、`Just` の中のレコードに or パターンと `Maybe` を混ぜた列は、正しい漏れの例になった。
- 構築子とレコードの混ざった列は、どちらを先に書いても panic せず、`E07100` も出なかった。
- 上の `Maybe (Maybe Bool)` の漏れの例は、`Just (Just False)` になった。

main が `89b53e9` に進んだ後に、同じ変更をその写しに当て直し、下の A2 と A3 の形の試験を動かした。
20000 組の等式で、網羅、到達、漏れの例の判定は、総当たりの照合と全て一致した。
漏れの例の文字列も、全て読み戻せた。
既存の試験は、main の `89b53e9` に、この ADR と [ADR 0149](0149-lower-structural-records-to-mimoid.md) の試しの変更をどちらも入れた写しで動かした。
660 件が成功し、16 件が失敗した。
失敗の文面は、12 件がポートを開く操作の拒否、4 件が libpeghs か peg-hs が無いことで、試しの変更によるものではないと推測する。
変更前の版では動かしていない。
`adr0037` の一部、`adr0038` から `adr0041`、`adr0097`、`adr0127`、`adr0128`、`adr0131`、`adr0133` から `adr0135`、`adr0137` から `adr0140`、`adr0145` は、ディスクの空きと時間の都合で動かしていない。

### 実行

or パターンの変換は正しい。
`Just (A | B)`、`Just D`、`Nothing` で分ける関数は、評価器、mSSA VM、ネイティブ、wasm で、期待する `3354` になった。
`Bool` のパターンは、[ADR 0148](0148-lower-bool-patterns-to-conditions.md) が直す誤りで、ネイティブと wasm で正しく動かない。

## 実装すること

### or パターン

`infer_column_domain` は、型が渡されないか、渡された型から構築子の全体が決まらないとき、列に現れた構築子の一つから型を決める。
構築子は、or パターンの中も、入れ子の深さによらずに探す。
一つも現れなければ、今と同じく、限りない型とみなす。

一つの列の構築子は、型検査を通っていれば全て同じ型なので、どれを使っても結果は同じである。

### 名前の無いレコード

`NormPat` に、ラベルと、フィールドのパターンの対応を持つ `Record` を足す。
`Pattern::AnonRecord` は、これに変える。
`| rest` は判定に影響しない。

検査は、行列のどれかの行のその列か、調べるパターンに `Record` があれば、その列を開く。
行の順によらず、or パターンの中も、入れ子の深さによらずに見る。

1. 調べるパターンが or パターンなら、先に枝に分ける。一つの枝でも有用なら、有用とする。
2. 列の全ての行と、調べるパターンから、ラベルを集める。or パターンの中も見る。
3. ラベルの順に列を並べる。行が書いていないラベルと、変数の行は、`Wildcard` とする。or パターンの行は、枝ごとの行に分ける。
4. 開いた行列で、同じ検査を続ける。

名前の無いレコードの列に、構築子、組、リテラルの行があるのは、型の誤りがあるときだけである。
その行は、開いた行列から除く。
調べるパターンが構築子、組、リテラルのときは、有用とみなし、`E07100` を出さない。
誤りは、型検査が `E02101` で報告する。

漏れの例は、開いた列から `{ b = False }` の形に戻す。
何にでも合うフィールドは省き、全て省かれたら `_` とする。
[ADR 0151](0151-check-unexported-haskell-constructors.md) の「名前の無い場合」が漏れたフィールドだけは、下の「ほかの ADR との順序」のとおり、省かない。

### 漏れの例の括弧

引数を持つ構築子が、ほかの構築子の引数になるときは、括弧で囲む。
名前の無いレコードも、構築子の引数になるときは、`Just ({ b = False })` のように括弧で囲む。
`(_ : _)` と組は、今の形のままで引数になれる。

### ほかの ADR との順序

[ADR 0148](0148-lower-bool-patterns-to-conditions.md) を先に入れる。これは必須の条件である。
この ADR だけを入れると、今は型検査が拒む `Just (True | False)` がビルドを通り、ネイティブでは異常終了し、wasm では誤った値を出す。
[ADR 0148](0148-lower-bool-patterns-to-conditions.md) の実装が main に入るまで、この ADR の実装を main に入れない。

[ADR 0149](0149-lower-structural-records-to-mimoid.md) とは、どちらが先でもよい。

[ADR 0151](0151-check-unexported-haskell-constructors.md) とも、どちらが先でもよい。
[ADR 0151](0151-check-unexported-haskell-constructors.md) は、公開していないコンストラクタを持つ Haskell の型に、`_` と変数だけが受ける「名前の無い場合」を足す。
後に実装するほうが、二つを次のように合わせる。

- 列から型を決めたとき、その型の名前の無い場合も調べる。or パターンが公開したコンストラクタを全て覆っても、名前の無い場合が残れば、漏れとする。
- 名前の無い場合の漏れは、漏れの例の中で、何にでも合う `_` と区別して持つ。
- その漏れがレコードのフィールドにあれば、`{ t = _ }` のように、フィールドを省かずに示す。省くと、どのフィールドに `_` の枝が要るか分からないためである。

この三つは試作に入れていないので、動くことを確かめていない。

### 文書

[仕様](../specifications.md)の網羅性の説明に、or パターンを、枝に分けて書いたときと同じに判定することと、名前の無いレコードのフィールドも調べることを書く。

リリースノートに、次のことを書く。

- `Just (True | False)` のような、入れ子の or パターンで全ての値を扱う関数が、検査を通る。
- 名前の無いレコードのパターンに漏れがある関数と `case` は、新しく `E02103` で拒まれる。示された漏れの例か、`_` の枝を足す。
- 到達しない枝の警告 `E07100` が、or パターンの後の枝に新しく出る。名前の無いレコードの、到達する枝への誤った `E07100` は消える。
- 漏れの例の入れ子のコンストラクタに、括弧が付く。

## 実装しないこと

- 構築子の中の列に、型検査器から型を渡すこと。
- 一つの or パターンの中の、重なった枝への警告。

## 型とデータ構造

`NormPat` に次の変種を足す。

```rust
/// 名前の無いレコード。書いていないラベルは、何にでも合う。
Record(BTreeMap<String, NormPat>),
```

## 不変条件

- I1: or パターンを使う等式の網羅性の判定は、or の枝ごとに等式を分けて書いたときと同じである。
- I2: 前の枝が or パターンで覆う枝は、到達しないと判定する。
- I3: 名前の無いレコードのパターンの判定は、同じフィールドを持つ `data` のレコードで書いたときと同じである。
- I4: or パターンも、名前の無いレコードのパターンも使わないプログラムの判定は、この ADR の前と同じである。漏れの例は、括弧だけが変わる。
- I5: 漏れの例は、Emet のパターンとして読め、その例に合う値の少なくとも一つは、どの等式にも合わない。調べる型の中の全ての型が、公開した有限個のコンストラクタだけを持つときは、その例に合う値の全てが、どの等式にも合わない。
- I6: 型の誤りがあるプログラムでも、網羅性の検査は panic しない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| or パターンの結果の表の、正しい判定が「網羅」の行 | 誤りが無い | I1 |
| `Just (A \| B)`、`Nothing` | `E02103`、`Just D` | I1 |
| `Just (True \| True)`、`Nothing` | `E02103`、`Just False` | I1 |
| `Just (1 \| 2)`、`Nothing` | `E02103` | I1 |
| `Just (True \| False)`、`Nothing`、`_` | 3 番目に `E07100` | I2 |
| `Just (True \| False)`、`Just _`、`Nothing` | 2 番目に `E07100` | I2 |
| `Just (True \| False)`、`Just True`、`Nothing` | 2 番目に `E07100` | I2 |
| 名前の無いレコードの結果の表の、漏れがある行 | `E02103` と、表の漏れの例。`{ x = 1, y = 2 }` は `_` | I3 |
| 名前の無いレコードの結果の表の、網羅する行 | 誤りも警告も無い | I3 |
| `{ x = 1, y = 2 }`、`{ x = a, y = b }`、`_` | 3 番目だけに `E07100` | I3 |
| `{ b = (True \| False), c = True }`、`{ b = False, c = _ }` | `E02103`、`{ b = True, c = False }` | I1, I3 |
| `_ True`、`{ b = True } False`（2 引数） | `E02103`、`{ b = False } False` | I3 |
| `({ b = True, c = Nothing } \| { b = False, c = _ })`、`{ b = _, c = Just False }` | `E02103`、`{ b = True, c = Just True }` | I1, I3 |
| `Nothing`、`Just ({ b = True, m = _ })`、`Just ({ b = False, m = (Nothing \| Just True) })` | `E02103`、`Just ({ b = False, m = Just False })` | I1, I3 |
| `{ b :: Bool }` の引数に `True`、`{ b = False }`。逆の順も | `E02101`。panic も `E07100` も無い | I6 |
| `Nothing`、`Just Nothing`、`Just (Just True)` | `E02103`、`Just (Just False)` | I5 |
| `{ x = 1, y = 2 }` の漏れの例 `_` と、`Just (1 \| 2)`、`Nothing` の漏れの例 `Just _` | 例に合う値のうち、`{ x = 1, y = 3 }` と `Just 3` は、どの等式にも合わない | I5 |
| `Z`、`A`、`B` のうち `A` と `B` だけを公開した Haskell の型 `T` で、`Just (A _ \| B _)`、`Nothing`（[ADR 0151](0151-check-unexported-haskell-constructors.md) の後） | `E02103`、`Just _`。[ADR 0151](0151-check-unexported-haskell-constructors.md) の help が付く | I1, I5 |
| 同じ `T` のフィールド `t` を持つ名前の無いレコードで、`{ t = (A _ \| B _) }`（[ADR 0151](0151-check-unexported-haskell-constructors.md) の後） | `E02103`、`{ t = _ }`。[ADR 0151](0151-check-unexported-haskell-constructors.md) の help が付く | I3, I5 |
| 上に `{ t = _ }` を足す（[ADR 0151](0151-check-unexported-haskell-constructors.md) の後） | 誤りも警告も無い | I3 |
| `{ p = { b = True }, c = _ }`、`{ p = _, c = True }` | `E02103`、`{ c = False, p = { b = False } }` | I3 |

## 受けいれ条件

- A1: 不変条件の表の全ての入力が、期待のとおりになる。
- A2: 深さ 3 までの `Maybe`、`Bool`、組、名前の無いレコードを混ぜた型を生成する。値が 400 個以下の型に、or パターン、`_`、`| rest` を混ぜた 1 個から 5 個の等式を、10000 組以上生成する。型の値を全て列挙して総当たりで照合し、次の三つが検査の結果と一致する。
  - 網羅しているか。
  - 等式ごとに、到達するか。
  - 漏れの例に合う値が一つ以上あり、その全てが、どの等式にも合わない。
- A3: A2 の漏れの例の文字列は、Emet のパターンとして読め、同じ値に合う。
- A4: 既存の試験が通る。調査で除いた試験も、CI で動かす。
- A5: 変更前の版と、この ADR を入れた版で、同じ試験を CI で動かし、変更前に成功した試験が全て成功する。両方の版で失敗する試験は、名前と文面を PR に書く。

除いた試験は、`adr0037` の一部、`adr0038` から `adr0041`、`adr0097`、`adr0127`、`adr0128`、`adr0131`、`adr0133` から `adr0135`、`adr0137` から `adr0140`、`adr0145` である。

[ADR 0151](0151-check-unexported-haskell-constructors.md) を待つ行の試験は、この ADR と [ADR 0151](0151-check-unexported-haskell-constructors.md) のうち、後に実装するほうに含める。

## テスト設計

`tests/adr0150.rs` に、次の試験を置く。

- `adr0150_i1_nested_or_patterns_are_exhaustive`
- `adr0150_i1_missing_cases_name_the_constructor`
- `adr0150_i2_covered_branches_are_unreachable`
- `adr0150_i3_structural_record_patterns_are_checked`
- `adr0150_i5_generated_patterns_agree_with_enumeration`: A2 と A3。シード値を固定し、生成した組に or パターンとレコードの両方を含むものがあることも調べる。
- `adr0150_i5_nested_witnesses_have_parentheses`
- `adr0150_i5_unexported_constructors_in_or_and_record_patterns`（[ADR 0151](0151-check-unexported-haskell-constructors.md) の後）
- `adr0150_i6_mixed_columns_do_not_panic`: 構築子、組、リテラルのそれぞれを、レコードの前と後に置く。

## トレードオフ

新しい警告 `E07100` が、今は警告の無いプログラムに出ることがある。
その枝は実際に到達しないので、受けいれる。
名前の無いレコードのパターンに漏れがあるプログラムは、いま検査を通るが、`E02103` で拒まれるようになる。
照合しない値では実行時に止まるので、受けいれる。

型検査器からレコードの型を渡し、全てのフィールドを列にする案もあった。
書かれていないフィールドは判定に影響しないので、パターンに現れるラベルだけで足りる。

検査の前に、or パターンを全て枝に分ける案もあった。
判定は同じになるが、組の中に or が並ぶと、行の数が枝の数の積になる。

構築子の中の列に型を渡す案もあった。
構築子が一つも現れない列でも型が分かるが、型引数の置き換えが要り、この誤りを直すには大きい。

## 参考文献

- [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md)
- [ADR 0148](0148-lower-bool-patterns-to-conditions.md)
- [ADR 0149](0149-lower-structural-records-to-mimoid.md)
- [ADR 0151](0151-check-unexported-haskell-constructors.md)
