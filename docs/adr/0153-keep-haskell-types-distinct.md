# ADR 0153: Haskell の型を Emet の型と別の型として扱い、境界での暗黙の変換をやめる

Status: accepted-pending {"depends":["docs/adr/0142-follow-haskell-evaluation-at-the-boundary.md"]}

## 文脈

Emet は、Haskell のモジュールを import して、その関数を呼べる（[ADR 0103](0103-import-haskell-modules-via-mimoid.md)）。
今は、Haskell の関数の型を Emet の型に読み替えて見せ、呼び出しのたびに値を変換している。
Haskell の `[Int] -> Int` は、Emet では `List Int -> Int` に見える。

しかし、暗黙の変換は、値の形が違う組み合わせのそれぞれに規則を必要とする。
`tett23/emet` の PR 203 が実装した [ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) は、型引数を入れた変換、再帰する型の変換、型変数に入る型の検査を定める。
[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) は変換を遅らせる規則を足し、提案中の [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と [ADR 0151](0151-check-unexported-haskell-constructors.md)（提案中）は、整数と一部公開の型の規則を足す。

そこで、指示者は 2026-12-22 に、次の方針を決めた。

> Haskellの関数にはHaskellの型しか渡せない。そこに互換性はない。組みあわせて動かしたいなら、共通で動く型を定義してラッパー書くなりしてもらうことにします

この ADR は、この方針を、型の名前、値の変換、ラッパーの書き方、診断に具体化する。
Haskell の `Int` は、Emet の `Int` とは別の型になる。
値を渡すときは、利用者が変換の関数を書く。

Haskell のモジュールの中だけの呼び出しは、この ADR の影響を受けない。
したがって、peg-hs と golem のソースを変えずに動かす目的は変わらない。

以下では、Haskell のモジュールか Haskell の標準ライブラリが定義する型を、Haskell の型と呼ぶ。
Haskell の型を Haskell の型に適用した型も、Haskell の型である。
ほかの型を Emet の型と呼ぶ。

## 調査した事項

調査は 2026-12-22 に行った。
対象は、PR 203 の `ef0413c`（main の `89b53e9` に [ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) の実装を載せたもの、mimoid `993e4b2`）である。
行番号も、この版のものである。

### 今の読み替え

型の読み替えは、`hs_ty_to_emet`（`src/haskell_import.rs:2255`）が行う。

| Haskell の型 | Emet での見え方 |
| --- | --- |
| `Int`、`Integer` | `Int` |
| `Bool`、`Char`、`()` | 同じ名前の型 |
| `Double`、`Float` | `Rat` |
| `[a]`、`String` | `List a`、`List Char` |
| `Maybe a`、タプル、関数 | 同じ形の Emet の型 |
| `ByteString`、`Text`（`lang = "haskell"` の依存） | Emet の `ByteString`、`Text` |
| `ByteString`、`Text`（`hs::` の標準ライブラリ） | Haskell の型のまま |
| 利用者のデータ型、`Map` など | Haskell の型のまま |

同じ `Text` が、どこから import したかで違う型に見える。

### 別の型として書ける名前

Haskell の型を別の型として書く形は、すでに動いている。
[ADR 0112](0112-haskell-stdlib-namespace.md) は `hs::Data::ByteString::ByteString` という名前を定め、`tests/adr0112.rs` は、これと Emet の `ByteString` が混ざらないことを確かめている。

`hs::Prelude::Int` も、`import hs::Prelude` があれば別の型になった。
`f :: hs::Prelude::Int -> Int` に、今の読み替えで `Int` を返す Haskell の `inc` の結果を渡すと、次の診断が出た。

```text
error[E02101]: type mismatch: expected `Prelude.Int`, found `Int`
```

ただし、今の名前の解決には、次の二つの穴がある。

- `hs::Prelude::Bogus` のような無い型を書いても、診断が出ない。Emet の無い型 `Foo` は `E02102` になる。
- `import hs::Prelude` を書かないと、`hs::Prelude::Int` は、Haskell の関数の型に現れる `Int` と一致しない。

### 試作

読み替えと変換をやめ、変換の関数だけに今の変換を使う試作を作った。
この一つめの試作で変えたのは、`src/haskell_import.rs` だけである。
データ型のコンストラクタのタグの変換は、残した。
変換の関数は、試作では Haskell の恒等関数として書き、片側の型だけを Emet の型に読み替えた。

aarch64-apple-darwin のネイティブで、次の結果になった。
結果が `123` の行と最後の行を除き、wasm32-wasip1 でも同じ結果になった。

| プログラム | 結果 |
| --- | --- |
| 「ラッパーの書き方」の整数の例と同じ形 | `42` |
| 同じ節の文字列の例を、Emet の側を `List Char` にしたもの | 期待した長さの `4` |
| 同じ節のリストの例と同じ形で、`[1, 2, 3, 4]` の偶数の合計 | `6` |
| 同じ節のリストの例で、`[3, 1, 2]` を並べ替えて、桁として並べる | `123` |
| フィールドが Haskell の `Int` のデータ型を、Emet で作り、Haskell で並べ替え、Emet で照合する計算と、Emet の関数を `fromFun` で渡す計算 | `410` |
| 型変数を持つ Emet の関数に、Haskell の関数の結果を渡す | 検査に成功し、期待した値 |

二つめの試作では、`src/typesys.rs` と `src/compiler/mcore.rs` も変え、次を足した。
データ型のコンストラクタのタグの変換をやめ、`hs::Prelude::List` などの名前と、「型変数」の節の検査を入れた。
次の結果は、ネイティブと wasm で同じである。

| プログラム | 結果 |
| --- | --- |
| 再帰する木と正格なフィールドの型を、Emet と Haskell の両方で作り、両側で合計する。使わないフィールドが `error` の値も受け取る | 期待した `10307106` |
| 型に `hs::Prelude::List a` と `hs::Prelude::Fn` を書いた `mapHs` とラッパーを使い、二引数の関数を `fromFun` を重ねて渡す | 期待した `515` |
| 型に `hs::Prelude::Int` を書いた Emet の `dbl` を、Haskell が import して二回使う | 期待した `12` |
| 終わりの無い Haskell のリストの先頭の 3 要素を、`uncons` で取り出して足す | 期待した `6` |

同じ試作で、`Haskell.fromList [1, 2]`、`List a` の値を `fromList` に渡す多相な関数、`mapHs` の型変数への `Int` は `E03006` に、`hs::Prelude::Bogus` は `E02102` になった。

次の二つは、試作では期待どおりにならなかった。
試作の `toPair` と `toList` が使う今の変換は、中の値も評価すると推測する。
「変換の関数」の規則に合わせるには、中の値をサンクのまま渡す変換を新しく書く必要がある。

- Haskell の `(n, error "boom")` に `toPair` を使い、1 番目だけを使うと、終了コード 1 で止まった。
- Haskell の `[error "boom", n]` に `toList` を使って長さを求めると、ネイティブで SIGSEGV（終了コード 139）になった。要素を `n + 1` に変えると、期待した `2` になる。

次は確かめていない。

- 文字列の例の `String` 版。Emet の `String.chars` の誤り（「Emet の標準の関数で変換を書けるか」）のために、試作の変換では動かせない。
- 型引数を変えながら再帰する型と、型構築子を引数に取る型。
- 「型変数」の節のうち、Emet のデータ型の引数、署名の無い関数、型クラスのメソッドの扱い。
- Haskell の型構築子の引数に Emet の型を書いた位置で、`E03006` を出すこと。試作は、その型の値を使う位置で出す。

取り違えは、`E02101` か `E02114` で止まった。

| 式 | 診断 |
| --- | --- |
| `area 6 7` | ``E02101: type mismatch: expected `Prelude.Int`, found `Nat` `` |
| Haskell の `Int` どうしの `+` | ``E02101: arithmetic `+` requires numeric operands`` |
| Haskell のデータ型どうしの `==` | ``E02114: no instance for `Eq H.Point` `` |

### 今のプログラムへの影響

試作で、Haskell の import を使う既存の試験のファイル 17 個（`tests/adr0103.rs` から `tests/adr0133.rs`）を動かした。
70 個の試験のうち 39 個が失敗し、31 個が成功した。
どの失敗にも、型の取り違えの `E02101` が出た。
実行時の誤りになったものは無い。

| 失敗した試験が取り違えた型 | 試験の数 |
| --- | --- |
| `Int`、`Nat`、`Bool` だけ | 20 |
| リスト、`Char`、`Text`、`ByteString`、`Maybe`、タプル、関数などを含む | 19 |

成功した 31 個のうち 2 個（`adr0118_i2_…` と `adr0128_i3_…`）は、peg-hs のソースが手元に無いために中身を動かしていない。
この二つは Haskell の `Text` を Emet の `Text.unpack` に渡すので、直す必要があると推測する。
したがって、直す試験は 41 個と見込む。

試験のほかに、直すプログラムは無かった。
`examples`、`stdlib`、mimoid の `languages/emet` には、Haskell の import が無い。
手元の `tett23` のリポジトリにも、`lang = "haskell"` を書いた `emet.toml` は無かった。
README と仕様書には、Haskell の関数を呼ぶ Emet の例が無い。直すのは説明の文だけである。

直し方は、Haskell の関数の引数に `from…` を、結果に `to…` を足すことである。
例えば、`main = incHs 41` は `main = Haskell.toInt (incHs (Haskell.fromInt 41))` になる。
`adr0103_i4_…` のように Haskell が Emet の関数を import する試験では、Emet の関数の型も Haskell の型で書き直す。

### Emet の標準の関数で変換を書けるか

変換の関数を、Emet の今の標準ライブラリだけで書くことはできない。
Haskell の `Int` と `Char` にはコンストラクタが無いので、Emet は中の値を取り出せない。
文字列では、Emet の標準の関数にも誤りがある。
Haskell を import しない `List.length (String.chars "hello")` のネイティブの実行形式は、`ef0413c` で SIGSEGV（終了コード 139）で止まった。
`src/compiler/mssa.rs` に `String.length` の処理はあるが、`String.chars` の処理は無い。
したがって、`fromString` と `toString` は `String.chars` を使わず、変換の補助関数で直接作る。

## 実装すること

### 型の対応をやめる

Haskell の関数、値、コンストラクタの型は、Haskell の型のまま Emet に見せる。
Emet の型への読み替えと、値の暗黙の変換は、どの型でも行わない。
`lang = "haskell"` の依存と `hs::` の標準ライブラリを、同じに扱う。

import した関数の、一番外側の `->` だけは、Emet の関数の矢印とする。
`area :: Int -> Int -> Int` は、Emet では `hs::Prelude::Int -> hs::Prelude::Int -> hs::Prelude::Int` である。
このため、呼び出しは今と同じく `area w h` と書ける。
引数やフィールドの中にある関数の型は、下の `Fn` になる。

### 型の名前

Haskell の型は、その型を公開するモジュールの名前で修飾して書く。

| Haskell の型 | Emet での名前 |
| --- | --- |
| `Int`、`Integer`、`Double`、`Float`、`Char`、`Bool`、`Ordering` | `hs::Prelude::Int` など |
| `String`、`Maybe a`、`Either a b` | `hs::Prelude::String`、`hs::Prelude::Maybe a`、`hs::Prelude::Either a b` |
| `[a]` | `hs::Prelude::List a` |
| `()` | `hs::Prelude::Unit` |
| `(a, b)`、`(a, b, c)`、… | `hs::Prelude::Tuple2 a b`、`hs::Prelude::Tuple3 a b c`、… |
| `a -> b` | `hs::Prelude::Fn a b` |
| `Text`、`ByteString`、`Map k v` | `hs::Data::Text::Text`、`hs::Data::ByteString::ByteString`、`hs::Data::Map::Map k v` |
| 依存 `h` のモジュール `M` の型 `T` | `h::M::T` |

`List`、`Unit`、`Tuple2` など、`Fn` は、Haskell のソースに名前が無い型のために、Emet が `hs::Prelude` に足す名前である。
Haskell のソースからは見えない。

`hs::` の型の名前は、そのモジュールを import しなくても書ける。
無い名前は、Emet の無い型と同じ `E02102` にする。
Haskell の型の別名は展開する。
したがって、今の mimoid（`993e4b2`）では、`hs::Prelude::Integer` と `hs::Prelude::Int` は同じ型である。
`tett23/mimoid ADR 0175`（`accepted-pending`）を含む版に上げると、`Integer` は独立した型になる。
同じく `tett23/mimoid ADR 0173`（`accepted-pending`）を含む版では、`Word8` などの固定幅の型が `Int` と別の型になる。
再公開された型は、どのモジュールの名前で書いても、同じ型である。

Haskell の型構築子の引数は、Haskell の型に限る。
`hs::Prelude::List Int` は、一方が Emet の型なので、書くと `E03006` になる。
型変数を引数にするときの規則は、「型変数」の節で定める。

長い名前は、利用者が Emet の型別名で短くできる。

```emet
type HsInt = hs::Prelude::Int
```

診断とホバーも、型をこの形で示す。
モジュールの名前には、そのファイルが import したモジュールのうち型を公開するものを使い、無ければ定義したモジュールを使う。

### 変換の関数

Emet の標準ライブラリに、モジュール `std::Haskell` を足す。
このモジュールは、Emet の型と Haskell の型の間の変換の関数だけを持つ。
`from…` は Emet の値から Haskell の値を作り、`to…` は Haskell の値から Emet の値を作る。

次の表では、`hs::Prelude::` を省き、Haskell の型を `Hs.` で示す。

| 関数 | 型 |
| --- | --- |
| `fromInt`、`toInt` | `Int -> Hs.Int`、`Hs.Int -> Int` |
| `fromDouble`、`toDouble` | `Double -> Hs.Double`、`Hs.Double -> Double` |
| `fromFloat`、`toFloat` | `Float -> Hs.Float`、`Hs.Float -> Float` |
| `fromChar`、`toChar` | `Char -> Hs.Char`、`Hs.Char -> Char` |
| `fromBool`、`toBool` | `Bool -> Hs.Bool`、`Hs.Bool -> Bool` |
| `fromOrdering`、`toOrdering` | `Int -> Hs.Ordering`、`Hs.Ordering -> Int` |
| `fromUnit`、`toUnit` | `() -> Hs.Unit`、`Hs.Unit -> ()` |
| `fromString`、`toString` | `String -> Hs.String`、`Hs.String -> String` |
| `fromText`、`toText` | Emet の `Text` と `hs::Data::Text::Text` |
| `fromByteString`、`toByteString` | Emet の `ByteString` と `hs::Data::ByteString::ByteString` |
| `fromList`、`toList` | `List a -> Hs.List a`、`Hs.List a -> List a` |
| `uncons` | `Hs.List a -> Maybe (a, Hs.List a)` |
| `fromMaybe`、`toMaybe` | `Maybe a -> Hs.Maybe a`、`Hs.Maybe a -> Maybe a` |
| `fromEither`、`toEither` | `Either a b -> Hs.Either a b`、`Hs.Either a b -> Either a b` |
| `fromPair`、`toPair` | `(a, b) -> Hs.Tuple2 a b`、`Hs.Tuple2 a b -> (a, b)` |
| `fromTriple`、`toTriple` | `(a, b, c) -> Hs.Tuple3 a b c`、`Hs.Tuple3 a b c -> (a, b, c)` |
| `fromFun`、`toFun` | `(a -> b) -> Hs.Fn a b`、`Hs.Fn a b -> a -> b` |
| `fromFun2`、`toFun2` | `(a -> b -> c) -> Hs.Fn a (Hs.Fn b c)`、`Hs.Fn a (Hs.Fn b c) -> a -> b -> c` |

型変数を持つ関数は、外側の形だけを変える。
要素の型は変えないので、`toList` を `[Int]` に使った結果は `List hs::Prelude::Int` である。
要素も変えるときは、`List.map` を重ねる。
Haskell に渡すときは、`Haskell.fromList (List.map Haskell.fromInt xs)` のように、要素を先に変換する。
受け取るときは、`List.map Haskell.toInt (Haskell.toList ys)` のように、逆の順にする。
表の型変数に入る型は、Haskell の型に限る。

この表は、次のどれかに当たる型だけを含む。

- Emet がコンストラクタで作ることも照合することもできない型。数、`Char`、`Bool`、`()`、リスト、タプル、`Text`、`ByteString`、関数がこれに当たる。
- `Maybe` と `Either`。コンストラクタは使えるが、名前が Emet のものと重なる。
- `Ordering`。Emet の `compare` は `Int` を返すので、比較の結果を受け渡すために要る。

四つ以上の要素を持つタプルを受け渡すには、利用者が Haskell の側に、データ型か入れ子の組に直すラッパーを書く。
`Map` と `Set` は、Haskell の側で `toList` を使ったラッパーを書く。
`Word8` や `Int64` などの固定幅の型にも、変換の関数を用意しない。
Haskell の側に、`fromIntegral` で `Int` に直すラッパーを書く。
変換の関数を足すと、型の数だけ関数が増え、範囲の外の値の扱いも一つずつ決めることになるためである。

三つ以上の引数を取る関数は、一番外側の引数から順に `fromFun` で包み、残りを `fromFun2` で包む。
`f :: A -> B -> C -> D` は、`Haskell.fromFun (\a -> Haskell.fromFun2 (f a))` と渡す。

`Integer` の変換は、`tett23/mimoid ADR 0175` を含む版に上げる変更で、`fromInteger :: Int -> Hs.Integer` と `toInteger :: Hs.Integer -> Int` を足す。
それまでは `fromInt` と `toInt` を使う。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の後は、どちらも値を変えず、範囲の失敗も無い。
その前は、実行形式の Emet の `Int` が 64 ビットなので、`toInteger` は、入らない値で範囲外の失敗になる。

変換は、次の規則に従う。

- `to…` は、引数を最も外側まで評価する。`toMaybe`、`toEither`、`toPair`、`toTriple`、`uncons` は、中の値を評価せずに渡す。
- `toOrdering` は、`LT`、`EQ`、`GT` を `-1`、`0`、`1` にする。`fromOrdering` は、負の数、`0`、正の数を `LT`、`EQ`、`GT` にする。
- `toList` は、リストの終わりまでたどり、要素は評価しない。終わりの無いリストでは終わらない。先頭から順に使うときは `uncons` を使う。
- `toString`、`toText`、`toByteString` は、全体を評価する。
- `fromInt` は、64 ビットに入らない値で、範囲外の失敗（`runtime error 11`）で止まる。止まり方は [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と `tett23/mimoid ADR 0170`（`accepted-pending`）に従う。
- `toChar` と `toString` は、Unicode のスカラー値でない数で止まる。スカラー値でない数は、負の数、`0x10FFFF` より大きい数、サロゲート（`0xD800` から `0xDFFF`）である。Emet の `Char` はスカラー値だけを表すためである。`toString` は全体を評価するので、途中の文字がスカラー値でないときも止まる。止まるのは変換を評価したときで、Haskell が使わない引数の中の変換では止まらない。
- `toText` は、文字を調べず、止まらない。mimoid の `Data.Text.pack` がサロゲートを U+FFFD に置き換えるので、Haskell の `Text` はサロゲートを持たない（mimoid `4cd4380` の `languages/haskell/lib/Data/Text/Internal.hs:39-44`）。`pack` は、負の数と `0x10FFFF` より大きい数を置き換えず、UTF-8 として正しくないバイト列を作る（同じファイルの 40 行目から 49 行目を読んだ判断で、動かしていない）。これは次の段落の `chr` から起こる mimoid の誤りなので、この ADR では扱わない。
- `fromFun` に渡せる関数は、エフェクト行が空のものだけである。

サロゲートのほかの数も Haskell の `Char` に入りうるのは、mimoid の `chr` が範囲を調べないためである（mimoid `4cd4380` の `languages/haskell/lib/Data/Char.hs:63`、`languages/haskell/src/lower.rs:2196`）。
GHC の `chr` は、`-1` と `0x110000` を例外にする。
mimoid の `chr` が GHC に合わせて範囲を調べるようになっても、サロゲートは残るので、この検査は要る。

スカラー値でない数で止まるときは、ネイティブと wasm の実行形式が、次の文面を標準エラー出力に書き、終了コード `70` で終わる。
書式と終了のしかたは、ほかの実行時の失敗と同じである（`tett23/mimoid ADR 0163`）。

```text
mimoid: runtime error 13: character is not a Unicode scalar value
```

範囲は、emet が作る変換の中で調べる。
止めるために、mimoid に組み込み `__invalid_char` と、失敗の値 `13` を足す。
値 `12` までは、`tett23/mimoid ADR 0163`、`0167`、`0170` が使う。
この追加は mimoid の別の ADR で決め、それを含む版に上げてから、`toChar` と `toString` を足す。
木構造の評価器と mSSA VM は Haskell の関数を動かさない（[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md)）ので、スカラー値でない数に出会わない。

`fromDouble`、`toDouble`、`fromFloat`、`toFloat` は、Emet に `Double` と `Float` を足す [ADR 0146](0146-add-float-and-double-types.md) の実装と同時に足す。
Haskell の `Float` が `Double` の別名である間は、`fromFloat` と `toFloat` を足さない。
`Rat` への変換の関数は作らない。

### リテラル、パターン、演算

Emet のリテラルは、いつも Emet の型の値である。
`area 6 7` は型の誤りになり、`area (Haskell.fromInt 6) (Haskell.fromInt 7)` と書く。

パターンのリテラル、`[]`、`:`、タプル、文字列のパターンも、Haskell の値には使えない。
Haskell の値を照合するときは、`to…` か `uncons` の結果を照合する。

Haskell の型には、Emet の型クラスのインスタンスを用意しない。
Haskell の `Int` どうしの計算や比較は、Emet の `Int` に変換してから行うか、Haskell の側で行う。
`List hs::Prelude::Int` のように、Emet の型の中に Haskell の型があるときも、`==` では比べられない。
[ADR 0152](0152-use-instances-in-comparison-operators.md) が、要素のインスタンスの無い比較を `E02114` で拒むためである。

### Haskell のデータ型の使い方

コンストラクタを公開した Haskell のデータ型は、Emet がそのまま作り、照合できる。
フィールドの型は、Haskell の型のままである。

```haskell
module Shape (Point (..), flipP) where
data Point = Point Int Int
flipP :: Point -> Point
flipP (Point x y) = Point y x
```

```emet
import std::Haskell
import h::{Point, flipP}

firstOfFlipped :: Int -> Int -> Int
firstOfFlipped x y = case flipP (Point (Haskell.fromInt x) (Haskell.fromInt y)) of {
  Point a _ -> Haskell.toInt a
}
```

値は、Emet で作っても Haskell で作っても、mimoid が Haskell のコンストラクタに使う表現を持つ。
今の mimoid では、`newtype` も含めて、タグとフィールドを持つ値である。
mimoid が `newtype` を包まない表現に変えるときは、その版に上げる変更で、Emet も `newtype` のコンストラクタを同じ表現で作り、照合する。
境界で作り直さないので、再帰する型も同じ規則で使える。
型引数を変えながら再帰する型と、型構築子を引数に取る型も、同じ規則で使えると推測する。
試作は今の `E03006` の拒否を外していないので、この二つは未確認である。

コンストラクタを公開しない型は、受け取り、保存し、Haskell の関数に渡すことだけができる。
Haskell の標準ライブラリの型にも、同じ規則を当てはめる。
ただし、`Bool` のコンストラクタは Emet に見せない。
`Bool` の値は生の `0` か `1` で、コンストラクタの値ではないためである。

### 共通で動く型

両側で変換せずに使う型は、Haskell のモジュールに、コンストラクタを公開したデータ型として書く。
これを共通の型と呼ぶ。
上の `Point` は共通の型である。
Haskell の関数は変換なしで受け取り、Emet は作ることも照合することもできる。

共通の型のために、新しい構文は足さない。
データ型の宣言は一つで足り、Emet の側に書くものは import だけだからである。

フィールドを持たない `data Color = Red | Green` のような型は、両側とも変換の関数なしで使える。
フィールドを持つ型では、Emet の側が、フィールドの値に変換の関数を使う。

Emet で宣言したデータ型を、Haskell のソースから使うことはできない。
今も、Emet から Haskell に渡るのは関数の型だけで、データ型の宣言は渡らない（`src/haskell_import.rs:1682` の `extract_emet_external_symbols`）。

### ラッパーの書き方

ラッパーは、Haskell の側と Emet の側に書ける。
Haskell の側では、型クラスの制約を具体的な型にし、`std::Haskell` に無い型を表の型に直す。
Emet の側では、変換の関数を呼び、Emet の型だけの関数にする。
Emet のほかのコードは、Emet の側のラッパーだけを使う。

整数の例は次のとおりである。

```haskell
module Area (area) where
area :: Int -> Int -> Int
area w h = w * h
```

```emet
import std::Haskell
import h::{area}

pub rectArea :: Int -> Int -> Int
rectArea w h = Haskell.toInt (area (Haskell.fromInt w) (Haskell.fromInt h))
```

文字列の例は次のとおりである。

```haskell
module Shout (shout) where
import Data.Char (toUpper)
shout :: String -> String
shout s = map toUpper s ++ "!"
```

```emet
import std::Haskell
import h::{shout}

pub shoutText :: String -> String
shoutText s = Haskell.toString (shout (Haskell.fromString s))
```

リストの例は次のとおりである。
`sort` は `Ord` の制約を持つので、Haskell の側で `Int` に決める。

```haskell
module SortInts (sortInts) where
import Data.List (sort)
sortInts :: [Int] -> [Int]
sortInts = sort
```

```emet
import std::Haskell
import std::List
import h::{sortInts}

pub sorted :: List Int -> List Int
sorted xs =
  List.map Haskell.toInt (Haskell.toList (sortInts (Haskell.fromList (List.map Haskell.fromInt xs))))
```

### Haskell から Emet の関数を使う

Haskell のモジュールが import する Emet の関数にも、同じ規則を当てはめる。
関数の引数と結果の型は、Haskell の型か型変数に限る。

```emet
import std::Haskell

pub double :: hs::Prelude::Int -> hs::Prelude::Int
double n = Haskell.fromInt (Haskell.toInt n * 2)
```

この関数は、Haskell からは `double :: Int -> Int` に見える。
`Int -> Int` の Emet の関数を Haskell のモジュールが import すると、`E03006` で拒む。
Haskell が import しない関数は、どんな型でも拒まない。

今の `emet_type_expr_to_hs_ty`（`src/haskell_import.rs:2464`）は、`Nat` を `Int` に、`Rat` を `Double` に読み替え、`hs::Prelude::Int` を読めない。
この読み替えをやめ、「型の名前」の表を逆に引く。

### 型変数

Haskell の関数の型変数に入る型は、Haskell の型に限る。
`length' :: [a] -> Int` の `a` には、`hs::Prelude::Int` は入るが、Emet の `Int` や `List Int` は入らない。
Haskell のコンストラクタと、`std::Haskell` の関数の型変数にも、同じ規則を当てはめる。

Emet の関数の型変数のうち、Haskell の型構築子の引数に現れるものは、Haskell の型を表す。
次の関数の `a` は、`hs::Prelude::List a` に現れるので、Haskell の型である。

```emet
mapHs :: (a -> b) -> hs::Prelude::List a -> List b
mapHs f xs = List.map f (Haskell.toList xs)
```

この規則は、次の三つで働く。

- 関数の中では、この型変数を、Haskell の関数の型変数に入れてよい。
- 関数を呼ぶ側では、この型変数に入る型を、Haskell の型に限る。`mapHs` の `a` に `Int` を入れると `E03006` になる。`b` には、どの型も入る。
- 署名の無い関数では、推論した型から同じく決める。

Emet のデータ型の引数も、フィールドの型でこの位置に現れるなら、Haskell の型を表す。
`data W a = W (hs::Prelude::List a)` の `a` がこれに当たり、`W Int` は `E03006` になる。
再帰する型では、これ以上増えなくなるまで繰り返して求める。

型クラスのメソッドの型変数は、クラスの宣言に書いた型で判定する。
このため、`hs::Prelude::List` を `Functor` のインスタンスにすることはできない。
`fmap` の `b` は、クラスの宣言では Haskell の型に限られず、`Haskell.fromList` の型変数に入れられないためである。

署名でこの位置に現れない型変数を、Haskell の関数の型変数に入れることは拒む。
`wrap :: a -> a` の中で Haskell の `idH :: a -> a` を呼ぶと、呼び出し元が Emet の型を入れうるためである。

ほかの型変数には、Haskell の型も Emet の型も入る。
`List hs::Prelude::Int` や `Maybe hs::Data::Text::Text` は書けるし、`List.map` に渡せる。

### 型クラスの制約を持つ関数

型クラスの制約を持つ Haskell の関数は、Emet から参照すると `E03006` で拒む。
この拒否は [ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) から引き継ぐ。
回避の方法は、具体的な型のラッパーを Haskell の側に書くことである。

呼び出しを許すことは、別の ADR で決める。
Haskell の型だけを渡すなら、使うインスタンスは型から一つに決まるので、取り下げた ADR 0143 の案より小さい設計になる見込みである。
しかし、辞書を作るには `tett23/mimoid ADR 0180` の仕組みが要り、この ADR の変更とは独立に実装できる。

### 評価

[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) の規則のうち、評価の時点を決めるものは残す。

- Haskell の関数の呼び出しを Emet が評価すると、結果を最も外側のコンストラクタまで評価し、フィールドはサンク（評価を後回しにした値）のままにする。
- 名前で呼び出す Haskell の関数の引数は、Haskell が使うときに評価する。エフェクトを起こしうる式は先に評価する。
- サンクは、[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) の「Emet が値を要求する箇所」の表の場所で、最も外側まで評価する。Haskell の型の値を、Emet の関数の引数や、Emet のコンストラクタのフィールドに置くと、そこで最も外側まで評価する。
- Emet が Haskell のコンストラクタで値を作るときは、Haskell と同じく、フィールドの式を後回しにし、正格と宣言されたフィールドだけを、値を作るときに評価する。エフェクトを起こしうる式は先に評価する。
- Haskell が Emet の関数を呼ぶと、`lazy` と宣言していない引数を、本体の前に最も外側まで評価する。

変換の関数の呼び出しは、Emet の関数の呼び出しと同じく、その場で評価する。
ただし、`konst 7 (Haskell.fromInt n)` のように Haskell の関数の引数に書いた変換は、二つ目の規則により、Haskell が使うときに動く。

変換を遅らせるための規則は要らなくなる。

- フィールドの変換をサンクの中で行う規則。
- 往復のたびに変換のサンクが重なることの説明と、それを避ける方法。
- `ByteString` と `Text` の中身を要求の時に変換する規則。
- `ByteString.pack` などの前に、Haskell から来たリストの全てのセルを評価する規則。Haskell のリストから `List Int` を作るには要素ごとに `toInt` が要り、その時に全てのセルと要素が評価される。

### 診断

型の取り違えは、今の `E02101` で知らせ、変換の関数を示す help を足す。
新しい番号は足さない。

```text
error[E02101]: type mismatch: expected `hs::Prelude::Int`, found `Nat`
help: Haskell types are distinct from Emet types; convert with `Haskell.fromInt` from `std::Haskell`
```

help は、期待した型と見つかった型の外側の組から選ぶ。

| 組 | help が示すもの |
| --- | --- |
| 「変換の関数」の表の組。`Nat` は `Int` とみなす | その関数 |
| Haskell の `List` と Emet の `List` で、要素の型も違う | `Haskell.fromList` と `List.map` |
| 一方が Haskell の型で、表に無い組 | `write a wrapper in the Haskell module` |

算術の `E02101` と、インスタンスが無いときの `E02114` にも、被演算子が Haskell の型か、Haskell の型を要素に持つ型なら、同じ形の help を足す。

次の四つは `E03006` で知らせる。

| 誤り | メッセージの理由と help |
| --- | --- |
| Haskell の型に限る型変数に Emet の型が入る | ``type variable `a` of `h::length'` is `Int`, which is not a Haskell type``。help は変換の関数 |
| 同じ型変数に、Haskell の型に限られない型変数が入る | ``type variable `a` of `h::idH` is the type variable `b`, which may be an Emet type``。help は `use a concrete Haskell type` |
| Haskell の型構築子の引数に Emet の型を書く | ``argument `Int` of `hs::Prelude::List` is not a Haskell type``。help は、対応する Haskell の型の名前 |
| Haskell が import した Emet の関数の型に Emet の型がある | ``Emet function `Main.double` uses the Emet type `Int` ``。help は `write its type with hs::Prelude::Int and convert inside with std::Haskell` |

最後の誤りは、Haskell の import の位置に出し、Emet の関数の宣言の位置を添える。
同じ式に `E02101` を出したときは、その式の型変数の `E03006` を出さない。

### 前の決定との関係

この ADR は、次の決定を置き換える。

| ADR | 置き換える部分 | 残す部分 |
| --- | --- | --- |
| [ADR 0103](0103-import-haskell-modules-via-mimoid.md) | 「実装すること」3 の、型を自動で変換して登録する点と、型クラスの制約を持つ関数を呼べる点。4 の、値の変換を隠す点 | 型を手で書かずに import できる点。サンクを型に出さない点。1、2、5 |
| [ADR 0110](0110-haskell-import-bytestring-text-boundary.md) | `ByteString` と `Text` を境界で自動で変換する点 | 変換の計算。`from…` と `to…` の中身に使う |
| [ADR 0112](0112-haskell-stdlib-namespace.md) | 4 の、`HsBoundaryTy` への対応を根拠に型を共有する点 | `hs::` の名前。同じ Haskell の型を同じ型とする点。`Text` と `ByteString` も含めて成り立つようになる |
| [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) | 既知の境界の型に対応するかを、拒む条件に使う点 | 非ボックス化型、`Any`、`IO`、`ST` などの拒否。参照した時だけ `E03006` を出す点 |
| [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) | なし | 全て。試験の Emet の側に、`Int` と `Text` の変換を足す |
| [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) | なし | 全て |
| [ADR 0141](0141-convert-or-reject-haskell-boundary-types.md)（PR 203） | 全体 | 型の定義を修飾名の完全一致で探す点と、型クラスの制約の拒否は、この ADR に書き直した |
| [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) | 「評価」の節の、要らなくなる規則。[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) の変換するデータ型に当てはめる点は、全ての Haskell の型に当てはめる。期待の表の例は、変換の関数を使う形で試験にする | 評価の時点の規則。不変条件 I1 から I7 |
| [ADR 0146](0146-add-float-and-double-types.md) | 「Haskell の境界」の、`Double` と `Float` を対応させる点 | `Rat` への対応をやめる点。値を同じ表現のまま渡す点は、`fromDouble` などの中身になる |

ADR 0143 は、指示者が取り下げたので、コミットしない。

提案中の次の ADR は、コミットする前に本文を直す。

| ADR | 直す部分 |
| --- | --- |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 「Haskell との境界」。変換の表は `fromInt` と `toInt` の中身になる。型変数に入る `Int` の変換と、固定幅の型だけを拒む規則は要らない。I4 から I6 は変換の関数の性質として書き直し、I15 は消す |
| [ADR 0147](0147-compare-structured-values-natively.md) | 「遅延した値と Haskell の値」の、変換の後の形で比べる点。Haskell の型の値は `==` で比べられない |
| [ADR 0148](0148-lower-bool-patterns-to-conditions.md) | Haskell の `Bool` を受け渡す例。`toBool` と `fromBool` を使う形にする |
| [ADR 0151](0151-check-unexported-haskell-constructors.md)（提案中） | 値を包む残りのコンストラクタと、型変数の検査は要らない。公開していないコンストラクタを網羅性の検査で知らせる部分だけが残る |

ほかの Haskell の import の ADR（[ADR 0108](0108-sync-mimoid-and-peg-hs-head.md)、[ADR 0109](0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)、[ADR 0113](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)、[ADR 0114](0114-native-lowering-for-bytestring-and-text.md)、[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0121](0121-mimoid-scanl-overloaded-strings-patterns-and-hs-diag.md) から [ADR 0133](0133-mimoid-thunk-yield-strictlen-sync.md)）は変えない。
構文の許可、標準ライブラリの追加、mimoid の更新を決めるもので、型の対応を決めていない。
[ADR 0145](0145-resolve-project-modules-in-emet-test.md) の `E08007` は、`std::Haskell` の関数にも出す。

採択するときは、置き換えた ADR のステータスに記録する。
[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) は main に無いので、その文書だけを、この ADR と同じ PR の先のコミットで足してから、置き換えを記録する。
[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) などが、[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) にリンクしているためである。

### PR 203 の実装の扱い

PR 203 は、マージしない。
暗黙の変換を実装したもので、「文脈」に引いた指示者の方針に反するためである。
PR 203 の差分は、`src` の 4 ファイルと試験を含む。
この ADR の実装は main から始め、そこから次を移す。

| 移すもの | 使い方 |
| --- | --- |
| `lookup_data` の、修飾名の完全一致 | そのまま |
| `HaskellIneligible` の理由と help、参照した時だけ拒む仕組み | そのまま |
| 型クラスの制約を持つ関数の拒否（`src/haskell_import.rs:3167`） | そのまま |
| 参照ごとに型変数に入る型を集める仕組み（`HaskellRef`、`HaskellRefSite`、`resolve_haskell_refs`） | 条件を「型変数」の節の規則に変え、Emet の関数とコンストラクタの参照も集める |
| `tests/adr0141.rs` の、名前の衝突、再帰する型、正格なフィールド、深い木、長いリスト、参照しない関数の試験 | 変換の関数を使う形に直し、`adr0153_…` に名前を変える |

次は捨てる。

- 型引数ごとの変換の補助関数（`ensure_data_conv`、`HsBoundaryTy::Param`）。
- 中を見ない型の型変数の検査（`OpaqueUses`、`opaque_vars`、`has_shared_haskell_form`）。
- 直接書いた呼び出しだけを変換しない処理（`emit_hs_ret_only_wrapper`、`is_direct_haskell_app`、`haskell_transparent_data`）。
- 型構築子の引数と、型引数を変えながら再帰する型の拒否。

## 実装しないこと

- 型クラスの制約を持つ関数の呼び出し。別の ADR で決める。
- Emet で宣言したデータ型を、Haskell のソースから使うこと。
- 要素まで一度に変換する、型クラスを使った変換の関数。
- リテラルとパターンを、期待する型が Haskell の型のときに Haskell の値とみなすこと。
- 変換やラッパーを自動で書く機能。
- `IO` の関数の呼び出し。[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) の拒否を保つ。
- 古い書き方を残す移行の期間。

## 型とデータ構造

Haskell の型は、型検査器の `Ty::Con` に、定義したモジュールで修飾した名前で持つ。
`Int` は `Ty::Con("Prelude.Int")`、`[a]` は `Ty::App(Ty::Con("Prelude.List"), a)` である。
型の環境は、Emet のデータ型ごとに、Haskell の型を表す引数の番号も持つ。
関数の、Haskell の型を表す型変数は、型から求められるので、`Scheme` には持たない。
検査は、参照ごとに記録した型変数の型を、推論が終わった後に調べる。

Emet の型の名前と区別するために、Haskell の型の名前の集合を型の環境に持ち、「Haskell の型か」の判定に使う。

`HsBoundaryTy` は、変換の関数を作る場所だけに残る。
`HaskellExportBridge` から `param_tys`、`ret_ty`、`ret_wrapper_symbol` を除く。

`std::Haskell` の型は `stdlib/Haskell.emet` に書く。
本体は、mCore への変換が、型引数に依らない一つの補助関数として作る。

## 不変条件

- I1: Haskell の関数、コンストラクタ、変換の関数の型に従わない引数を渡すプログラムを、`emet check` が拒む。Emet の型の値は、変換の関数を通らずに Haskell に渡らない。
- I2: `to…` を `from…` の結果に使うと、元の値と同じ値になる。型変数を持つ関数では、要素が Haskell の型の値について成り立つ。`fromInt` が止まる値と、関数を除く。Emet の `Char` はスカラー値だけを持つので、`fromChar` と `fromString` の結果で止まることは無い。`toOrdering (fromOrdering n)` は、`n` の符号になる。
- I3: 共通の型の値は、Emet で作っても Haskell で作っても、両側の照合で同じコンストラクタと同じフィールドの値になる。
- I4: `hs::M::T` と、Haskell の関数の型に現れる `M.T` は、import の有無と、`lang = "haskell"` の依存か `hs::` の標準ライブラリかに依らず、同じ型である。
- I5: Haskell の型の名前を書いて、その型が無ければ、`emet check` が `E02102` を返す。
- I6: Haskell の型と Emet の型を取り違えた `E02101` と、被演算子に Haskell の型がある `E02114` の診断は、「診断」の表のとおりの help を持つ。
- I7: 「型変数」の節が Haskell の型に限る型変数と、Haskell の型構築子の引数に、Haskell の型でない型が入れば、`emet check` が `E03006` で拒む。
- I8: Haskell のモジュールが import した Emet の関数の型に Emet の型があれば、`emet check` が `E03006` で拒む。import しなければ拒まない。
- I9: 変換の関数と、Emet が書いた Haskell のコンストラクタの適用は、「変換の関数」と「評価」の節が定める範囲だけを評価する。止まる変換は、評価したときにだけ、その節が定める文面と終了コードで止まる。
- I10: Haskell のモジュールの中だけの計算の結果は、この ADR の前と同じである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `rectArea 6 7`（「ラッパーの書き方」の例） | `42` | I1 |
| `area 6 7` | `E02101`、help に `Haskell.fromInt` | I1, I6 |
| `Int` を期待する場所に `area` の結果を置く | `E02101`、help に `Haskell.toInt` | I1, I6 |
| `sortInts [2, 1]` | `E02101`、help に `Haskell.fromList` と `List.map` | I1, I6 |
| Haskell の `Int` どうしの `+` | `E02101`、help に `Haskell.toInt` | I6 |
| `Haskell.toInt (Haskell.fromInt n)`、`n` は `0`、`-1`、`2^63 - 1`、`-2^63` | `n` | I2 |
| `Haskell.fromInt n`、`n` は `2^63`、`-2^63 - 1`（[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の後） | 範囲外の失敗で停止 | I2 |
| 空、1 文字、U+10FFFF を含む文字列を往復させる | 同じ文字列 | I2 |
| Haskell の `'\xD800'` と `'\xDFFF'` に `toChar` を使う | 終了コード `70`、標準エラー出力に `character is not a Unicode scalar value` | I9 |
| Haskell の `chr (-1)` と `chr 0x110000` に `toChar` を使う | 同じ文面と終了コードで停止 | I9 |
| Haskell の `'\0'`、`'\xD7FF'`、`'\xE000'`、`'\x10FFFF'` に `toChar` を使う | 同じ番号の文字 | I9 |
| Haskell の `"a\xD800"`、`['a', chr (-1)]`、`['a', chr 0x110000]` に `toString` を使う | 同じ文面と終了コードで停止 | I9 |
| Haskell の `konst :: Int -> Char -> Int` に、`Haskell.fromChar (Haskell.toChar c)` を使わない引数として渡す。`c` は `'\xD800'` | 1 番目の引数の値 | I9 |
| Haskell の `pack "a\xD800"` に `toText` を使う | `"a\u{FFFD}"` | I9 |
| `Haskell.toOrdering` を `LT`、`EQ`、`GT` に、`fromOrdering` を `-5`、`0`、`5` に使う | `-1`、`0`、`1` と、`LT`、`EQ`、`GT` | I2 |
| 空、1 個、100 万個の `List Int` を、要素を先に変換して渡し、逆の順で戻す | 同じリスト | I2 |
| `Nothing`、`Just 0`、`Left 1`、`Right 'a'`、`(1, 'a')` を、同じ順で往復させる | 同じ値 | I2 |
| 空と 1 バイトの `ByteString`、空と日本語の `Text` を往復させる | 同じ値 | I2 |
| `flipP (Point 3 4)` を Emet で照合する | `4` と `3` | I3 |
| 正格なフィールドを持つ型を、Emet と Haskell で作り、両側で合計する | 同じ値 | I3 |
| 深さ 10 万の、右に偏った木を受け取り数える | `100000` | I3 |
| `data Nest a = E \| N a (Nest [a])` の値を受け取り照合する | 期待した値 | I3 |
| 別の二つのモジュールの、同じ名前の違うデータ型を使う | それぞれ期待した値 | I3 |
| `hs::Data::Map::singleton` の結果を、依存 `h` の `Map Int Int -> Int` に渡す | 期待した値 | I4 |
| `hs::Data::Text` の `pack` の結果を、依存 `h` の `Text -> Int` に渡す | 期待した値 | I4 |
| `import hs::Prelude` の無いモジュールで `hs::Prelude::Int` を使う | 検査に成功 | I4 |
| `f :: hs::Prelude::Bogus -> Int` | `E02102` | I5 |
| `length' :: [a] -> Int` を `hs::Prelude::List hs::Prelude::Int` に使う | 期待した値 | I7 |
| `Haskell.fromList [1, 2]` | `E03006`、help に `Haskell.fromInt` | I7 |
| Emet の `g :: hs::Prelude::List a -> hs::Prelude::Int` の中で `length'` を使う | 検査に成功し、期待した値 | I7 |
| `mapHs Haskell.toInt` を、Haskell の `[1, 2]` に使う | `[1, 2]` | I7 |
| Emet の `g :: List a -> hs::Prelude::Int` の中で `Haskell.fromList` を使う | `E03006` | I7 |
| `f :: hs::Prelude::List Int -> Int` と書く | `E03006` | I7 |
| `data W a = W (hs::Prelude::List a)` の `W Int` を書く | `E03006` | I7 |
| `[Haskell.fromInt 1] == [Haskell.fromInt 1]`（[ADR 0152](0152-use-instances-in-comparison-operators.md) の後） | `E02114` | I6 |
| `List.map` で `List hs::Prelude::Int` を処理する | 期待した値 | I1 |
| Haskell が `double :: hs::Prelude::Int -> hs::Prelude::Int` を使う | 期待した値 | I8 |
| Haskell が `Int -> Int` の Emet の関数を import する | `E03006` | I8 |
| 同じ関数を公開するが、Haskell が import しない | 検査に成功 | I8 |
| 終わりの無いリストに `uncons` を 3 回使う | 先頭の 3 要素 | I9 |
| Haskell の `(1, error "boom")` に `toPair` を使い、1 番目だけを使う | `1` | I9 |
| Haskell の `[error "boom", 1]` に `toList` を使い、長さを求める | `2` | I9 |
| `konst 7 (Haskell.fromInt (2^63))`（[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の後） | `7` | I9 |
| `case Point (Haskell.fromInt 1) (Haskell.fromInt (2^63)) of { Point a _ -> Haskell.toInt a }`（[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の後） | `1` | I9 |
| 同じ式で、`Point` の 2 番目のフィールドを正格と宣言する（[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の後） | 範囲外の失敗で停止 | I9 |
| 型クラスの制約を持つ `same` を import する | `E03006`、help に具体的な型のラッパー | I1 |

## 受けいれ条件

- A1: `tests/adr0153.rs` が I1 から I9 を、aarch64-apple-darwin のネイティブと wasm32-wasip1 で確かめる。
- A2: 「今のプログラムへの影響」に挙げた既存の試験を、変換の関数を使う形に直し、期待する値を変えずに通す。
- A3: I10 は、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の peg-hs の試験で確かめる。Haskell のソースは変えない。
- A4: `docs/specifications.md` と README の Haskell の節を、この ADR に合わせて直す。「ラッパーの書き方」の三つの例を載せ、その例を試験で動かす。

## テスト設計

`tests/adr0153.rs` に次の試験を置く。

- `adr0153_i1_emet_values_do_not_reach_haskell_unconverted`
- `adr0153_i2_conversions_round_trip`
- `adr0153_i3_shared_data_types_match_on_both_sides`
- `adr0153_i4_haskell_type_names_are_one_type`
- `adr0153_i5_unknown_haskell_type_is_rejected`
- `adr0153_i6_type_mismatch_names_the_conversion`
- `adr0153_i7_haskell_type_variables_take_haskell_types`
- `adr0153_i8_exported_emet_functions_use_haskell_types`
- `adr0153_i9_conversions_evaluate_only_what_they_need`
- `adr0153_a4_documented_wrappers_run`

`adr0112_i2_…` のうち `import` の仕方で `ByteString` の型が変わることに頼る部分は、I4 の試験に置き換える。

## 実装の順序

[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) と、この ADR を、同じ PR で実装する。
変換をやめると、共通の型のフィールドは必ずサンクでありうるので、要求する場所で評価する規則が同時に要る。
トップレベルの値を一度だけ評価する `tett23/mimoid ADR 0162` の部分は、後でもよい。

[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と [ADR 0146](0146-add-float-and-double-types.md) との順序は問わない。
後から実装する側が、`fromInt` と `toInt` の中身か、`fromDouble` などを合わせる。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の前は、実行形式の `Int` は 64 ビットなので、`fromInt` は止まらない。

移行の期間は置かない。
直すのは emet のリポジトリの試験だけで、取り違えは全て `emet check` が見つけるためである。

## トレードオフ

利用者の書く量は増える。
今は `sortInts xs` で済む式に、四つの変換が要る。
しかし、書く場所はラッパー一つに集まり、値の形が変わる場所と費用がソースに見える。

三つの案を比べた。

| 案 | 利用者が書く量 | 誤りの見つけやすさ | 実装の大きさ |
| --- | --- | --- | --- |
| 型ごとの変換の関数（この ADR） | 要素のある型では `List.map` も書く | 型の誤りとして検査で止まり、直し方を一つ示せる | 変換の関数の表と、型変数の検査 |
| 型クラスを使う一組の関数 `toHaskell` と `fromHaskell` | 入れ子の型でも一回で済む | 結果の型が決まらない式で、曖昧な型の診断になる | Emet と Haskell の型の組に対するクラスと、その解決が要る |
| 期待する型が Haskell の型なら、リテラルとパターンを Haskell の値とみなす | 定数と照合では最も少ない | どちらの `[]` かが、式の形から分からない | リテラル、パターン、網羅性の検査、mCore への変換を変える |

最初の案を採る。
指示者の方針に最も直接に従い、後の二つは、この案の上に後から足せるためである。

`List` や `Maybe` だけを両側で同じ表現にし、変換をなくす案は採らない。
要素の型が違えば結局変換が要り、「Haskell の型しか渡せない」という方針に例外を作る。

Haskell の関数の型変数に Emet の型を許す案も採らない。
変換が無くなるので、値の形の誤りは起きないと推測する。
しかし、`Map` の中に Emet の値が入り、方針に反する。
この制限があっても、`mapHs` のように、型に Haskell の型構築子が現れる多相なラッパーは書ける。
書けないのは、`wrap :: a -> a` のように、型変数が Haskell の型であることを型から読み取れないものである。
その代わりに、型検査は、Haskell の関数だけでなく、この型変数を持つ Emet の関数とコンストラクタの参照も調べる。

`toChar` と `toString` は、スカラー値でない数で止まる。
サロゲートで止めることは、指示者が 2026-12-22 に決めた。
負の数と `0x10FFFF` より大きい数にも、同じ理由で同じ規則を当てはめる。
64 ビットに入らない整数で `fromInt` が止まるのと同じく、値を黙って変えないためである。

止まることで失うものが二つある。
一つは、Haskell の `Data.Text.pack` と動きが違うことである。`pack` はサロゲートを U+FFFD に置き換える。
もう一つは、スカラー値でない数を含む文字列を渡すと、プログラム全体が止まりうることである。
止めたくない利用者は、Haskell の側に、`ord` で調べるラッパーか、`Data.Text.pack` を通して `Text` を返すラッパーを書く。

止める方法は、mimoid を変えない形も調べたが、採らない。

| 方法 | 文面 | mimoid の変更 |
| --- | --- | --- |
| 組み込み `__invalid_char` を足す（この ADR） | `runtime error 13: character is not a Unicode scalar value` | 要る |
| Haskell の `error` と同じ `Throw` | `runtime error 9: uncaught exception`。文字の誤りと分からない。Haskell の `catch` で捕まえられる | 要らない。`tett23/mimoid ADR 0167` を含む版に上げる |
| `assume` の失敗の `__assume_fail` | `runtime error 8: assumption failed`。文字の誤りと分からない | 要らない。`tett23/mimoid ADR 0163` を含む版に上げる |

[ADR 0146](0146-add-float-and-double-types.md) の実装までは、Haskell の `Double` を Emet の値に変換できない。
今は `Rat` に読み替えているので、この間は使える範囲が狭くなる。
Haskell の側で、整数か文字列に直すラッパーを書けば渡せる。

リストの変換は、要素の変換と外側の変換で、リストを二度たどる。
費用が問題になる利用者は、共通の型のまま値を持つか、処理を Haskell の側に寄せる。

`hs::Prelude::List`、`Tuple2`、`Fn` などは、Haskell の `Prelude` に無い名前である。
将来の `Prelude` が同じ名前を足すと衝突する。
そのときは、Haskell の側の型を優先するかを決め直す。

## 参考文献

- [ADR 0103](0103-import-haskell-modules-via-mimoid.md)、[ADR 0112](0112-haskell-stdlib-namespace.md)、[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md)
- `tett23/emet` の PR 203。<https://github.com/tett23/emet/pull/203>
- Haskell 2010 Language Report, 6.1 Standard Haskell Types. <https://www.haskell.org/onlinereport/haskell2010/haskellch6.html>
