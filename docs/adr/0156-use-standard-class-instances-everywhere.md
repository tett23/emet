# ADR 0156: 標準のクラスのインスタンスを、全ての経路で型から選ぶ

Status: superseded-pending {"changes":[{"part":"組み込みのインスタンスの本体、不変条件の表","by":["docs/adr/0157-run-standard-functions-on-every-backend.md"],"kind":"replace","note":"`Map`、`Set`、`Seq` のインスタンスの本体を、E09008 にせずに四つの経路で動かす"}],"depends":["docs/adr/0144-lower-int-and-nat-to-exact-integers.md","docs/adr/0147-compare-structured-values-natively.md","docs/adr/0155-select-class-instances-by-type.md"]}

## 文脈

Emet の利用者は、`Show` や `Semigroup` のような標準のクラスのインスタンスを、自分の型に書ける。
次の `append` は `M 12` を返すはずである。

```emet
data M = M Int

instance Semigroup M where {
  append (M a) (M b) = M (10 * a + b)
}

main = append (M 1) (M 2)
```

しかし、このインスタンスは評価器でしか使われない。
mSSA VM は `E02102` で止まり、ネイティブは異常終了し、wasm は `0` を黙って返す。

評価器も、いつも正しいわけではない。
リストの中の要素を `show` するとき、`mempty` のように引数の無いメソッドを使うとき、`deriving (Functor)` を使うときに、手書きのインスタンスを無視するか、誤った値を返す。

[ADR 0155](0155-select-class-instances-by-type.md) は、利用者が宣言したクラスのメソッドを、検査で決まった型から選ぶことを決めた。
[ADR 0152](0152-use-instances-in-comparison-operators.md) は、`Eq` と `Ord` を決めた。
この ADR は、残りの標準のクラスを、[ADR 0155](0155-select-class-instances-by-type.md) と同じ選び方にする。

次の語を、この ADR で使う。

- **標準のクラス**: 標準ライブラリの `*.emet` が宣言する 35 のクラスから、`Eq` と `Ord` を除いた 33 のクラス。
- **手書きのインスタンス**: 利用者が `instance` で書いた、標準のクラスのインスタンス。
- **導いたインスタンス**: `deriving` で作ったインスタンス。`deriving ... via` を含む。
- **組み込みのインスタンス**: 型検査器が、`Int` やリストなどの型に登録するインスタンスと、標準ライブラリが `instance` で書いたもの。

## 調査した事項

調査は 2026-12-22 に、emet の main（`89b53e9`、mimoid `993e4b2`）のデバッグビルドで行った。
行番号は、この版のものである。
評価器と mSSA VM は、`compile_and_eval` と `compile_and_run_compiled` で動かした。
ネイティブは aarch64-apple-darwin、wasm は wasm32-wasip1 と wasmtime 50.0.1 で動かした。

表の太字は、終了コード 0 で、誤った値を黙って返したことを示す。
「正」は、期待の値になったことを示す。

### 手書きのインスタンス

クラスごとに、メソッドを直接呼ぶプログラムを動かした。

| 形 | 期待 | 評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- | --- |
| `Show` の `show` | `T!` | 正 | `E02102` | **`0`** | **`0`** |
| `Read` の `read` | `7` | **`0`** | `E02102` | SIGSEGV | **`0`** |
| `Enum` の `fromEnum` | `2` | 正 | `E02102` | **`0`** | **`0`** |
| `Bounded` の `maxBound` | `9` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Num` の `abs` | `101` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Real` の `toRational`。値が `7` なら `1` | `1` | 正 | `E02102` | **`0`** | **`0`** |
| `Integral` の `div` | `43` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Fractional` の `recip` | `401` | 正 | `E02102` | SIGSEGV | **`0`** |
| `RealFrac` の `round` | `62` | 正 | `E02102` | **`0`** | **`0`** |
| `Semigroup` の `append` | `12` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Monoid` の `mempty` | `5` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Functor` の `fmap` | `6` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Applicative` の `ap` | `6` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Applicative` の `pure` | `4` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Monad` の `bind` | `6` | 正 | `E02102` | SIGSEGV | **`0`** |
| `MonadFail` の `fail` | `3` | 正 | `E02102` | SIGSEGV | 正 |
| `Alternative` の `alt`。後の引数を返す | `3` | 正 | `E02101` | **`4`** | **`4`** |
| `MonadPlus` の `mplus`。後の引数を返す | `3` | 正 | `E02101` | **`4`** | **`4`** |
| `Foldable` の `foldr` | `15` | 正 | `E02102` | **`0`** | **`0`** |
| `Foldable` の `foldMap`。結果は手書きの `Monoid` | `7` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Ix` の `index` | `5` | `E02101` | `E02102` | **`0`** | **`0`** |
| `Bifunctor` の `bimap` | `24` | 正 | `E04105` | SIGSEGV | **`0`** |
| `Profunctor` の `dimap` | `8` | 正 | `E04105` | **`0`** | **`0`** |
| `Contravariant` の `contramap` | `3` | 正 | `E04105` | SIGSEGV | **`0`** |
| `Comonad` の `extract` | `5` | 正 | `E04105` | **`0`** | **`0`** |
| `Semigroupoid` の `comp` | `4` | 正 | `E04105` | `E09008` | `E09008` |
| `Category` の `cid` | `1` | 正 | `E04105` | SIGSEGV | **`0`** |
| `Arrow` の `arr` | `2` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Show a =>` の関数の中の `show` | `T!` | 正 | `E02102` | **`0`** | **`0`** |
| `Semigroup a =>` の関数の中の `append` | `12` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Functor f =>` の関数の中の `fmap` | `6` | 正 | `E02102` | SIGSEGV | **`0`** |

評価器は、`Read` と `Ix` のほかで正しい。
ほかの経路で正しくなったのは、wasm の `fail` だけである。
これは、`fail` の期待の値が一つめの構築子で、`0` がその値と同じになるためだと推測する。

表の `alt`、`mplus`、`extract`、`contramap`、`bimap` は、組み込みの処理と結果が変わるように書いた。
一つめの引数を返す `alt` のように、組み込みの処理と同じ意味のものは、ネイティブと wasm でもたまたま正しい値になった。

`MonadFix`、`ArrowZero`、`ArrowPlus`、`ArrowChoice`、`ArrowApply`、`ArrowLoop` は動かしていない。
同じ仕組みを通るので、同じ結果になると推測する。

### 書いていないメソッドと、標準ライブラリの関数

| 形 | 期待 | 評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- | --- |
| 既定のメソッド `mconcat` | `35` | `E02114` | `E02102` | SIGSEGV | **`0`** |
| 既定のメソッド `mapConst` | `9` | `E02114` | `E02102` | SIGSEGV | **`0`** |
| 既定のメソッド `succ` | `1` | `E02101` | `E02102` | **`0`** | **`0`** |
| 結果の型で選ぶ `un mempty` | `5` | `E04105` | `E02102` | SIGSEGV | **`0`** |
| `Monoid a =>` の関数の中の `mempty` | `5` | `E04105` | `E02102` | SIGSEGV | **`0`** |
| `Applicative f =>` の関数の中の `pure` | `4` | `E04105` | `E02102` | SIGSEGV | **`0`** |
| 標準の関数 `replace`。本体がある | `8` | `E02114` | `E02102` | SIGSEGV | 異常終了 |
| 標準の関数 `join` | `5` | `E02114` | `E02102` | SIGSEGV | **`0`** |
| 標準の関数 `enumFromTo` の結果の長さ | `3` | `E04104` | `E02102` | SIGSEGV | **`0`** |
| 標準の関数 `mapM`。手書きの `Monad` を使う | `6` | `E02114` | `E02102` | SIGSEGV | **`0`** |

型引数だけが違う `Show (B Int)` と `Show (B Bool)` も、評価器では区別されず、`show (B 1)` が `B Bool` の文字列になった。

`Traversable` のインスタンスは、事実上書けない。
`traverse g (Id x) = fmap Id (g x)` の本体は、`Applicative f` を使うが、検査が `E02114: no instance for Functor f` で拒む。
検査器が、インスタンスの本体を調べるときに、メソッド自身の制約を加えないためである（`src/typesys.rs:14477-14482`）。

### 中の要素

組み込みと導いたインスタンスの中に、手書きのインスタンスを持つ要素を入れた。
評価器も、一つも正しくならなかった。
`foldMap` の期待は、`append (M 1) (append (M 2) mempty)` の値である。

| 形 | 期待 | 評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- | --- |
| `show [T]` | `[T!]` | **`[T]`** | `E02102` | **`0`** | **`0`** |
| `show (Just T)` | `Just T!` | **`Just T`** | `E02102` | **`0`** | **`0`** |
| `data W = W T deriving (Show)` の `show` | `W T!` | **`W T`** | `E02102` | **`0`** | **`0`** |
| `Maybe M` の `append` | `12` | `E02114` | `E02102` | SIGSEGV | **`0`** |
| `(M, M)` の `append` | `12` | `E02114` | `E02102` | SIGSEGV | **`0`** |
| `(M, M)` の `mempty` | `5` | `E04105` | `E02102` | SIGSEGV | **`0`** |
| `(T, T)` の `maxBound` | `9` | `E04105` | `E02102` | SIGSEGV | **`0`** |
| リストの `foldMap`。結果は手書きの `Monoid` | `35` | `E02114` | `E02102` | SIGSEGV | **`0`** |
| リストの `traverse`。手書きの `Applicative` を使う | `6` | `E02114` | `E02102` | SIGSEGV | **`0`** |

### 導いたインスタンス

評価器の `Functor`、`Foldable`、`Traversable` は、フィールドの型を見ない。
`fmap` は最後のフィールドだけに関数を使い、`foldr` と `traverse` は全てのフィールドに使う。
`Functor` と `Foldable` が正しいのは、フィールドの並びがこの決まりに合うときだけである。

| 形 | 期待 | 評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- | --- |
| `Show`。`data W = W Int` | `W 1` | 正 | `E02102` | **`0`** | **`0`** |
| `fmap`。`data W a = W a a` | `23` | **`13`** | `E02102` | SIGSEGV | **`0`** |
| `fmap`。`data P a = P a Int` | `21` | **`12`** | `E02102` | SIGSEGV | **`0`** |
| `fmap`。再帰する `data L a = N \| C a (L a)` | `5` | `E02101` | `E02102` | SIGSEGV | **`0`** |
| `fmap`。`data R a = R (List a)` | `5` | `E02101` | `E02102` | SIGSEGV | **`0`** |
| `foldr`。`W a` | `3` | 正 | `E02102` | **`0`** | **`0`** |
| `foldr`。`P a` | `1` | **`3`** | `E02102` | **`0`** | **`0`** |
| `foldr`。`L a` | `3` | `E02101` | `E02102` | **`0`** | **`0`** |
| `traverse`。`W a` | `23` | 正 | `E02102` | SIGSEGV | **`0`** |
| `traverse`。`P a` | `21` | **`22`** | `E02102` | SIGSEGV | **`0`** |
| `traverse`。`L a` | `5` | `E02101` | `E02102` | SIGSEGV | **`0`** |
| `append`。`deriving (Semigroup) via (Sum Int)` | `3` | 正 | `E02102` | SIGSEGV | **`0`** |

### 組み込みの型

組み込みの型のメソッドも、評価器のほかでは、ほとんど動かなかった。

| 形 | 期待 | 評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- | --- |
| `show 5` | `5` | 正 | 正 | `E09008` | `E09008` |
| `show True` | `True` | 正 | `E02102` | **`0`** | **`0`** |
| `show [1, 2]` | `[1, 2]` | 正 | `E02102` | **`0`** | **`0`** |
| `append "a" "b"` | `ab` | 正 | `E02102` | **`0`** | **`0`** |
| リストの `append` の長さ | `3` | 正 | `E02102` | SIGSEGV | **`0`** |
| `mconcat ["a", "b", "c"]` | `abc` | 正 | `E02102` | **`0`** | **`0`** |
| リストの `fmap` の合計 | `5` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Maybe` の `fmap` | `6` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Maybe` の `ap` | `6` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Maybe` の `bind` | `6` | 正 | `E02102` | SIGSEGV | **`0`** |
| リストの `foldr` | `3` | 正 | `E02102` | **`0`** | **`0`** |
| リストの `traverse`。`Maybe` を使う | `5` | 正 | `E02102` | SIGSEGV | **`0`** |
| `Maybe` の `alt` | `3` | 正 | 正 | 正 | 正 |
| タプルの `bimap` | `24` | 正 | 正 | 正 | 正 |
| `succ 5` | `6` | 正 | `E02102` | **`0`** | **`0`** |
| `abs (0 - 5)` | `5` | 正 | `E02102` | **`0`** | **`0`** |
| `div 7 2` | `3` | 正 | `E02102` | **`0`** | **`0`** |
| `index (1, 5) 3` | `2` | 正 | `E02102` | **`0`** | **`0`** |
| `read "42"` | `42` | 正 | 正 | SIGSEGV | **`0`** |

これは手書きのインスタンスとは別の不足で、メソッドの実装が無いためである。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) が整数の `show` と `div` などを、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) がリストの `Foldable` を実装する。
残りは、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の後に `E09008` になる。

### 原因

mCore への変換は、標準のクラスのメソッドを、組み込みの名前に直して呼ぶ（`src/compiler/mcore.rs:3909-3987`）。
手書きのインスタンスを探す処理は、`method_to_class` にあるメソッドだけに働く（同 4238 行）。
この表には、利用者のクラスのメソッドしか入らない（同 1197 行）。
手書きのインスタンスの本体は変換されるが、どこからも呼ばれない。

評価器は、メソッドの呼び出しで、先に手書きのインスタンスを、値の型の名前で探す（`src/eval.rs:8255-8290`）。
見つからなければ、組み込みの処理に進む（同 8242-8243 行）。

- 引数の無いメソッドと、結果の型で選ぶメソッドでは、値から型が分からない。`main` の署名などから得た型の名前（`target_type_hints`）で補うが、足りない。
- 既定のメソッドは、組み込みの処理で代える。組み込みの処理は、手書きのインスタンスを知らない。
- 組み込みの処理は、要素を値の形で扱う（同 18332 行の `show_runtime_val` など）。

### 標準ライブラリの関数

標準ライブラリの `*.emet` には、標準のクラスの制約を持つ公開の関数が 54 個ある。
このうち 45 個は、署名だけで本体が無い。
`join`、`mapM`、`foldM`、`enumFromTo`、`runWriter`、`Array` の関数などである。
これらは評価器の Rust の処理だけで動き、手書きのインスタンスを使わない。
手書きの `Monoid M` で `Effect.runWriter` を使うと、評価器は `E02114` で止まった。
本体のある 9 個（`replace`、`void`、`asum` など）は、mCore に変換される。

### 使われている数

golem の `d28157602` で git が追う `*.emet` 195 個を数えた。

- 標準のクラスの手書きのインスタンスは、`samples/emet-book/examples/ch07/kind_error.emet` の `instance Functor Int` だけである。これは、検査の誤りを示す例である。
- `deriving (Functor)`、`Foldable`、`Traversable` は無い。`Show` の `deriving` は 14 箇所ある。
- 修飾しない名前で `show`、`append`、`mempty` を使う箇所は無い。`fmap` と `foldr` は 2 箇所ずつある。

このため、手元のコードで結果が変わる箇所は、見つからなかった。

## 実装すること

### インスタンスの選択

標準のクラスのメソッドも、[ADR 0155](0155-select-class-instances-by-type.md) の `InstanceTable` で、検査で決まった型から選ぶ。
表には、手書き、導いたもの、組み込みの全てを入れ、本体の種類を持たせる。
`Eq` と `Ord` のインスタンスも、[ADR 0155](0155-select-class-instances-by-type.md) と [ADR 0152](0152-use-instances-in-comparison-operators.md) のとおり、同じ表に入れる。
型変数が残る参照、同じ名前のクラス、文脈の証拠、メソッドの複製、上限の扱いも、[ADR 0155](0155-select-class-instances-by-type.md) と同じとする。

選んだインスタンスによって、次のとおり処理を分ける。

| 選んだインスタンス | 処理 |
| --- | --- |
| 手書き | 書かれたメソッドの複製を呼ぶ。書いていなければ、既定のメソッドの複製を呼ぶ |
| 導いたもの | 「導いたインスタンス」のとおり作った本体の複製を呼ぶ |
| 組み込みで、手書きに達しない | 今の組み込みの処理を使う。実装の無い経路では、Emet で書いた本体を使う |
| 組み込みで、手書きに達する | Emet で書いた本体の複製を呼ぶ |

「手書きに達する」とは、参照が要る制約のどれかで、選んだインスタンスか、その文脈をたどった先のインスタンスが、手書きであることである。
導いたインスタンスは、それ自身は手書きとみなさず、文脈とフィールドの型をたどる。
参照が要る制約は、次の三つの全てである。

- クラスの引数の制約。`Show (List M)` は、文脈の `Show M` が手書きなら、手書きに達する。
- メソッド自身の制約。リストの `foldMap` は、`Foldable List` が組み込みでも、結果の `Monoid M` が手書きなら、手書きに達する。`traverse` の `Applicative f` も同じである。
- 標準ライブラリの関数の制約。`mapM` の `Monad m` や、`Effect.runWriter` の `Monoid w` が、これに当たる。

クラスの引数だけを見ると、評価器が、リストの `foldMap` を今の組み込みの処理に渡し、手書きの `append` を見つけられない。
型が増えるデータ型でもたどりを終わらせるため、[ADR 0152](0152-use-instances-in-comparison-operators.md) の「構造の比較を使い続ける条件」と同じく、型構築子の名前の集合で決める。
達するとみなしすぎても、遅くなるだけで、結果は変わらない。

### 切り替える場所

組み込みの処理へ進む前に、選んだ結果を見る。

- **mCore**: `class_method_target` の前で選ぶ。組み込みで手書きに達しないときだけ、今の `class_method_target` に進む。この関数は、変えない。
- **評価器**: 読み込みのときに、メソッドの参照ごとに、組み込みの処理で済むかを一度だけ決める。済むなら、今と同じ `BuiltinFn` を参照に置く。済まない参照と、証拠で決まる参照だけが、実行のときに `InstanceTable` を使う。

`builtin_canonical` に進む前に値の型の名前で探す処理は、型の記録が無いドキュメントテストの式だけに残す。
`target_type_hints` を標準のクラスの選択に使うのも、同じ式だけとする。

`append` や `fmap` は関数の名前で、対応する演算子は Emet に無い。
`++` は文字列とリストの連結、`List.map` はリストだけの関数で、どちらもクラスのメソッドではない。
この二つと、算術の演算子は、インスタンスの影響を受けない。

### 既定のメソッド

標準のクラスの既定のメソッドは、標準ライブラリの `*.emet` に書かれた本体を使う。
`mconcat`、`mapConst`、`succ`、`pred` に本体がある。
この本体も、[ADR 0155](0155-select-class-instances-by-type.md) の既定のメソッドと同じく検査し、参照の型を記録する。

次の二つには、既定の本体を足す。
どちらも、`foldr` だけを書いた `Foldable` のインスタンスで使えるようにするためである。

| メソッド | 既定の本体 |
| --- | --- |
| `foldMap` | `foldMap g xs = foldr (\x acc -> append (g x) acc) mempty xs` |
| `foldl'` | `foldr` で要素をリストに集め、`List.foldl'` で先頭から畳む |

`foldMap` と同じ形の関数は、今の評価器で、文字列のリストに使って正しい値になった。
`foldr` には、既定の本体を足さない。

手書きのインスタンスが、既定の本体の無いメソッドを書かずに使ったときは、`E02114` で拒む。
メソッドを直接使う参照は、検査が拒む。

```text
error[E02114]: instance `Foldable Id` does not define `foldr`, which has no default
  --> id.emet:14:8
```

`Foldable t =>` の関数の中の `foldr` のように、制約を通して届くときは、検査では分からない。
そのときは、`t` に `Id` が入る複製を作るときに、ビルドが同じ `E02114` で拒む。
評価器は、そのメソッドを呼ぶときに `E02114` で止まる。
どちらの診断も、メソッドの参照の位置に加えて、型が `Id` に決まった元の呼び出しの位置を示す。

```text
error[E02114]: instance `Foldable Id` does not define `foldr`, which has no default
  --> id.emet:20:12
note: required by this call, where `t` is `Id`
  --> id.emet:14:8
```

拒むのは、そのメソッドを使う参照だけとする。
インスタンスの宣言は拒まない。

### メソッド自身の制約

インスタンスの本体と、既定のメソッドの本体では、メソッドの署名に書かれた制約も成り立つとみなす。
`traverse :: Applicative f => ...` の本体で、`Applicative f` と、その上位の `Functor f` を使えるようにする。

メソッドの参照には、クラスの引数のほかに、メソッド自身の型変数に入る型も記録する。
複製の鍵と証拠には、その型も加える。
利用者のクラスのメソッドも同じ処理を通るので、同じく使えるようになる。

### 組み込みのインスタンスの本体

次の組み込みのインスタンスに、Emet で書いた本体を加える。
置き場所は、`stdlib/Instances.emet` とする。
このモジュールは、利用者には公開しない。

1. 文脈で、要素のインスタンスを使うもの。`Show (List a)`、`Semigroup (Maybe a)`、`Bounded (a, b)`、`Ix (a, b)`、`Arrow (Kleisli m)` など。
2. メソッド自身の制約を使うもの。組み込みの型の `foldMap`、`traverse`、`sequenceA`。
3. `List`、`Maybe`、`Either`、`NonEmpty`、`Identity`、タプル、`Ordering`、`Bool`、`Unit`、`Char`、`String` の、`Show`、`Semigroup`、`Monoid`、`Functor`、`Applicative`、`Monad`、`MonadFail`、`Foldable`、`Traversable`。

1 と 2 は、評価器が手書きのインスタンスに達するときに要る。
3 は、mSSA VM、ネイティブ、wasm に実装が無いので要る。
型検査器が登録していないインスタンスは、増やさない。

`Map`、`Set`、`Seq` などの本体は、それぞれのモジュールの公開の関数で書く。
この関数は、ネイティブと wasm に実装が無いので、二つの経路では `E09008` のままとする。

### 標準ライブラリの関数の本体

標準のクラスの制約を持つ、本体の無い 45 個の関数のうち、41 個に Emet の本体を加える。
残りの 4 個は、`Test.assertEqual`、`assertNotEqual`、`shouldBe`、`shouldNotBe` である。
この 4 個の比較は [ADR 0152](0152-use-instances-in-comparison-operators.md) に従い、失敗の文面は変えないので、本体を足さない。
評価器は、手書きのインスタンスに達するときだけこの本体を使い、達しないときは、今の Rust の処理を使う。
ほかの経路は、いつもこの本体を使う。
`join m = bind m (\x -> x)` のように、クラスのメソッドで書く。
本体が使うメソッドは、次のものだけとする。
手書きのインスタンスがこのメソッドを書いていれば、関数が動く。

| 関数 | 使うメソッド |
| --- | --- |
| `when`、`unless` | `pure` |
| `join`、`bindFlip`、`kleisli` | `bind` |
| `filterM`、`foldM`、`replicateM` | `bind`、`pure` |
| `mapM_`、`sequence_` | `foldr`、`bind`、`pure` |
| `traverse_`、`for_`、`sequenceA_` | `foldr`、`fmap`、`ap`、`pure` |
| `mapM`、`sequence`、`forM`、`for` | `traverse`。`traverse` には、`Monad m` の上位の `Applicative m` を渡す |
| `runWriter`、`execWriter`、`listen` | `mempty`、`append` |
| `enumFromTo`、`enumFromThenTo` | `fromEnum`、`toEnum` |
| `realToFrac` | `toRational`、`fromRational` |
| `gcd` | `rem`、`abs`、`toInteger` |
| `quotRem`、`divMod` | `quot` と `rem`、`div` と `mod` |
| `Array`、`MutArray`、`STArray` の 13 個 | `range`、`index`、`inRange` |
| `subtract`、`lcm` | 算術の演算子 |

`liftA2` と `rangeSize` は、書いていないインスタンスがありうるので使わない。
算術の演算子はクラスのメソッドではないので、`subtract` と `lcm` は、手書きの `Num` や `Integral` を持つ利用者の型では計算できない。
この形は、複製を作るときに `E02114` で拒む。

`Array`、`MutArray`、`STArray` の関数は、添字の計算を `Ix` のメソッドで行い、残りを今の処理に渡す。
`Effect.runWriter`、`execWriter`、`listen` は、`Monoid w` の `mempty` と `append` を引数に受け取る内部の関数に渡す。

### `show` の文字列

`show` の文字列は、手書きのインスタンスに達しない値では変えない。
手書きに達する値では、今の書式の中の、要素の部分だけを、要素のインスタンスの `show` に置き換える。
`Map` のように、今の書式が要素の数だけを示す型では、文字列は変わらない。

構築子のフィールドを括弧で囲むかは、今と同じく、値の形で決める（`src/eval.rs:18383-18398`）。
フィールドを持つ構築子の値なら、手書きの `show` の文字列も括弧で囲む。

| 値 | `show` |
| --- | --- |
| `T`。`show _ = "T!"` | `T!` |
| `[T, T]` | `[T!, T!]` |
| `Just T` | `Just T!` |
| `Just (K 1)`。`show (K _) = "k"` | `Just (k)` |

`emet run` の `main` の結果、REPL の表示、テストの失敗の文面は、`Show` を使わないので変えない。

### 導いたインスタンス

`deriving` の本体は、フィールドの型から、Emet の `instance` の宣言として作る。
作った宣言は、手書きと同じ検査と変換を通す。

正しい本体を作れない `deriving` は、使うかどうかによらず、宣言の位置で拒む。
フィールドの型にインスタンスが無ければ `E02114`、フィールドの形から本体を作れなければ `E02115` とする。
どのクラスにも、この一つの方針を当てる。
Haskell も宣言の位置で拒み、[ADR 0152](0152-use-instances-in-comparison-operators.md) も、`Eq` と `Ord` を宣言の位置で確かめ、`E02114` で拒む。

新しく拒む形は、次の二つである。
どちらも、今は、使わなければ検査を通り、動く。

- `Show`: インスタンスの無いフィールドを持つ型。`data W = W (Int -> Int) deriving (Show)` がこれに当たる。型の引数には `Show a` があるとみなし、自分を含むフィールドは、宣言しているインスタンスで満たす。
- `Functor`、`Foldable`、`Traversable`: 下の表で `E02115` となるフィールドを持つ型。`data P a = P (a -> Int) deriving (Functor)` がこれに当たる。

```text
error[E02114]: cannot derive `Show` for `W`: no instance for `Show (Int -> Int)`
  --> w.emet:3:34
error[E02115]: cannot derive `Functor` for `P`: `a` appears to the left of `->` in field 1
  --> p.emet:1:34
```

`Functor`、`Foldable`、`Traversable` は、最後の型引数 `a` について、フィールドの型ごとに次のとおり作る。

| フィールドの型 | `fmap g` | `foldr`、`foldMap` | `traverse g` |
| --- | --- | --- | --- |
| `a` を含まない | そのまま | 飛ばす | そのまま |
| `a` | `g` を使う | 一つの要素 | `g` を使う |
| `T b1 ... t`。`a` は最後の `t` だけに現れる | `T` の `fmap` を使い、中へ進む | `T` の `foldr` を使い、中へ進む | `T` の `traverse` を使い、中へ進む |
| タプル | 要素ごとに進む | 左から順に進む | 左から順に進む |
| `s -> t`。`a` は `t` だけに現れる | 結果に `fmap` する | `E02115` | `E02115` |
| ほか | `E02115` | `E02115` | `E02115` |

`T` が型引数 `f` なら、`data R f a = R (f a)` の `Functor f` のように、文脈に加える。

`Show` は、構築子ごとに、上の書式の文字列を作る。
手書きに達しない型では、評価器は今の `show` を使い、結果は同じになる。
`Eq` と `Ord` は、[ADR 0147](0147-compare-structured-values-natively.md) と [ADR 0152](0152-use-instances-in-comparison-operators.md) のままとする。

`newtype A = A Int deriving (Semigroup) via (Sum Int)` は、`Sum Int` のインスタンスを選び、構築子を付け外しして呼ぶ。
付け外しは、メソッドの型に沿って作る。
`Generically T` は、`T` のフィールドごとのインスタンスを使う本体を作る。

### 実装の無い組み込み

ネイティブと wasm のビルドで、選んだ組み込みのメソッドに実装も Emet の本体も無ければ、emet が `E09008` で拒む。
診断は、メソッド、型、参照の位置を示す。

```text
error[E09008]: `show` for `Map Int Int` is not supported on this target
  --> main.emet:9:8
```

[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) は、同じプログラムを mimoid で拒むが、位置が分からない。
mSSA VM は、今と同じ `E02102` とする。
拒むのは `main` から届く参照だけとし、`emet check` と評価器は拒まない。

### 段と順序

二つの段に分け、それぞれを別の PR にする。
どちらも [ADR 0155](0155-select-class-instances-by-type.md) の後に実装する。
ほかの ADR を含めて推す順は、[ADR 0155](0155-select-class-instances-by-type.md) の「ほかの ADR との順序」に書く。

| 段 | 内容 | 前提 |
| --- | --- | --- |
| 1 | 選択、手書きのインスタンス、既定のメソッド、メソッド自身の制約、位置を示す `E09008` | [ADR 0155](0155-select-class-instances-by-type.md) |
| 2 | 組み込みの本体、標準ライブラリの関数の本体、導いたインスタンス | 段 1、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)、[ADR 0147](0147-compare-structured-values-natively.md) |

段 1 の後、段 2 の前は、手書きのインスタンスに達する組み込みと標準ライブラリの関数を、評価器では今のまま、mSSA VM、ネイティブ、wasm では拒む。
ネイティブと wasm が黙って誤る形は、段 1 で無くなる。
評価器が黙って誤る形のうち、中の要素と導いたインスタンスは、段 2 まで残る。

[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 が先なら、辞書に入れるメソッドを、この ADR の選択に変える。
後なら、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) が、この ADR の選択を使って辞書を作る。

メソッド自身の型変数も複製の鍵になるので、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の型変数のグラフと辞書に、次の二つを足す。
この ADR の段 1 と、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 1 のうち、後に実装するほうがグラフを、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の段 2 と、この ADR の段 1 のうち、後に実装するほうが辞書を変える。

- **グラフ**: インスタンスのメソッドと既定のメソッドでは、メソッド自身の、制約を持つ型変数も頂点にする。どのインスタンスを使うか分からない参照からは、そのクラスの全てのインスタンスの、同じメソッドの同じ型変数へ辺を引く。辺の種類は、入れる型で決める。
- **辞書**: 自身の制約を持つメソッドは、辞書の中で、自身の制約の辞書を引数に受け取る関数とする。`Traversable t` の辞書の `traverse` は、`Applicative f` の辞書を、ふつうの引数の前に受け取る。

この二つが無いと、`traverse` の本体が、`f` を大きくしながら `traverse` を呼ぶ形を見つけられず、複製が 1024 段の上限まで続く。

段 2 は、[ADR 0152](0152-use-instances-in-comparison-operators.md) の後に実装することを推す。
[ADR 0152](0152-use-instances-in-comparison-operators.md) が後なら、下の表の [ADR 0152](0152-use-instances-in-comparison-operators.md) の行は、その実装が取り込む。
その実装は、中の要素の `show` などを、段 2 のまま残す。

次の決まりを置き換える。

| ADR | 決まり | この ADR の後 |
| --- | --- | --- |
| [ADR 0054](0054-pass-standard-class-evidence.md) | 直接評価器が、一部のクラスのほかのメソッドを、実行時の値から選ぶ | 全ての標準のクラスを、型から選ぶ |
| [ADR 0155](0155-select-class-instances-by-type.md) | 標準のクラスは、評価器だけで使える今の状態を変えない | 全ての経路で使う |
| [ADR 0155](0155-select-class-instances-by-type.md) | メソッド自身の制約を、インスタンスの本体で使えない | 使える |
| [ADR 0152](0152-use-instances-in-comparison-operators.md) | `show` など、ほかのクラスのメソッドを、中の要素で使わない | 使う |

### 文書

[仕様](../specifications.md)の、標準のクラスの節と、制約を持つ関数の降下の段落に、選び方、`show` の書式、`deriving` の決まりを書く。
リリースノートに、次のことを書く。

- 手書きの標準のクラスのインスタンスが、ネイティブと wasm で動く。
- 評価器の、中の要素の `show` と、`deriving (Functor, Foldable, Traversable)` の結果が変わる。
- インスタンスの無いフィールドを持つ型の `deriving (Show)` が `E02114` で、導けない型の `deriving (Functor, Foldable, Traversable)` が `E02115` で、使わなくても拒まれる。直すには、`deriving` からクラスを外すか、インスタンスを手で書く。
- `foldr` だけを書いた `Foldable` のインスタンスで、`foldMap` と `foldl'` を使える。

## 実装しないこと

- `Map`、`Set`、`Seq`、`Text`、`Array` などの、ネイティブと wasm の実装。
- 組み込みのインスタンスを増やすこと。
- `show` に、演算子の優先順位を渡すこと。
- 算術の演算子と `++` を、クラスのメソッドにすること。
- インスタンスが法則を満たすかの検査。
- `deriving` できるクラスを増やすこと。

## 型とデータ構造

```rust
// src/instances.rs（ADR 0155 のファイル）
pub(crate) struct InstanceDecl {
    // ADR 0155 のフィールドに加える。
    body: InstanceBody,
}

pub(crate) enum InstanceBody {
    /// 手書き。書かれたメソッドの名前。
    Written(BTreeSet<String>),
    /// `deriving` から作った宣言。
    Derived(BTreeSet<String>),
    /// 組み込み。`source` は、`stdlib/Instances.emet` に本体があるメソッド。
    Builtin { source: BTreeSet<String> },
}

/// メソッドの参照の、処理の分け方。
pub(crate) enum MethodTarget {
    /// 今の組み込みの処理。
    Builtin(&'static str),
    Copy(CopySource, Evidence),
    /// 実装の無い組み込み。
    Unsupported { method: String, ty: TypeId },
}

impl InstanceTable {
    /// 参照が要る制約の全て（クラスの引数、メソッド自身、関数）のどれかが、
    /// 手書きのインスタンスに達するか。クラスと型構築子の組ごとに覚える。
    fn reaches_written(&self, constraints: &[(ClassId, TypeId)]) -> bool;
}

// src/deriving.rs（新しいファイル）
/// `deriving` から、`instance` の宣言を作る。
fn derive_instance(class: &str, decl: &DataDecl) -> Result<InstanceItem, Diagnostic>;
```

## 不変条件

- I1: 標準のクラスのメソッドの結果は、評価器、mSSA VM、ネイティブ、wasm のうち、拒まない経路の全てで同じである。
- I2: 手書きのインスタンスは、メソッドを直接呼んでも、制約を持つ関数、組み込みのインスタンス、導いたインスタンス、標準ライブラリの関数を通しても使われる。
- I3: 選ぶインスタンスは、検査で決まった型だけで決まる。ドキュメントテストの式だけは、値の型の名前で選ぶ。
- I4: ネイティブと wasm のビルドが成功したら、実装の無い標準のメソッドの呼び出しを含まない。
- I5: 導いた `fmap`、`foldr`、`traverse` は、最後の型引数の型を持つ場所だけに働く。
- I6: 手書きのインスタンスに達しない `show` の文字列は、この ADR の直前と同じである。
- I7: 手書きのインスタンスに達しない組み込みのメソッドの呼び出しは、評価器で、今と同じ組み込みの処理を使う。mCore に今ある組み込みの処理（リストと `Maybe` の `alt`、タプルの `bimap` など）も、同じ本体のままである。

次の表は、段 2 の後の期待である。
「段 1」の列に「済」とある行は、段 1 の後に、同じ期待になる。
「四経路」は、評価器、mSSA VM、ネイティブ、wasm を示す。

| 入力 | 期待 | 段 1 | 不変条件 |
| --- | --- | --- | --- |
| 「手書きのインスタンス」の表の全ての行 | 四経路で、期待の値 | 済 | I1, I2 |
| 「書いていないメソッドと、標準ライブラリの関数」の表のうち、既定のメソッド、結果の型で選ぶ行、`replace` の行 | 四経路で、期待の値 | 済 | I1, I2, I3 |
| 同じ表の、`join`、`enumFromTo`、`mapM` の行 | 四経路で、期待の値 | | I2 |
| 「中の要素」の表の全ての行 | 四経路で、期待の値 | | I2 |
| 「導いたインスタンス」の表の全ての行 | 四経路で、期待の値 | | I1, I5 |
| 「組み込みの型」の表のうち、`read`、`succ`、`index` のほかの行 | 四経路で、期待の値 | | I1 |
| 同じ表の `read "42"` | 評価器と mSSA VM は値、ネイティブと wasm は `E09008` | 済 | I4 |
| 同じ表の `succ 5`、`index (1, 5) 3` | 評価器は値、mSSA VM は `E02102`、ネイティブと wasm は `E09008` | 済 | I4 |
| `traverse g (Id x) = fmap Id (g x)` と書いた `Traversable Id` | 四経路で動く | 済 | I1 |
| 利用者のクラスの、制約を持つメソッド `pick :: Size b => f -> b -> Int` の本体の `size y` | 四経路で動く | 済 | I1 |
| `Show (B Int)` と `Show (B Bool)` を両方使う | 四経路で、それぞれの文字列 | 済 | I3 |
| 手書きの `Show` を持つ `T` の、`Map Int T` の `show` | 評価器は、今と同じ `Map 1`（要素の数）。mSSA VM は `E02102`、ネイティブと wasm は `E09008` | | I4, I6 |
| 手書きの `Monoid M` での `Effect.runWriter` | 評価器で、手書きの `mempty` と `append` の結果 | | I2 |
| `foldr` だけを書いた `Foldable Id` での `foldl'` と、結果が手書きの `Monoid` の `foldMap` | 四経路で、`foldr` から決まる値 | 済 | I2 |
| `foldr` を書かない `Foldable Id` での、直接の `foldr` | 検査の `E02114` | 済 | I2 |
| 同じ `Id` を、`foldr` を使う `Foldable t =>` の関数に渡す | 検査は通る。評価器は実行時、ほかはビルドの `E02114`。診断は、元の呼び出しの位置も示す | 済 | I2 |
| `foldr` だけを書いた `Foldable Id` での `mapM_`。`Maybe` を使う | 四経路で動く | | I2 |
| 手書きの `Num` を持つ型での `subtract` | 評価器は実行時、ほかはビルドの `E02114` | | I4 |
| 使わない `data P a = P (a -> Int) deriving (Functor)` | 検査の `E02115` | | I5 |
| 使わない `data W = W (Int -> Int) deriving (Show)` | 検査の `E02114` | | I1 |
| `data R f a = R (f a) deriving (Functor)` の `fmap`。`f` は `Maybe` | 四経路で動く | | I5 |
| `newtype A = A Int deriving (Semigroup) via (Sum Int)` の `append (A 1) (A 2)` | 四経路で `A 3` | | I1 |
| `show` を使わない関数にだけ、実装の無い組み込みがある。その関数は `main` から届かない | 四経路で動く | 済 | I4 |

## 受けいれ条件

- A1: 不変条件の表の行が、段ごとに期待のとおりになる。ネイティブと wasm は、aarch64-apple-darwin、x86_64-unknown-linux-gnu、wasm32-wasip1 で確かめる。
- A2: 手書き、導いたもの、組み込みを混ぜた型と値を乱数で作る 200 個以上のプログラムの結果が、四経路で一致し、試験の側で計算した期待とも一致する。
- A3: 既存の試験が、期待する値を変えずに通る。
- A4: golem の `*.emet` の `emet check` の診断が、変更の前と後で同じである。
- A5: 次の処理が、[ADR 0152](0152-use-instances-in-comparison-operators.md) の「テスト設計」と同じ手順で計って、直前の版より、許す幅を超えて遅くならない。

| 処理 | 経路 |
| --- | --- |
| 10 万要素の `List Int` の `fmap` と `foldr` | 評価器 |
| `Int` の `show` を 10 万回 | 評価器 |
| `String` の `append` を 10 万回 | 評価器 |
| `Maybe Int` の `bind` を 10 万回 | 評価器 |
| リストの `alt`、タプルの `bimap` を 10 万回 | ネイティブ |

ほかの組み込みのメソッドは、今のネイティブと wasm で正しく動かないので、比べる相手が無い。

## テスト設計

テストは `tests/adr0156.rs` に置く。
実装の前に、不変条件の表の行ごとのテストを書き、今の版で落ちることを確かめる。
作ったプログラムは子プロセスで動かし、時間は 60 秒、常駐メモリは 1 GB で打ち切る。

| テスト | 確かめること |
| --- | --- |
| `adr0156_i1_i2_written_instances` | 33 のクラスのそれぞれの、手書きのインスタンス。調査で動かしていない 6 個も含める |
| `adr0156_i2_defaults_and_library_functions` | 既定のメソッドと、本体を足す 41 個の関数。関数の名前は、標準ライブラリの署名から集め、試験の無いものがあれば落とす |
| `adr0156_i2_elements` | 組み込みのインスタンスの中の要素 |
| `adr0156_i3_selected_by_type` | 結果の型で選ぶメソッドと、`B Int`、`B Bool` |
| `adr0156_i4_unsupported_is_rejected` | `E09008` の文面と位置。届かない関数の行 |
| `adr0156_i5_deriving` | フィールドの型の表の行ごとの、値と `E02115`。インスタンスの無いフィールドの `Show` |
| `adr0156_i6_show_text_unchanged` | 組み込みと導いた型の `show` を、直前の版の記録と比べる |
| `adr0156_i7_builtin_path_unchanged` | 評価器が置く参照の種類と、mCore の関数の本体を、直前の版の記録と比べる |
| `adr0156_a2_random_programs` | 乱数で作ったプログラム |

## トレードオフ

### 組み込みの本体を Emet で書くこと

中の要素の処理には、三つの案がある。

| 案 | 良い点 | 悪い点 |
| --- | --- | --- |
| Emet で本体を書く（採用） | 四経路が同じ本体を使う。文脈の扱いは [ADR 0155](0155-select-class-instances-by-type.md) のまま | 評価器では、組み込みの処理より遅い |
| 評価器の Rust の処理から、要素のメソッドを呼ぶ | 評価器が速い | ほかの経路の実装が別に要る。同じ意味を二度書く |
| 中の要素では、手書きのインスタンスを使わないと決める | 変更が小さい | `show [T]` と `show T` が食い違う。`mconcat` や `foldMap` は、手書きのインスタンスで動かない |

遅くなるのは、手書きのインスタンスに達する型だけである。
その形は、今は誤った値か誤りになるので、速さを比べる相手が無い。
達しない型では、評価器は今の処理を使う。

### 評価器の結果が変わること

`show [T]` と、`deriving (Functor, Foldable, Traversable)` は、評価器の結果が変わる。
今の値は、手書きのインスタンスを無視したもの、型の合わない値、誤りのどれかである。
そのまま残すと、ほかの経路を誤った値に合わせることになるので、直す。

### 導けない型を拒むこと

`data P a = P (a -> Int) deriving (Functor)` と `data W = W (Int -> Int) deriving (Show)` は、今は検査を通る。
使わなければ動くので、宣言で拒むと、動いていたプログラムが止まる。

使う参照だけで拒む案なら、止まるプログラムは無い。
しかし、誤りが宣言から離れた所で見つかり、`Eq` と `Ord` は宣言で拒むので、クラスによって規則が分かれる。
Haskell も宣言で拒む。
手元のコードには、拒まれる形が見つからなかったので、宣言で拒む案を採る。

### 段を分けること

段 1 だけを入れると、ネイティブと wasm の黙って誤る形が無くなり、手書きのメソッドの直接の呼び出しが動く。
段 2 は、書く本体の数が多く、整数の `show` を待つ。
一つにまとめると、黙って誤る形が、その間残る。

### 生成するコードの大きさ

組み込みの本体も、型ごとに複製される。
どれだけ大きくなるかは、計っていない。
使わない本体は、複製されない。

## 参考文献

- [ADR 0054](0054-pass-standard-class-evidence.md)
- [ADR 0086](0086-row-polymorphic-records-and-deriving-via.md)
- [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)
- [ADR 0147](0147-compare-structured-values-natively.md)
- [ADR 0152](0152-use-instances-in-comparison-operators.md)
- [ADR 0154](0154-pass-dictionaries-for-growing-types.md)
- [ADR 0155](0155-select-class-instances-by-type.md)
