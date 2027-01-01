# ADR 0155: 利用者のクラスのインスタンスを型で選び、文脈をメソッドの本体に渡す

Status: superseded-pending [{"part":"不変条件の表","by":["docs/adr/0154-pass-dictionaries-for-growing-types.md"],"kind":"replace","note":"`Size (Nest a)` のインスタンスは、`E09008` にせずに動かす"},{"part":"標準のクラスとの境界、実装しないこと","by":["docs/adr/0156-use-standard-class-instances-everywhere.md"],"kind":"replace","note":"標準のクラスの手書きのインスタンスを全ての経路で使い、メソッド自身の制約をインスタンスの本体で使えるようにする"},{"part":"不変条件の I7 のうち、`where` の 0 引数束縛を持つ関数の本体","by":["docs/adr/0189-evaluate-where-bindings-when-requested-in-compiled-code.md"],"kind":"replace"}]

## 文脈

Emet の利用者は、型クラスを宣言し、文脈を持つインスタンスを書ける。
次のインスタンスは、要素の型 `a` の `Size` を使って、`Box a` の `Size` を決める。

```emet
class Size a where {
  size :: a -> Int
}

instance Size a => Size (Box a) where {
  size (Box x) = size x + 1
}
```

しかし、mSSA VM、ネイティブ、wasm では、本体の `size x` が、要素の型ではなく `Box` のインスタンスを呼ぶ。
その結果、異常終了するか、終わらないか、誤った値を黙って返す。
型検査は通り、評価器は正しい値を返すので、利用者は `emet test` で誤りに気づけない。

評価器にも、同じ原因の誤りがある。
インスタンスを型の名前だけで選ぶので、`Size (Box Int)` と `Size (Box Bool)` を区別しない。

この ADR は、利用者が宣言したクラスのメソッドを、全ての経路で、検査で決まった型から選ぶことを決める。
[ADR 0154](0154-pass-dictionaries-for-growing-types.md) が扱う、型が際限なく大きくなる関数の不具合とは分けて、先に直せるようにする。

次の語を、この ADR で使う。

- **文脈**: インスタンスの宣言の `=>` の左に書く制約。
- **頭**: インスタンスの宣言の、クラスの引数に書く型。`Size (Box a)` の頭は `Box a` である。
- **証拠**: 型変数に入る型の組（[ADR 0054](0054-pass-standard-class-evidence.md)）。

## 調査した事項

調査は 2026-12-22 に、emet の main（`89b53e9`、mimoid `993e4b2`）のデバッグビルドで行った。
行番号は、この版のものである。
評価器と mSSA VM は、`compile_and_eval` と `compile_and_run_compiled` で動かした。
ネイティブは aarch64-apple-darwin、wasm は wasm32-wasip1 と wasmtime 50.0.1 で動かした。

### 利用者のクラス

次の表では、`Size Int` の `size n` は `n`、`Size Bool` の `size` は `100` である。
`Box` のインスタンスは、特に書かなければ、上の「文脈」のものである。
数のリテラルの型は `Nat` なので、実際の試料では、表の `1` と `2` の代わりに、`Int` の署名を付けた定数を使った。
太字は、終了コード 0 で、誤った値を黙って返したことを示す。
「終わらない」は、時間かメモリの上限に達して止めたことを示す。

| 形 | 期待 | 評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- | --- |
| 文脈が一つ。リストの `size [2, 1]` | `30` | `30` | `E04105` | SIGSEGV | **`0`** |
| 文脈が一つ。`size (Box 1)` | `2` | `2` | `E04105` | SIGSEGV | 終わらない |
| 要素が `Bool` の `size (Box True)` | `101` | `101` | `E04105` | SIGSEGV | 終わらない |
| 文脈が二つ。`(Size a, Size b) => Size (a, b)` | `120` | `120` | `E04105` | SIGSEGV | 終わらない |
| 入れ子。`size [[2, 1], [1]]` | `400` | `400` | `E04105` | SIGSEGV | **`0`** |
| 入れ子。`size (Box (Box 1))` | `3` | `3` | `E04105` | SIGSEGV | 終わらない |
| 二つの型の入れ子。`size [Box 2, Box 1]` | `50` | `50` | `E04105` | **`0`** | **`0`** |
| 自分を再帰で使う `Tree a` のメソッド | `3` | `3` | `E04105` | SIGSEGV | **`0`** |
| `Box` が既定のメソッドを使う | `4` | `4` | `E04105` | SIGSEGV | 終わらない |
| `Int` が既定のメソッドを使い、`Box` が要素でそれを呼ぶ | `52` | `52` | `E04105` | SIGSEGV | 終わらない |
| 本体が、`Size a =>` の付いた関数を呼ぶ | `1001` | `1001` | `E04105` | SIGSEGV | 異常終了 |
| `Size a =>` の付いた関数から、リストのインスタンスを使う | `30` | `30` | `E04105` | SIGSEGV | **`0`** |
| 本体のラムダの中で `size y` を使う | `2` | `2` | `E04105` | SIGSEGV | 終わらない |
| 上位のクラス。`Big a =>` の本体で `size x` を使う | `12` | `12` | `E04105` | SIGSEGV | 終わらない |
| 本体で `size` を値として渡す | `1` | `1` | `E02102` | `E09008` | `E09008` |
| 文脈が別のクラス。`Named a => Size (Box a)` | `6` | `6` | `E02102` | `E09008` | `E09008` |
| 引数の無いメソッド。`Def a => Def (Box a)` の `def = Box def` | `5` | `E04101` | **`Symbol("__fn:def")`** | `E09008` | `E09008` |
| 頭の名前が同じ。`Size (Box Int)` は `1`、`Size (Box Bool)` は `2`。`10 * size (Box 1) + size (Box True)` | `12` | **`22`** | **`22`** | **`22`** | **`22`** |
| 引数が二つのクラス。`Conv Int Int` は `1`、`Conv Int Bool` は `2`。`10 * conv 1 1 + conv 1 True` | `12` | **`22`** | **`22`** | **`22`** | **`22`** |
| 文脈の無い `Size (Box a)` | `7` | `7` | `7` | `7` | `7` |
| 文脈の無い `Size (Box a)` を、制約の無い `f x = size (Box x)` から使う `f 2 + f True` | `14` | `14` | `14` | `14` | `14` |
| 文脈の無い `Size (List a)` の `size []`。要素の型は決まらない | `7` | `7` | `7` | `7` | `7` |
| 本体が、制約を持つ `g` に `Box (Box x)` を渡し、`g` が `size` を呼ぶ | `5` | `5` | `5` | `5` | `5` |
| 利用者が宣言した `class Show a` と、`Show a => Show (Box a)` | `4` | `4` | `E04105` | SIGSEGV | メモリの上限 |

`g` を使う行だけは、文脈を使うのに動いた。
どのインスタンスを選んでも `Box` になる形なので、偶然に正しい。
文脈を使うほかの 18 の形は、mSSA VM、ネイティブ、wasm のどれでも、一つも動かなかった。
wasm で `0` になる形は、リストか再帰する型を扱う、ふつうの形である。
頭の名前が同じ形と、引数が二つのクラスは、四つの経路の全てで同じように誤るので、経路を比べる試験でも見つからない。

メソッド自身に制約を付けた `pick :: Size b => f -> b -> Int` は、インスタンスの本体で `size y` を使うと、検査が `E02114` で拒んだ。
どの経路でも動かないが、誤った値にはならない。

### 標準のクラス

標準のクラスでは、文脈の有無によらず、手書きのインスタンスが評価器でしか使われない。

| 形 | 評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- |
| `Eq K` と `eq`。文脈なし。期待は `11` | `11` | `E02102` | **`10`** | **`10`** |
| `Eq a => Eq (Box a)` の本体が `eq a b`。期待は `111` | `111` | `E02102` | **`10`** | **`10`** |
| `Eq a => Eq (Box a)` の本体が `a == b`。期待は `11` | `11` | `E02102` | **`10`** | **`10`** |
| `Show T`、`Show a => Show (Box a)`。期待は `T` | `T` | `E02102` | **`0`** | **`0`** |
| `Semigroup M`、`Semigroup a => Semigroup (Box a)`。期待は `3` | `3` | `E02102` | SIGSEGV | **`0`** |
| `Functor Id`、`Functor f => Functor (Wrap f)`。期待は `6` | `6` | `E02102` | SIGSEGV | **`0`** |

この誤りは、文脈を渡さないこととは別の原因による。
mCore は、標準のクラスのメソッドを組み込みの名前で呼び、手書きのインスタンスを探さない。
ネイティブと wasm が `0` を返すのは、知らない組み込みを `0` にするためで、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) が `E09008` に直す。

### 導いたインスタンス

`data Box a = Box a deriving (Eq)` の `==` は、評価器と mSSA VM で正しかった。
ネイティブと wasm は、`Box [1, 2]` どうしを偽とした（期待 `11` に対して `10`）。
これは構造の比較の誤りで、[ADR 0147](0147-compare-structured-values-natively.md) が直す。

`newtype W = W (List Int) deriving (Size) via (List Int)` は、同じモジュールに `Size (List a)` があっても、`E02114` で拒まれた。
利用者のクラスの `via` は、この形では動かないので、文脈の誤りは確かめられていない。

### mCore の原因

mCore への変換は、インスタンスのメソッドを、宣言ごとに一つの関数にする（`src/compiler/mcore.rs:1388-1412`）。
このとき、`spec_type_map` に `"a"` と頭の名前（`Box`）を入れ、証拠は空にする。
文脈の情報は、変換に渡す `PendingInstance`（同 578-585 行）に無い。

本体の `size x` を変換するとき、型検査器の記録には、クラスの引数が `a` であると残っている。
しかし、証拠が空なので、`instance_head`（`src/typesys.rs:1432-1446`）は `None` を返す。
すると、変換は `spec_type_map` の最初の値を使い（`src/compiler/mcore.rs:4247`）、`Box` のインスタンスを選ぶ。
制約を持つ関数の呼び出しも、同じ値を使う（同 4302 行）。

インスタンスの表の鍵は、クラス、頭の名前、メソッドの名前の組である（同 630 行）。
引数が二つのクラスでも、一つめの引数の名前しか使わない。
頭の名前が同じ二つのインスタンスは、後のものが前のものを上書きする。

### 評価器の原因

評価器は、型検査器の記録があれば頭の名前で選び（`src/eval.rs:6164-6200`）、無ければ実行時の値の型の名前で選ぶ（同 8255-8290 行）。
文脈を持つ本体では記録に型変数が残るが、評価器はメソッドの呼び出しに証拠を渡さないので、値の名前で選ぶ。
引数にクラスの型の値があれば、これで正しく選べる。
`def` のように引数の無いメソッドでは選べず、`Box` のインスタンスを呼び続けた。

評価器の表も、頭の名前を鍵にする（同 2227-2237 行）。

### 既定のメソッド

型検査器は、クラスの宣言から既定のメソッドの名前だけを取り出し（`src/typesys.rs:14108-14109`）、本体を検査しない。
`twice :: a -> Int` の既定の定義を `twice x = "bad"` と書いたプログラムは、四つの経路の全てで、診断なしに動いた（`twice` は呼んでいない）。
本体の中の、メソッドの参照の型も記録されない。

### 使われている数

emet の worktree の `*.emet`、`*.rs`、`*.md` を `instance .*=>` で探すと、文脈を持つインスタンスは、`stdlib/Ord.emet:22` の `Ord a => Ord (Down a)` と、それを引用する ADR の一箇所だけだった。
golem の `d28157602` で git が追う `*.emet` 195 個には無かった。
そのため、この不具合は、今ある試験と例では見つからなかった。

## 実装すること

### インスタンスを型で選ぶ

利用者が宣言したクラスのメソッドは、全ての経路で、検査で決まったクラスの引数の型から選ぶ。
選ぶ手順は、次のとおりである。

1. メソッドの参照の位置に記録した、クラスの引数の型を取り出す。クラスの引数が二つ以上あれば、全てを使う。
2. 今の本体の証拠で、型の中の型変数を置き換える。
3. 同じクラスのインスタンスから、頭が型に当てはまるものを選ぶ。型検査器は頭の重なりを拒むので、当てはまるものは一つである。
4. 頭の型変数に入った型のうち、選んだインスタンスの文脈に現れる型変数の分を、メソッドの証拠にする。

`size (Box 1)` では、`Size (Box a)` を選び、`a` に `Int` が入る。
本体の `size x` は、証拠の `a` を `Int` に置き換えて、`Size Int` を選ぶ。
上位のクラスのメソッドも、同じ証拠から選べる。

インスタンスは、宣言したモジュール、クラス、頭の型の組（`InstanceId`）で区別する。
頭の名前が同じ `Size (Box Int)` と `Size (Box Bool)` も、別のインスタンスになる。
クラスの名前と、頭の型の中の名前は、定義したモジュールで修飾する。
別々のモジュールの同じ名前のクラスや型と、標準のクラスと同じ名前の利用者のクラスを、取り違えないためである。

証拠で置き換えた後の型に、型変数が残ることがある。
制約の無い関数 `f x = size (Box x)` の `a` や、`size []` の要素の型がこれに当たる。
残った型変数は、インスタンスを選ぶのに要るときだけ、誤りとする。

- 頭が構築子を求める位置に型変数があれば、「型が決まらない」とする。`Size (Box Int)` だけがあるときの、`Box a` がこれに当たる。
- 頭の型変数に当たる位置なら、インスタンスは決まる。その型変数が文脈に現れなければ、そのまま選ぶ。
- 文脈に現れる型変数に、型変数の残る型が入れば、その型で、文脈のクラスのインスタンスを同じ手順で選ぶ。選べれば、その型を証拠にする。選べないときだけ、「型が決まらない」とする。

`Size (List a)` と `Size a => Size (Box a)` があるときの、制約の無い `f x = size (Box [x])` では、文脈の `Size (List a)` が、`a` の型によらず選べる。
この形は、今の評価器と mSSA VM で正しく動いているので、拒むと後退になる。

`instance Size (Box a)` のように文脈の無いインスタンスは、中の型が分からなくても選べる。
この形は、今の四つの経路で動いているので、拒むと後退になる。

型が決まらない参照では、ほかのインスタンスを当てずに、次のとおり止める。
今の「`spec_type_map` の最初の値を使う」処理と、「引数の式の形から型の名前を推測する」処理は、型の記録があるときは使わない。

| 経路 | 型が決まらない参照 |
| --- | --- |
| mSSA VM、ネイティブ、wasm | `E09008` でビルドを拒む |
| 評価器 | 値の型の名前で選ぶ。当てはまるインスタンスが二つ以上あれば、`E02114` で止まる |

評価器に値の名前で選ぶ処理を残すのは、型の記録を渡さないドキュメントテストの式のためである。
[ADR 0152](0152-use-instances-in-comparison-operators.md) も、同じ例外を置く。

```text
error[E09008]: cannot choose an instance of `Size` for type `a`
  --> box.emet:12:18
help: add a type annotation that fixes `a`
```

### 記録する型

型検査器は、クラスの引数の型を、頭の名前に縮めず、型のまま記録する。
引数が二つ以上あるクラスも記録する。

既定のメソッドの本体も、型検査器が検査する。
署名はメソッドの型とし、クラスの制約が成り立つとみなす。
本体の中の参照も、ほかの関数と同じく記録する。
この検査で、今は通る、型の誤った既定のメソッドが、`E02101` などで拒まれるようになる。
対象は、利用者が宣言したクラスだけである。
標準のクラスの既定のメソッドの検査は、[ADR 0156](0156-use-standard-class-instances-everywhere.md) が決める。

### メソッドの複製

mCore への変換は、インスタンスのメソッドを、文脈を制約に持つ関数として扱う。
制約を持つ関数と同じく、証拠ごとに複製する（[ADR 0054](0054-pass-standard-class-evidence.md)）。
`Size (Box a)` の `size` は、`a` が `Int` のときと `Bool` のときで、別の関数になる。

- 文脈の無いメソッドは、今と同じく一つの関数にする。
- 既定のメソッドは、クラスの型変数を制約に持つ関数として、使うインスタンスの型ごとに複製する。
- 使われないメソッドは、複製を作らない。
- 値として渡すメソッドは、選んだ複製のクロージャにする。
- 引数の無いメソッドは、選んだ複製の呼び出しにする。

### 評価器

評価器は、選んだメソッドの本体を、証拠を持つ環境で動かす。
制約を持つ関数に証拠を渡す処理（`src/eval.rs:6202-6229`）と、同じ形にする。
既定のメソッドにも、クラスの型変数の証拠を渡す。

### 複製の数と型の大きさ

インスタンスのメソッドも複製すると、型を大きくしながら自分を呼ぶインスタンスで、複製が終わらなくなる。
`instance Size a => Size (Nest a)` の本体が、`Nest (a, a)` の `size` を呼ぶ形がこれに当たる。
この変更で異常終了を増やさないように、次の三つを、複製の共通の処理に入れる。

- **待ち行列**: 複製の本体は、呼び出しに出会ったその場ではなく、待ち行列から順に変換する。段数が多くても、Rust のスタックを使わない。
- **型の共有**: 型は、同じ構造を一度だけ持つ表（`TypeTable`）に入れ、番号で扱う。`(a, a)` を重ねた型も、重ねた回数に比例する大きさで済む。複製の鍵と、評価器の証拠に使う。型の置き換え、比較、解放は、型の深さだけ再帰しない形で書く。
- **上限**: 証拠の型の入れ子が 1024 段を超えるか、一つのプログラムの複製が 65,536 個を超えたら、`E09008` で拒む。評価器には、この上限を置かない。

二つの上限は、処理を必ず止めるために置く仮の値で、実測から決めたものではない。
1024 段は、構文の入れ子の上限の 256 段（`src/syntax.rs:813`）の 4 倍である。
検査器は、インスタンスの文脈を 16 段より深くたどらない（`src/typesys.rs:11664`）ので、一つの参照で深い型を使うプログラムは、検査が先に拒む。
別名を重ねて作った 1024 段の `List` の `size` は、`E02114` になった。
そのため、この上限に届くのは、型を少しずつ深くする呼び出しを重ねたときだけである。
65,536 個は、一つの関数の複製が 256 個あるとして、256 個の関数が入る数である。
上限の近くまで複製したときの、ビルドの時間とメモリは計っていない。

この三つは、インスタンスのメソッドと、制約を持つ関数の両方に働く。
そのため、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) が調べた異常終了も、この ADR の後は `E09008` になる。

```text
error[E09008]: type for `Size` grows too deep while compiling `size`: (((Int, Int), (Int, Int)), …
  --> nest.emet:21:32
```

診断の型は、200 文字で切り、`…` を付ける。

### 標準のクラスとの境界

この ADR は、利用者が宣言したクラスだけを変える。
標準のクラスの手書きのインスタンスは、次のとおり分担する。

| クラス | 扱い |
| --- | --- |
| `Eq`、`Ord` | [ADR 0147](0147-compare-structured-values-natively.md) がメソッドを、[ADR 0152](0152-use-instances-in-comparison-operators.md) が演算子と中の要素を実装する。インスタンスの選択、文脈の証拠、メソッドの複製は、この ADR の処理を使う |
| `Show`、`Semigroup`、`Functor` など | 評価器だけで使える今の状態を変えない。[ADR 0156](0156-use-standard-class-instances-everywhere.md) が、この ADR の選び方を広げる。ネイティブと wasm は、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の後は `E09008` になる |

### ほかの ADR との順序

この ADR は、ほかの ADR を待たずに実装できる。
推す順は、この ADR、[ADR 0156](0156-use-standard-class-instances-everywhere.md) の段 1、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 1、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)、[ADR 0147](0147-compare-structured-values-natively.md)、[ADR 0152](0152-use-instances-in-comparison-operators.md)、[ADR 0156](0156-use-standard-class-instances-everywhere.md) の段 2、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 である。

| 相手 | 関係 |
| --- | --- |
| [ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 1 | どちらが先でもよい。待ち行列、`TypeTable`、合計の上限は、先に実装するほうが入れる。段 1 が後なら、増える型変数の検出が、1024 段の上限より先に、原因を示す診断を出す。段 1 が先なら、この ADR が、インスタンスのメソッドを検出の対象に加える |
| [ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 | この ADR が前提になる。文脈の辞書を渡すには、どのインスタンスがどの文脈を求めるかが要る |
| [ADR 0147](0147-compare-structured-values-natively.md) | 文脈を持つ手書きの `Eq` と `Ord` のメソッドを呼ぶ部分は、この ADR に依存する。ほかの部分は依存しない |
| [ADR 0152](0152-use-instances-in-comparison-operators.md) | 手書きの `Eq a => Eq (Box a)` を選ぶ部分が、この ADR に依存する。`CompareNode::Method` は、選んだ `InstanceId` と証拠を持つが、その証拠を本体に渡す方法は、[ADR 0152](0152-use-instances-in-comparison-operators.md) に書いていない。`InstanceId` は、この ADR の定義を使う |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 依存しない。本体の算術の型は、メソッドの複製の証拠からも決まる |

[ADR 0152](0152-use-instances-in-comparison-operators.md) を先に実装するときは、`Eq` と `Ord` のために、「インスタンスを型で選ぶ」と「メソッドの複製」をそこで実装する。
この ADR は、それを利用者のクラスに広げる。

### 文書

[仕様](../specifications.md)の、型クラスの制約を持つ関数の降下を書いた段落に、インスタンスの選び方、文脈の証拠、既定のメソッドの検査、上限を書く。
リリースノートに、次のことを書く。

- 文脈を持つインスタンスが、ネイティブと wasm で動く。
- 型引数だけが違うインスタンスが、区別される。結果が変わることがある。
- 型の誤った既定のメソッドが、診断で拒まれる。

## 実装しないこと

- `Show`、`Semigroup`、`Functor` など、標準のクラスの手書きのインスタンスを、評価器のほかで動かすこと。[ADR 0156](0156-use-standard-class-instances-everywhere.md) が決める。
- 型が際限なく大きくなるインスタンスを動かすこと。[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 が決める。
- メソッド自身の制約を、インスタンスの本体で使えるようにすること。今と同じく、検査が拒む。[ADR 0156](0156-use-standard-class-instances-everywhere.md) が決める。
- 利用者のクラスの `deriving ... via` を、同じモジュールのインスタンスで動かすこと。
- インスタンスの重なりの許可。
- 複製の数を減らす最適化。

## 型とデータ構造

```rust
// src/type_table.rs（新しいファイル）
/// 同じ構造の型を一度だけ持つ表。
pub(crate) struct TypeTable {
    nodes: Vec<TypeNode>,
    index: BTreeMap<TypeNode, TypeId>,
    /// 型の入れ子の段数。
    depth: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TypeId(u32);

/// `Ty` と同じ場合を持ち、中の型を `TypeId` で指す。
pub(crate) enum TypeNode {
    Var(String),
    List(TypeId),
    Tuple(Vec<TypeId>),
    App(TypeId, TypeId),
    // ほかの場合も、`Ty` と同じ。
}

// src/instances.rs（新しいファイル）
/// インスタンスの宣言。
pub(crate) struct InstanceId {
    /// インスタンスを宣言したモジュール。
    module: String,
    /// 定義したモジュールで修飾した、クラスの名前。
    class: String,
    /// 型変数の名前を順の番号に揃えた、頭の型。型の名前も、定義したモジュールで修飾する。
    head: String,
}

pub(crate) struct InstanceDecl {
    id: InstanceId,
    head: Vec<TypeId>,
    /// 文脈。クラスと、その引数の型。
    context: Vec<(String, Vec<TypeId>)>,
}

/// 型変数に入る型。
pub(crate) type Evidence = BTreeMap<String, TypeId>;

pub(crate) struct InstanceTable {
    by_class: BTreeMap<String, Vec<InstanceDecl>>,
}

impl InstanceTable {
    /// 頭が `args` に当てはまるインスタンスと、文脈に現れる型変数に入る型。
    fn select(&self, class: &str, args: &[TypeId]) -> Selection<'_>;
}

pub(crate) enum Selection<'a> {
    Found(&'a InstanceDecl, Evidence),
    /// 残った型変数のために、インスタンスか、文脈の証拠が決まらない。
    Undetermined,
    /// 当てはまるインスタンスが無い。
    Missing,
}

// src/typesys.rs
pub(crate) struct ResolvedClassSites {
    // `instances` と `params` を、次の一つに置き換える。
    /// メソッドの参照の位置から、修飾したクラスの名前と、その引数の型。
    pub(crate) methods: BTreeMap<ByteRange, BTreeMap<String, Vec<Ty>>>,
    // ほかのフィールドは、今と同じ。
}

// src/compiler/mcore.rs
/// 複製の元になる関数。
enum CopySource {
    Function(String),
    Method { instance: InstanceId, method: String },
    Default { class: String, method: String },
}

struct CopyQueue {
    names: BTreeMap<(CopySource, Evidence), String>,
    pending: VecDeque<(CopySource, Evidence)>,
}
```

## 不変条件

- I1: 利用者が宣言したクラスのメソッドの結果は、評価器、mSSA VM、ネイティブ、wasm で同じである。ただし、上限を超えて `E09008` になるプログラムと、ドキュメントテストの式を除く。
- I2: 選ぶインスタンスは、クラスと、検査で決まった引数の型だけで決まる。頭の名前が同じ、ほかのインスタンスを使わない。ただし、型の記録が無いドキュメントテストの式では、値の型の名前で選ぶ。
- I3: インスタンスの本体の中のメソッドと、制約を持つ関数の呼び出しは、頭の型変数に入った型のインスタンスを使う。
- I4: インスタンスか文脈の証拠が決まらない参照から、mSSA VM、ネイティブ、wasm のプログラムを作らない。選ぶのに要らない型変数が残るだけのプログラムは、拒まない。
- I5: 複製を作る処理は終わる。上限を超えれば `E09008` で、異常終了しない。
- I6: 既定のメソッドの本体は、使われるかによらず、宣言の位置で検査される。
- I7: 文脈を持つインスタンス、既定のメソッド、頭の名前が同じインスタンス、引数が二つ以上のクラスを使わないプログラムでは、作る関数の集まりと本体が、この ADR の直前と同じである。関数の並びと、複製の名前の番号だけは、変わってよい。

「四経路」は、評価器、mSSA VM、ネイティブ、wasm を示す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 「利用者のクラス」の表の、`g` を使う行のほかの全ての行 | 四経路で、表の期待の値 | I1, I2, I3 |
| 空のリストの `size []`（型は `List Int`） | 四経路で `0` | I1 |
| `size (Box 1)` と `size (Box True)` を一つのプログラムで使う | 四経路で `2` と `101`。`size` の複製は 2 個 | I2, I3 |
| 使わない、文脈を持つインスタンスだけがある | 四経路で動く。複製は 0 個 | I7 |
| 別々のモジュールの、同じ名前の型 `T` の、違うインスタンス | 四経路で、それぞれの値 | I2 |
| 別々のモジュールが宣言した、同じ名前のクラス `Size` の、`Int` の違うインスタンス | 四経路で、それぞれの値 | I2 |
| 利用者が宣言した `class Show a where { show :: a -> Int }` と、`instance Show a => Show (Box a)` | 四経路で、利用者のインスタンスの値 | I1, I2 |
| `instance Size (Box a)` の `size _ = 7` と、制約の無い `f x = size (Box x)` の `f 2 + f True` | 四経路で `14` | I2, I4 |
| `Size (List a)` の `size _ = 3`、`Size a => Size (Box a)` の `size _ = 7` と、制約の無い `f x = size (Box [x])` の `f True + f 'a'` | 四経路で `14` | I2, I4 |
| `Size a => Size (Box a)` と、制約の無い `f x = size (Box x)` の `f True` | 評価器は、値の型の名前で選んだ結果。ほかは `E09008` | I4 |
| `instance Size (List a)` の `size _ = 7` の、要素の型が決まらない `size []` | 四経路で `7` | I2, I4 |
| 別のモジュールから取り込んだ、文脈を持つインスタンス | 四経路で動く | I1, I3 |
| 部分適用した 2 引数のメソッドを値として渡す | 四経路で動く | I1, I3 |
| 既定のメソッドが、同じクラスの別のメソッドと、上位のクラスのメソッドを使う | 四経路で動く | I1, I3 |
| 既定の定義 `twice x = "bad"` | 検査の `E02101` | I6 |
| `Size (Box Int)` だけがあるときの `size (Box True)` | 検査の `E02114` | I2 |
| ドキュメントテストの式 `size (Box 1)`。`Size (Box Int)` と `Size (Box Bool)` がある | 実行時の `E02114` | I2 |
| `size` を 1024 段、1025 段の入れ子の型に使う。型は、引数をリストに 8 重に入れて次を呼ぶ、制約を持つ関数を 128 個つないで作る | 評価器は値。ほかは、値、`E09008` | I5 |
| 上の表の、`g` に `Box (Box x)` を渡す形 | 評価器は `5`。ほかは `E09008`（[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 の後は `5`） | I5 |
| `Size (Nest a)` のインスタンスの `size` | 評価器は `4`。ほかは `E09008`（[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 の後は `4`） | I5 |
| 制約を持つ関数を 1600 段つないだ、型の増えない呼び出し | 四経路で動く | I5 |
| 評価器で、`(a, a)` を 60 回重ねる呼び出し | 値になる。常駐メモリは 1 GB 以内 | I5 |

## 受けいれ条件

- A1: 不変条件の表の行が、評価器、mSSA VM、ネイティブ、wasm で期待のとおりになる。ネイティブと wasm は、aarch64-apple-darwin、x86_64-unknown-linux-gnu、wasm32-wasip1 で確かめる。
- A2: クラス、文脈の数、入れ子の型を乱数で選んで作る、検査を通るプログラム 200 個以上の結果が、四つの経路で一致し、試験の側で計算した期待の値とも一致する。
- A3: 既存の試験が、期待する値を変えずに通る。
- A4: golem の検査できる `*.emet` の診断が、変更の前と後で同じである。
- A5: 1600 段つないだプログラムの `emet check` が、スタック 8 MB、常駐メモリ 1 GB 以内で終わる。

A2 で期待の値を別に計算するのは、四つの経路が同じように誤る形があったためである。

## テスト設計

テストは `tests/adr0155.rs` に置く。
実装の前に、不変条件の表の行ごとのテストを書き、今の版で落ちることを確かめる。
終わらない形があるので、作ったプログラムは子プロセスで動かし、時間は 60 秒、常駐メモリは 1 GB で打ち切る。

| テスト | 確かめること |
| --- | --- |
| `adr0155_i1_i3_a1_instance_context_agrees` | 「利用者のクラス」の表の、文脈を使う行 |
| `adr0155_i2_same_head_instances_are_distinct` | 頭の名前が同じ行、引数が二つのクラス、別々のモジュールの `T` |
| `adr0155_i2_doctest_ambiguous_instance` | ドキュメントテストの式の `E02114` |
| `adr0155_i4_undetermined_type` | 型変数が残っても選べる 2 行の値。型の決まらない参照の `E09008` と位置は、`InstanceTable::select` に型変数を渡す単体テストで補う |
| `adr0155_i5_a5_copy_limits` | 1024 段と 1025 段、`Nest`、1600 段、評価器の 60 回 |
| `adr0155_i6_default_bodies_are_checked` | 型の誤った既定の定義の診断 |
| `adr0155_i7_other_programs_unchanged` | 関数の番号と並びを揃えてから、直前の版の記録と比べる |
| `adr0155_a2_random_instances` | 乱数で作ったプログラム |

## トレードオフ

### 文脈の渡し方

文脈の渡し方として、型ごとの複製と、辞書を引数で渡す案を比べた。
辞書を渡せば、型が大きくなるインスタンスも動き、作る関数の数も増えない。
しかし、辞書を作って渡す変換は今の mCore に無く、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 として、ほかの ADR の後に入る。
複製は、制約を持つ関数の処理をそのまま使えるので、この不具合を先に直せる。
辞書が入った後も、型の増えないインスタンスは複製のまま使う。

### 評価器を変えないこと

評価器を変えずに、ほかの経路だけを直す案は、変更が小さい。
しかし、頭の名前が同じインスタンスと、引数の無いメソッドの誤りが、評価器に残る。
正しいほかの経路と、評価器の結果が分かれることになるので、採らない。

頭の名前が同じインスタンスを、検査で拒む案もある。
誤った値は防げるが、[ADR 0152](0152-use-instances-in-comparison-operators.md) は、`Eq (Box Int)` と `Eq (Box Bool)` の両方を持つ型を受けいれる。
クラスによって規則が分かれるので、採らない。

### 既定のメソッドの検査

既定のメソッドの検査は、今通るプログラムを拒むことがある。
検査をしなければ、本体の参照の型が分からず、文脈を正しく渡せない。
型の誤った定義は、呼べば誤った値になるので、拒むほうがよい。

### 今は動くが、拒まれるようになる形

型を大きくしながら自分を呼ぶ、文脈を持つインスタンスは、今、偶然に動くことがある。
「利用者のクラス」の表の、`g` を使う行がこれに当たる。
正しい型で複製すると終わらないので、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 までは `E09008` で拒む。
同じ仕組みで動くほかの形は誤った値を返すので、偶然に正しい形だけを残すことはしない。

この行を動くまま残す案もある。
インスタンスの選択に使わない型を、複製の鍵から除く案である。
`Box` のメソッドは、`a` に何が入っても同じインスタンスを選ぶので、`a` を除けば複製は一つで済み、`E09008` にならない。
除いてよいかを決めるには、本体から届く全ての参照で、`a` が選択に使われないことを、閉路も含めて調べる処理が要る。
[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 の後は、この処理が無くても動く。
一時の後退を避けるためだけに足す処理になるので、採らない。

### 生成するコードの大きさ

メソッドを型ごとに複製するので、多くの型で使うインスタンスでは、生成するコードが大きくなる。
どれだけ大きくなるかは計っていない。
文脈を使わないプログラムでは、変わらない。

## 参考文献

- [ADR 0054](0054-pass-standard-class-evidence.md)
- [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)
- [ADR 0147](0147-compare-structured-values-natively.md)
- [ADR 0152](0152-use-instances-in-comparison-operators.md)
- [ADR 0154](0154-pass-dictionaries-for-growing-types.md)
- [ADR 0156](0156-use-standard-class-instances-everywhere.md)
