# ADR 0147: ネイティブと wasm の比較を、型ごとの比較関数で計算する

Status: superseded-pending {"changes":[{"part":"比較の意味、演算子とメソッド、型ごとの比較関数、実装しないこと、不変条件の表","by":["docs/adr/0152-use-instances-in-comparison-operators.md"],"kind":"replace","note":"演算子と要素の比較に Eq と Ord のインスタンスを使い、関数の比較を検査で拒む"},{"part":"比べられない型","by":["docs/adr/0154-pass-dictionaries-for-growing-types.md"],"kind":"replace","note":"一つの比較から 256 種類を超える型の関数が要る型も、E09008 にせずに動かす"},{"part":"比べられない型、実装しないこと","by":["docs/adr/0157-run-standard-functions-on-every-backend.md"],"kind":"replace","note":"`Map`、`Set`、`IntMap`、`IntSet`、`Seq` を比べられる型にする。`Array` は変えない"}],"depends":["docs/adr/0144-lower-int-and-nat-to-exact-integers.md"]}

## 文脈

木構造の評価器の `==`、`<`、`compare` は、値の中身を先頭から順に比べる。
ネイティブと wasm では、この比較が、値を指すアドレスか、内部の表現のままの比較になる。
そのため、`[1, 2] == [1, 2]` は、ネイティブで偽になる。
検査もビルドも成功するので、利用者は誤りに気づけない。

[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)（`accepted-pending`）は、局所の定義の優先、ガードの外れ、リストの `Foldable`、実装の無い組み込みの拒否を直す。
比較の演算は直さない。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)（提案中）は、数、`Char`、`Bool`、`()` の比較を型で選ぶが、ほかの型は「今と同じ」とする。
[ADR 0146](0146-add-float-and-double-types.md)は、浮動小数点数を含む構造の比較を、この誤りのために `E09015` で拒む。

この ADR は、残る型の比較を、評価器と同じ結果にすることを決める。
あわせて、評価器と mSSA VM の比較で見つけた誤りを直す。

## 調査した事項

調査は 2026-12-22 に、main（`4d3ab5a`）のコードで行った。
行番号は、この版のものである。
ネイティブと wasm は、emet `e8d33d3`（mimoid `d05d60e8` を固定）のリリースビルドで作り、aarch64-apple-darwin と wasmtime 50.0.1 で動かした。
評価器と mSSA VM は、`54b5612` のライブラリの `compile_and_eval` と `compile_and_run_compiled` で動かした。

### 結果

次の表は、`? 1 : 0` で数にした比較の結果である。

| 式 | 評価器 | ネイティブ | wasm |
| --- | --- | --- | --- |
| `[1, 2] == [1, 2]` | `1` | `0` | `0` |
| `same ("a" ++ "b") ("a" ++ "b")`（`same x y = x == y`、引数は `String`） | `1` | `0` | `0` |
| `(1, 2) == (1, 2)` | `1` | `0` | `0` |
| `P 1 2 == P 1 2`（`deriving (Eq, Ord)`） | `1` | `0` | `0` |
| `Red == Red`（`Red \| Green \| Blue`、`deriving (Eq, Ord)`） | `1` | `0` | `0` |
| `Red < Blue` | `1` | `1` | `1` |
| `has [3] [[1], [3]]`（`Eq a =>` の制約を持つ、リストの探索） | `1` | `0` | `0` |
| `has 3 [1, 2, 3]` | `1` | `1` | `1` |
| `compare 7 4 > 0` | `1` | `0` | `0` |
| `lt "a" "b"`、`lt "b" "a"`（`lt x y = x < y`、引数は `String`） | `1`、`0` | `1`、`0` | `1`、`0` |

`Red < Blue` と `String` の `lt` は、正しい値になった。
しかし、下の原因のとおり、比べているのは値の中身ではない。
値が置かれた順に合っただけだと推測する。

評価器と mSSA VM で、リスト、文字列、組、`Maybe`、データ型、レコードのデータ型、入れ子の値の `==`、`/=`、大小の比較を計算し、二つの結果が同じになることを確かめた。
ただし、mSSA VM は、`compare` と `eq` を呼ぶプログラムを `undefined function`（`E02102`）で止めた。
`max` も、同じエラーになった。

関数の値の比較は、評価器では `values are not comparable`（`E02101`）になった。
mSSA VM では、同じ関数どうしが `True` になった。

`compare x y = 1` と書いた `Ord` のインスタンスを持つ型 `Red | Green` では、評価器の `max Red Green` は `Green` になった。
`eq a c = True` と書いた `Eq` のインスタンスを持つ型では、評価器の `Red == Green` は偽、`eq Red Green` は真になった。
評価器の演算子と `max` は、利用者のインスタンスを使わず、値の構造で比べる。

### 評価器の比較の誤り

評価器の比較にも、直すべき点があった。
次の結果は、main から作った `emet` の `emet test` と `emet repl` で得た。

| 式 | 評価器の結果 | 正しい結果 |
| --- | --- | --- |
| `[lazy 1] == [1]` | `E02101: values are not comparable` | 真 |
| `(2, lazy 1) == (2, 1)` | `E02101: values are not comparable` | 真 |
| `(1 : lazy [2]) == [1, 2]` | 真 | 真 |
| モジュール `a` の `Red \| Green` の `Red < Green`。`a` だけを取り込む | 真 | 真 |
| 同じ式。`Green \| Red` を持つモジュール `b` も取り込む | 偽 | 真 |
| 同じく `b` も取り込んだときの、`a` の `compare Red Green` | `1` | `-1` |
| 左の枝だけに深さ 2000 の木を、同じ形の木と `==` で比べる | 真 | 真 |
| 左の枝だけに深さ 10000 の木を、同じ形の木と `==` で比べる | スタックを使い切って異常終了 | 真 |

- 比較の関数は、サンクを評価しない（`src/eval.rs:18269-18446`）。演算子の両辺は、最も外側だけを先に評価する。
- 構築子の順の表 `ctor_order` は、モジュールと型の名前を持たず、構築子の名前だけを鍵にする（`src/eval.rs:1134,1475,1726,2024`、`src/compiler/mssa.rs:1292-1296`）。二つの型が同じ名前の構築子を持つと、後から登録した型の順が、もう一方の型にも使われる。
- mSSA VM の比較は、`Down` を逆の順にしない（`src/compiler/mssa.rs:2410-2436`）。評価器は逆にする。これはコードを読んだ結果で、動かしていない。

### 原因

1. **演算子が型を見ない。** `src/compiler/mcore.rs:3331-3370` は、`ByteString` と `Text` のほかの比較を、型の情報の無い `Prim` にする。`src/compiler/mcore_ir.rs:2016-2093` の `lower_prim` は、これを mimoid の生の値の比較にする。文字列の比較 `StrEq` を選ぶのは、`==` と `/=` の片側が、文字列のリテラルか、リテラルを含む連結のときだけである（同 2018-2019 行）。変数どうしの文字列と、文字列の大小の比較は、いつも生の値で比べる。
2. **メソッドに実装が無い。** `src/compiler/mcore.rs:3798-3814` は、`compare` を `<型の名前>.__compare` の呼び出しにする。`src/compiler/mcore_ir.rs:55-62` に定義があるのは、`ByteString` と `Text` だけである。型の名前を選ぶ `concretize`（`src/typesys.rs:1576-1593`）も、`Ord` ではこの二つしか返さない。ほかの型は、実装の無い組み込みの呼び出しになり、mimoid が `0` を返す。[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の後は、誤った値の代わりに、ビルドのエラーになる。
3. **比較の型が残らない。** 型検査器は、比較する型が `Con` か `App` のときだけ制約を作る（`src/typesys.rs:10838`）。リスト、組、関数の型は記録されない。

評価器の比較は、`src/eval.rs:18269-18446` の `compare_vals` が行う。
データ型は、構築子を宣言した順で比べ、同じ構築子ならフィールドを先頭から比べる。
`Down` は、二つの引数の中の値を入れ替えて比べ、順を逆にする。
結果は `Ordering` の一つの値なので、浮動小数点数の NaN のように、等しくも小さくも大きくもない値を表せない。
要素の比較に、利用者のインスタンスは使わない。

## 実装すること

### 比較の意味

ネイティブ、wasm、mSSA VM の比較は、評価器の比較と同じ結果にする。

| 型 | `==` | 順序 |
| --- | --- | --- |
| `Int`、`Nat`、固定幅の整数 | [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の比較 | 同じ |
| `Float`、`Double` | [ADR 0146](0146-add-float-and-double-types.md) の比較 | 同じ |
| `Char`、`Bool` | 生の値の比較 | 生の値の比較 |
| `()` | 真 | 等しい |
| `String`、`Text`、`Symbol` | UTF-8 のバイト列の一致 | UTF-8 のバイト列の辞書順 |
| `Bytes`、`ByteString` | バイト列の一致 | バイト列の辞書順 |
| リスト | 長さと全ての要素が等しい | 辞書順。片方が先頭部分なら、短いほうが小さい |
| 組 | 全ての要素が等しい | 先頭の要素から順に比べる |
| `Maybe`、`Either`、`Ordering`、利用者のデータ型、名前の付いたレコード | 構築子と全てのフィールドが等しい | 構築子の宣言の順、次にフィールドの順 |
| `Down a` | 中の値の `==` | `compare (Down x) (Down y)` は `compare y x` |

構造の `<`、`<=`、`>`、`>=` は、構造の `compare` の結果と `0` の比較とする。
比較は先頭から進め、違いが見つかれば、残りの要素を見ない。

`Down` は、中の値の比較の結果の符号を変えるのではなく、引数を入れ替えて比べる。
[ADR 0146](0146-add-float-and-double-types.md) の後は、NaN を含む `compare` がいつも `1` になるので、二つの方法の結果が違うためである。

要素とフィールドは、いつもこの表の比較で比べる。
要素の型に利用者のインスタンスがあっても、使わない。
これは、今の評価器の振る舞いである。

`Symbol` は、ネイティブと wasm では、先頭に `:` を付けた文字列になる（`src/compiler/mcore_ir.rs:1804`）。
どの値にも同じ 1 文字が付くだけなので、文字列の比較をそのまま使えば、評価器と同じ順になる。

### 演算子とメソッド

演算子 `==`、`/=`、`<`、`<=`、`>`、`>=` は、いつも上の表の比較とする。
利用者のインスタンスは、演算子に影響しない。
これは、今の評価器の振る舞いである。

`Eq` と `Ord` のメソッドは、次の順に決める。

1. 比べる値の型そのものに、利用者か標準ライブラリがソースに書いたインスタンスがあり、そのメソッドの定義があれば、それを呼ぶ。`Down` のインスタンス（`stdlib/Ord.emet`）もこれに当たる。
2. そうでなければ、上の表の比較とする。

`compare` は `-1`、`0`、`1`、`ordering` は `LT`、`EQ`、`GT` を返す。
`min` と `max` は、等しいときに一つめの引数を返す。
浮動小数点数を含む型の `min` と `max` は、[ADR 0146](0146-add-float-and-double-types.md) の式とする。
メソッドを値として渡すときは、その位置の型の比較関数を渡す。

mSSA VM でも、`eq`、`neq`、`compare`、`ordering`、`min`、`max` を呼べるようにする。

### 型ごとの比較関数

比較の型は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の `operands` から得る。
`Eq` と `Ord` のメソッドへの参照の位置も、同じ表に記録する。
型変数の値の比較は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の、呼び出しの型ごとに作る複製で型を決める。

mCore は、比較の `Prim` に型を持たせる。
`mcore-ir` への変換は、使う型ごとに、等しさの関数と順序の関数を一度だけ作る。
関数は、要素とフィールドの型の比較関数を呼ぶ。
再帰する型では、自分を呼ぶ。

- リストの関数は、尾を末尾で比べる。データ型の関数は、最後のフィールドを末尾で比べる。
- 文字列とバイト列は、今ある `StrEq`、`__emet_text_compare`、`__emet_bs_compare` を使う。
- mSSA VM は、関数を作らず、次の節の比較の処理を使う。

### 評価器と mSSA VM の比較

評価器と mSSA VM の比較を、等しさを返す処理と、順序を返す処理に分ける。
等しさは真偽を、順序は `-1`、`0`、`1` を返す。
この ADR だけを実装した段階では、等しさは順序が `0` であることと同じである。
[ADR 0146](0146-add-float-and-double-types.md) の後は、NaN の決まりを、それぞれの処理の `Float` と `Double` の場合に足す。

二つの処理は、比べる値の組を積んだ一覧を持ち、先頭から一組ずつ比べる。
組の値がサンクなら、比較を中断して評価し、結果を使って続ける。
評価器は、残りの組を継続のフレーム（`Frame::Compare`）に置く。
mSSA VM は、今ある `force`（`src/compiler/mssa.rs:1425`）を呼ぶ。
値の深さだけ Rust の関数を再帰させないので、深い値でもスタックを使い切らない。

この処理を使うのは、比較の演算子と、`eq`、`neq`、`compare`、`ordering`、`min`、`max` である。
`List.sort` や `Map` のような組み込みの中の比較は、サンクを評価しない今の処理のままとする。
ただし、等しさと順序の区別、構築子の順、`Down` の決まりは同じにする。

今の評価器は、`:` の右辺のサンクを、リストを作るときに評価する。
リストの尾がサンクのまま残るのは、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の実装の後である。
この ADR を先に実装するときは、尾のサンクを扱う部分を、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の実装が足す。

構築子の順は、モジュール、型、構築子の名前の組で引く。
mSSA VM の表も同じ鍵にし、`Down` の順も評価器と同じにする。

### 遅延した値と Haskell の値

サンクになりうる要素とフィールドは、その要素を比べる直前に評価する。
この決まりは、四つの実行経路の全てに当てはめる。
[ADR 0134](0134-keep-explicit-lazy-thunks.md) は、等しさの比較を、サンクの値を要求する操作とする。
違いより後ろのサンクは、評価しない。

Haskell の型の値は、[ADR 0153](0153-keep-haskell-types-distinct.md) のとおり Emet の型と別の型で、比べられない。
比べるときは、`std::Haskell` の関数で Emet の値にしてから比べる。

### 比べられない型

ネイティブと wasm のビルドは、比較する型の中に次の型があれば、`E09008` で拒む。
文面は、`cannot compare values of type <型>` とし、比較の位置と、比べられない型を示す。

- 関数
- Haskell の型
- `Map`、`Set`、`Array` のように、ネイティブと wasm が値の形を持たない標準の型
- 名前の無いレコード
- 型引数を大きくしながら自分を含むために、一つの比較から 256 種類を超える型の関数が要る型

`Rat` は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) のとおり `E09002` で拒む。

### 浮動小数点数を含む構造

この ADR と [ADR 0146](0146-add-float-and-double-types.md) の両方を実装した後は、浮動小数点数を含む構造も、上の比較関数と、評価器と mSSA VM の上の処理で比べる。
後から実装するほうが、比較の演算子とメソッドに対する `E09015` を無くす。
`List.sort`、`Map`、`Set` に対する扱いは、[ADR 0146](0146-add-float-and-double-types.md) と [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) に従う。

### 文書

[仕様](../specifications.md)に、比較の意味の表、演算子とインスタンスの関係、比べられない型を書く。

## 実装しないこと

- 演算子が利用者のインスタンスを使うようにすること。評価器の意味を変えるので、必要なら別の ADR で決める。
- 利用者が `compare` だけを書いた型で、`min`、`max`、`ordering` をその `compare` から導くこと。評価器は、今は構造で比べる。
- 評価器と mSSA VM で、関数の値を比べたときの結果。
- 組み込みの中の比較（`List.sort`、`Map` のキーなど）で、サンクを評価すること。
- 違いの無い二つの無限の値の比較を、終わらせるか検出すること。
- 引数を `True` と `False` のパターンで受ける関数の誤り。`b True = 1`、`b False = 0` と定義した `b (3 == 3)` は、ネイティブで SIGSEGV になった。比較とは別の誤りなので、別の ADR で直す。
- `Map`、`Set` などの、ネイティブと wasm の実装。

## 型とデータ構造

```rust
// src/compiler/mcore.rs
pub enum CorePrimOp {
    // 既存の演算に加える。結果は -1、0、1。
    Compare,
}

// `Ty` は `Copy` ではないので、`OperandRepr` は `Copy` を導出しない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperandRepr {
    // `operands` の型から決めた種別に加える。
    /// 型ごとの比較関数で比べる。
    Structural(Ty),
}

// src/compiler/compare_lowering.rs（新しいファイル）
/// `(型, 種類)` から、作った関数の名前。
struct CompareFns {
    names: BTreeMap<(String, CompareKind), String>,
}
enum CompareKind { Eq, Ord }

// src/eval.rs
enum Frame {
    // 既存のフレームに加える。
    /// 比べ終わっていない値の組。サンクを評価した後に続きを比べる。
    Compare { kind: CompareKind, pending: Vec<(RuntimeVal, RuntimeVal)> /* ほか */ },
}
/// 構築子の宣言の順。鍵は、モジュール、型、構築子の名前。
type CtorOrder = BTreeMap<(Option<String>, String, String), usize>;
```

[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) は `OperandRepr` に `Copy` を導出させる。
この ADR の後は `Clone` だけにする。

`names` の鍵の型は、型の別名を展開し、篩型の条件を除いた形で書く。
直列化する `mcore-ir` には、新しいタグを加えない。

## 不変条件

- I1: 受けいれたプログラムの比較は、比較が終わり、最後のフィールドのほかの入れ子が深さ 2000 以下なら、評価器、mSSA VM、ネイティブ、wasm で同じ結果になる。
- I2: `Eq` と `Ord` のメソッドの結果は、利用者のインスタンスを使うものを含めて、評価器、mSSA VM、ネイティブ、wasm で同じである。
- I3: 比較は、最初の違いより後ろのサンクを評価しない。
- I4: 比べられない型を含む比較は、ビルドで拒まれ、誤った値を出さない。
- I5: 同じ長さで、最後の要素だけが違う 100 万要素の二つのリストを、ネイティブの既定のスタックで比べられる。
- I6: 整数、`Char`、`Bool`、`()` の値を演算子だけで比べ、`Eq` と `Ord` のメソッドを使わないプログラムの `mcore-ir` は、この ADR の前と同じである。
- I7: 評価器の演算子と `Eq`、`Ord` のメソッドの比較は、値の入れ子の深さによってスタックを使い切らない。
- I8: 構築子の順は、同じ名前の構築子を持つほかの型があっても、その型の宣言の順である。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `[] == []`、`[] < [1]`、`[1] < [1, 0]` | 全て真 | I1 |
| `[1, 2] == [1, 2]`、`[1, 2] == [1, 3]` | 真、偽 | I1 |
| 変数どうしの `"ab" == "ab"`、`"" < "a"`、`"a" < "ab"`、`"b" < "a"` | 真、真、真、偽 | I1 |
| 1 文字の文字列の、U+FFFF と U+10000 の `<` | 真 | I1 |
| `(1, "a") < (1, "b")` | 真 | I1 |
| `Nothing < Just [1, 2]`、`Just [1, 2] < Nothing` | 真、偽 | I1 |
| `Red \| Green \| Blue` の `Red < Blue`、`Blue < Red` | 真、偽 | I1 |
| 再帰する木の、同じ値と、葉が一つ違う値の `==` | 真、偽 | I1 |
| `compare 7 4`、`compare 4 7`、`compare 4 4` | `1`、`-1`、`0` | I2 |
| `Eq a =>` の `has` を、整数、文字列、`P 1 2` に使う | 全て真 | I1, I2 |
| 制約の無い `same x y = x == y` を `[1]` に使う | 真 | I1 |
| `compare (Down 1) (Down 2)`、`Down 1 < Down 2` | `1`、偽 | I1, I2 |
| `:abc == :abc`、`:abc < :abd`、`:b < :ab` | 真、真、偽 | I1 |
| `[lazy 1] == [1]`、`(2, lazy 1) == (2, 1)` | 真、真 | I1 |
| `ones = 1 : lazy ones` とした `ones == [1, 2]`（[ADR 0134](0134-keep-explicit-lazy-thunks.md) の実装の後） | 偽 | I1, I3 |
| `compare x y = 5` と書いた型の `compare Lo Hi` と `compare [Lo] [Hi]`（宣言は `Lo \| Hi`） | `5`、`-1` | I2 |
| 左の枝だけに深さ 2000 の木の、同じ形の木との `==` | 真 | I1 |
| 左の枝だけに深さ 100000 の木の、同じ形の木との `==`（評価器） | 真 | I7 |
| `Red \| Green` を持つモジュールと `Green \| Red` を持つモジュールを使う、それぞれの型の `Red < Green` | 真、偽 | I8 |
| `eq a c = True` と書いた型の `Red == Green` と `eq Red Green` | 偽、真 | I1, I2 |
| 先頭が違い、二つめの要素が `0` での除算のサンクである二つの組の `==` | 偽。除算をしない | I3 |
| 先頭が違い、尾が `0` での除算のサンクである二つのリストの `==`（[ADR 0134](0134-keep-explicit-lazy-thunks.md) の実装の後） | 偽。除算をしない | I3 |
| `f == f`、`[f] == [f]`（`f` は関数） | `E09008` | I4 |
| `List Double` の `[nan] == [nan]`（[ADR 0146](0146-add-float-and-double-types.md) の後） | 偽 | I1 |
| `[nan] < [1]`、`[nan] > [1]`、`compare [nan] [nan]`（同じ） | 偽、真、`1` | I1, I2 |
| `compare (Down nan) (Down 1)`、`compare (Down 1) (Down nan)`（同じ） | `1`、`1` | I2 |

## 受けいれ条件

- A1: 不変条件の表の全ての入力が、aarch64-apple-darwin、x86_64-unknown-linux-gnu、wasm32-wasip1 で期待のとおりになる。
- A2: 型と値を生成する差分試験が、評価器とネイティブと wasm で、それぞれ 200 組以上について通る。
- A3: 「結果」の表の全ての行が、評価器の値になる。
- A4: 既存の試験が通る。

## テスト設計

`tests/adr0147.rs` に、次の試験を置く。

- `adr0147_i1_structural_operators_match_evaluator`: 不変条件の表。期待は定数で書く。
- `adr0147_i1_generated_values_match_evaluator`: 整数、文字列、リスト、組、データ型を深さ 3 まで組み合わせる。同じ値、最後だけ違う値、片方が先頭部分である値を作る。
- `adr0147_i2_methods_and_user_instances`
- `adr0147_i3_thunks_after_difference_are_not_forced`
- `adr0147_i4_incomparable_types_are_rejected`
- `adr0147_i5_long_lists_use_constant_stack`
- `adr0147_i6_scalar_comparisons_are_unchanged`
- `adr0147_i7_deep_values_do_not_overflow_the_evaluator`
- `adr0147_i8_constructor_order_is_per_type`

[ADR 0146](0146-add-float-and-double-types.md) の後の行は、二つの ADR のうち後から実装するほうが試験に足す。

結果は `? 1 : 0` で数にする。
`True` と `False` のパターンで受ける関数を使うと、別の誤りで止まるためである。

## トレードオフ

型ごとに関数を作ると、比べる型の数だけコードが大きくなる。
作るのは使う型だけで、同じ型の関数は一つなので、増える量は型の数に比例する。

実行時に値の形を見て比べる、一つの関数を mimoid に足す案もあった。
この案は、コードが小さく、型の記録も要らない。
しかし、`Char`、`Bool`、固定幅の整数は、実行時の値から型を区別できない。
`Down` の逆の順と、浮動小数点数の決まりも、型が無ければ選べない。

演算子で利用者のインスタンスを使う案は、Haskell の意味に近い。
しかし、評価器の結果を変えるので、既にあるプログラムの意味が変わる。
この ADR は、誤りだけを直し、決まりは変えない。

構造の比較を全て拒む案は、早く入れられ、誤った値も無くなる。
しかし、評価器で動くプログラムの多くがビルドできなくなるので、採らない。

ネイティブと wasm の比較関数は、最後のフィールドのほかの深い入れ子で、再帰してスタックを使う。
保証する深さは 2000 とする。
今の評価器で、比較できることを確かめた最も大きい深さである。
同じ評価器は、深さ 10000 ではスタックを使い切った。
ネイティブと wasm で、この深さを比べられるかは、まだ計っていない。不変条件の表の試験で確かめる。
2000 を超える深さで落ちるかは、スタックの大きさによる。
比較関数も一覧を使う形にすれば上限は無くなるが、比べるたびにヒープを確保するので、採らない。

サンクを含む値の比較を、評価器に合わせて拒む案もあった。
[ADR 0134](0134-keep-explicit-lazy-thunks.md) は、等しさの比較がサンクの値を要求すると決めているので、評価器のほうを直す。

## 参考文献

- [ADR 0054](0054-pass-standard-class-evidence.md)
- [ADR 0114](0114-native-lowering-for-bytestring-and-text.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)
- [ADR 0153](0153-keep-haskell-types-distinct.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)
- [ADR 0146](0146-add-float-and-double-types.md)
- `tett23/mimoid ADR 0163`
