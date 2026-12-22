# ADR 0148: `True` と `False` のパターンを、条件分岐に変換する

Status: accepted-pending

## 文脈

次のプログラムは、評価器では `1` になる。
ネイティブの実行形式は SIGSEGV で止まり、wasm は `0` を出す。

```emet
b :: Bool -> Int
b True = 1
b False = 0

pub main :: Int
main = b (3 == 3)
```

検査とビルドは成功する。
wasm では誤った値が出るだけなので、利用者は誤りに気づけない。

`True` と `False` のパターンは、関数の等式、`case`、組やリストの中など、どこにでも書ける。
この ADR は、このパターンの変換を直し、同じ食い違いをビルドで止めることを決める。

## 調査した事項

調査は 2026-12-22 に、main（`4d3ab5a`）のコードで行った。
行番号は、特に書いたもののほかは、この版のものである。
ネイティブと wasm は、emet `e8d33d3`（mimoid `d05d60e8` を固定）のリリースビルドで作り、aarch64-apple-darwin と wasmtime 50.0.1 で動かした。
評価器と mSSA VM は、`54b5612` のライブラリで動かした。

### 結果

mSSA VM の結果は、どの行でも評価器と同じだった。
wasm の `1` が正しい行は、値がどれでも `False` の枝を選ぶ誤りと、期待する枝が重なっただけである。

| `Bool` の使い方 | `main` の式 | 評価器 | ネイティブ | wasm |
| --- | --- | --- | --- | --- |
| 関数の引数のパターン（文脈の例） | `b (3 == 3)` | `1` | SIGSEGV | `0` |
| `f x` で `x == 3` を `case` に渡し、`True` を `1`、`False` を `0` に分ける | `10 * f 3 + f 4` | `10` | SIGSEGV | `0` |
| `Bool` を返す関数 `t True = False`、`t False = True` | `t (3 == 4) ? 1 : 0` | `1` | SIGSEGV | `1` |
| 組のパターン `f (True, n) = n`、`f (False, n) = 0 - n` | `10 * f (True, 3) + f (False, 4)` | `26` | SIGSEGV | `-34` |
| データ型のフィールドのパターン `f (W True n) = n`、`f (W False n) = 0 - n` | `10 * f (W True 3) + f (W False 4)` | `26` | SIGSEGV | `-34` |
| `f Nothing = 7`、`f (Just True) = 1`、`f (Just False) = 2` | `100 * f Nothing + 10 * f (Just True) + f (Just False)` | `712` | SIGSEGV | `722` |
| リストのパターン `True : xs` で、`True` を数える `f` | `f [True, False, True]` | `2` | SIGSEGV | `0` |
| ほかの引数のパターンと並べた `f True 0 = 5`、`f _ n = n` | `100 * f True 0 + 10 * f False 2 + f True 3` | `523` | SIGSEGV | `23` |
| `x` が真なら `1`、ほかは `0` を返すガード | `10 * f (3 == 3) + f (3 == 4)` | `10` | `10` | `10` |
| データ型のフィールドの `Bool` を取り出し、`x ? n : (0 - n)` で分ける | `10 * f (W True 3) + f (W False 4)` | `26` | `26` | `26` |
| `f (Left x) = x ? 1 : 0`、`f (Right n) = n` | `10 * f (Left True) + f (Right 6)` | `16` | `16` | `16` |

`Bool` でない組み込みの値のパターンは、正しく動いた。

| パターン | `main` の式 | 評価器、ネイティブ、wasm |
| --- | --- | --- |
| `LT`、`EQ`、`GT` を `1`、`2`、`3` に分ける `f` | `100 * f LT + 10 * f EQ + f GT` | `123` |
| `()` を `4` にする `f` と、組の中の `()` を外して `n` を返す `g` | `10 * f () + g ((), 2)` | `42` |
| 文字の `c`、文字列の `s`、負の整数の `i`。リテラルに合えば `1`、ほかは `2` | `1000 * c 'a' + 100 * s ("a" ++ "b") + 10 * i (0 - 1) + c 'b'` | `1112` |

### 原因

`Bool` の値と、`Bool` のパターンが、違う表現を使う。

1. 値の側では、`True` と `False` を生の `1` と `0` にする（`src/compiler/mcore.rs:3162-3168`、`src/compiler/mcore_ir.rs:1755`）。比較の結果も、生の `0` か `1` である。
2. パターンの側では、`True` を番号 `1`、`False` を番号 `0` の構築子とする `Case` を作る（`src/compiler/mcore.rs:2432-2446`）。
3. mimoid は、`Case` の対象をヒープの値とみなし、その番地から構築子の番号を読む。

文脈の例を `--emit mcore-ir` で書き出し、mimoid の `compile --dump-mcore --dump-mssa` で変換の結果を見た。
比較は定数に畳まれ、呼び出しは次の形になる。

```text
App { func: "b", args: [BoolLit(true)], is_tail: true }
```

`b` の先頭は次の形で、引数 `v0` の型は、ヒープの値ではない `Scalar` である。

```text
LoadTag { dst: 5, src: 0 }
ConstInt { dst: 6, val: 1 }
BinOp { dst: 7, op: Eq, lhs: 5, rhs: 6 }
```

`LoadTag` は、番地 `1` を読む。
ネイティブではこの読み込みが SIGSEGV になる。
wasm の番地 `0` と `1` は読める場所なので、そこにある値を構築子の番号として使い、誤った枝を選ぶ。

評価器はこの変換を通らない。
mSSA VM は、`Bool` の値と、名前が `True` か `False` の構築子を比べる枝を持つ（`src/compiler/mssa.rs:2448-2450`）ので、誤りが出ない。

### ほかの型

値の表現とパターンの表現を、組み込みの型ごとに比べた。

| 型 | 値 | パターン | 食い違い |
| --- | --- | --- | --- |
| `Bool` | 生の値 | 構築子の `Case` | ある |
| `()` | 生の値 | 値を見ない（`mcore.rs:2431`） | 無い |
| `Ordering` | 構築子（`mcore.rs:1616-1618`、`byte_text_lowering.rs:674`） | 構築子の `Case` | 無い |
| `Maybe`、`Either`、`NonEmpty`、`Down`、`Fin`、`SNat`、`Vec` | 構築子（`mcore.rs:1614-1627`） | 構築子の `Case` | 無い |
| 整数、`Char`、`String`、`Symbol` | リテラルと同じ形 | リテラルとの比較（`mcore.rs:2448-2472`） | 無い。大きな整数は [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)（提案中）が扱う |
| `Bytes`、`ByteString`、`Text` | バイト列 | 公開した構築子が無い | 無い |

`Maybe` から `Vec` までの行は、`Maybe`、`Either`、リストのほかはコードを読んだだけである。

### Haskell との境界

Haskell との境界では、`Bool` は両側とも生の値なので、受け渡しは正しい。
誤るのは、受け取った後に Emet のパターンで分けるときである。
次の三つを、境界で値を自動で変換する版で、ネイティブと wasm で動かした。
[ADR 0153](0153-keep-haskell-types-distinct.md) の後は、`isPos (Haskell.fromInt 3)` の結果を `Haskell.toBool` に、`3 == 3` を `Haskell.fromBool` に通す。
どちらの関数も `Bool` の生の値を変えないので、パターンの誤りは同じく残る。

`isPos x` は `x > 0` を返す。
Emet の `f` は、`True` を `1`、`False` を `2` に分ける。

| プログラム | 期待 | ネイティブ | wasm |
| --- | --- | --- | --- |
| Haskell の `isPos` の結果を、Emet のパターンで分ける `10 * f (isPos 3) + f (isPos (0 - 3))` | `12` | SIGSEGV | `22` |
| 同じ計算で、`f` の代わりに `? 1 : 2` で分ける | `12` | `12` | `12` |
| Haskell の `toI True = 1`、`toI False = 2` へ渡す `10 * toI (3 == 3) + toI False` | `12` | `12` | `12` |

### 試験が見つけなかった理由

見つけた範囲では、`Bool` のパターンを使う Emet の試験は、型検査と評価器だけを確かめる（`tests/adr0087.rs:97-107`、`tests/adr0092.rs:279-306`）。
ネイティブで `Right True` を分ける試験は、Haskell の中のパターンである（`tests/adr0120.rs:137-139`）。
Haskell のフロントエンドは、`True` と `False` のパターンを構築子と区別して変換する（mimoid `68d88ab` の `languages/haskell/src/lower.rs:1924-1925`）。

## 実装すること

### パターンの変換

`Pattern::Bool` は、照合する値そのものを条件とする `CoreExpr::If` に変換する。

| パターン | 条件が真の枝 | 条件が偽の枝 |
| --- | --- | --- |
| `True` | 照合が成功したときの式 | 照合が失敗したときの式 |
| `False` | 照合が失敗したときの式 | 照合が成功したときの式 |

`Bool` は生の `0` か `1` なので、比較を足さない。
この形は、今も正しく動く `?:` と同じである。
データ型のフィールドから取り出した値も、`?:` と同じく、mimoid が生の値に直す。

等式の引数、`case`、組、リスト、データ型のフィールドのパターンは、どれも `compile_single_pattern` を通るので、この枝の変更だけで直る。

### 食い違いの検査

`mcore-ir` の検査（`FrontendCoreModule` の `validate`、`src/compiler/mcore_ir.rs`）は、`Case` の枝に、フィールドが無く、名前が `True` か `False` に完全に一致する構築子があれば、`E09008` でビルドを止める。
文面は `internal error: Bool matched as a constructor` とする。
利用者のプログラムでは起きないはずの、変換の誤りを見つけるための検査である。

この検査は、import した Haskell のコードを合わせた後のモジュールにも働く（`src/haskell_import.rs:4048`、`src/compiler/mcore_ir.rs:1591`）。
Haskell の `Bool` は構築子の枝にならないので、対象に入らない。
Haskell のモジュールが自分で `data B = True | False` を定義するときも、構築子の名前が `H.True` のようにモジュール名で始まる（mimoid `68d88ab` の `languages/haskell/src/lower.rs:1942`）ので、拒まない。

### ほかの ADR との順序

この ADR は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と [ADR 0147](0147-compare-structured-values-natively.md)（ともに提案中）のどちらとも、実装の順によらずに成り立つ。

- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) は、`Bool` を今と同じ生の値とし、`Prim` と数のリテラルに種別を付ける。この変換は、`Prim` もリテラルも作らないので、種別を要しない。
- [ADR 0147](0147-compare-structured-values-natively.md) は、`Bool` の比較を生の値の比較とし、比較の結果も生の値とする。この変換が前提とする表現と同じである。
- [ADR 0147](0147-compare-structured-values-natively.md) を先に入れると、正しくなった比較の結果を `Bool` のパターンで受けたときに、この誤りがまだ残る。この ADR を先に入れると、パターンは正しくなるが、構造の比較の結果はまだ誤る。

[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) は、ガードが外れたときの続きを変える。
この ADR は、続きの式を受け取って置くだけなので、実装の順は問わない。
ただし、ガードが全て外れて次の等式か枝へ進むプログラムは、この ADR と [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の両方を実装するまで正しくならない。
この ADR だけでは、続きが `MatchFail` のままである（`src/compiler/mcore.rs:2359-2360`）。
`f True n | n > 0 = 1`、`f _ _ = 2` の `f True 0` は、評価器では `2` になるが、mSSA VM では `E04105` で止まった。

条件の値は、`lazy` か Haskell から来たサンクのこともある。
条件を評価するのは、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の実装（PR 197 の `3f1b6f9`、未マージ）が、`If` の条件と `Case` の対象を同じく `Force` で囲む処理である（`src/compiler/mcore/lazy.rs:274-291`）。
このため、この ADR は `Force` を足さない。
[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md)は、同じ処理が扱う値の出どころに、Haskell から来た値を足す。
`lazy` のサンクを分ける行は [ADR 0134](0134-keep-explicit-lazy-thunks.md) の後に、Haskell から来たサンクを分ける行は [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) の後に成り立つ。

誤りが重く、変更が小さいので、ここに挙げた ADR を待たずに実装する。

### 文書

[仕様](../specifications.md)に、`Bool` の値が生の `0` か `1` で、パターンは条件分岐になることを書く。

## 実装しないこと

- `Bool` を構築子の値で表すこと。
- mimoid が、ヒープの値でないものに対する `Case` を拒むこと。
- 名前の無いレコードのパターン。`{ p = 1, q = n }` で分ける関数は、評価器では動くが、ネイティブのビルドが `E09008: unbound variable 'm'` で失敗した。`src/compiler/mcore.rs:2586-2589` が、パターンの中身を見ずに成功とするためである。
- レコードの更新。`src/compiler/mcore.rs:3207-3216` は、更新する値を捨てて、元のレコードを返す。コードを読んだだけで、動かしていない。
- `default_ctors` から `True` と `False`（`src/compiler/mcore.rs:1612-1613`）を消すこと。値もパターンもこの表を引かないので、残しても誤りにならない。
- 同じ値への連続した照合をまとめる最適化。

## 型とデータ構造

新しい型は無い。
`compile_single_pattern` の `Pattern::Bool` の枝の結果だけを変える。

## 不変条件

- I1: 検査を通ったプログラムの `Bool` のパターンは、評価器、mSSA VM、ネイティブ、wasm で同じ枝を選ぶ。ガードが全て外れて次へ進むときは [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の後に、対象が `lazy` のサンクのときは [ADR 0134](0134-keep-explicit-lazy-thunks.md) の後に、Haskell から来たサンクのときは [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) の後に成り立つ。
- I2: 出力する `mcore-ir` に、フィールドが無く、名前が `True` か `False` の構築子の `Case` の枝は無い。Haskell のモジュールが定義した、モジュール名で始まる名前は拒まない。
- I3: `Bool` のパターンを使わないプログラムの `mcore-ir` は、この ADR の前と同じである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `b True`、`b False`、`b (3 == 3)`、`b (3 == 4)` | `1`、`0`、`1`、`0` | I1, I2 |
| `False` の等式を先に書いた `b` | 同じ | I1 |
| `case` で `x == 3` を、`True` は `1`、`False` は `0` に分ける。`x` が `3` と `4` | `1`、`0` | I1 |
| `t True = False`、`t False = True` の `t (3 == 4)` | 真 | I1 |
| `(True, 3)`、`(False, 4)` を分ける関数 | `3`、`-4` | I1 |
| `W True 3`、`W False 4` を分ける関数 | `3`、`-4` | I1 |
| `Nothing`、`Just True`、`Just False` | `7`、`1`、`2` | I1 |
| `[True, False, True]` の `True` を数える | `2` | I1 |
| `[]` の `True` を数える | `0` | I1 |
| `f True 0 = 5`、`f _ n = n` の `f True 0`、`f False 0`、`f True 3` | `5`、`0`、`3` | I1 |
| `g (True \| False) 0 = 5`、`g _ n = n` の `g True 0`、`g False 0`、`g True 3` | `5`、`5`、`3` | I1 |
| `f True n \| n > 0 = 1`、`f _ _ = 2` の `f True 1`、`f False 1` | `1`、`2` | I1 |
| 同じ `f` の `f True 0`（ガードが外れて次の等式へ進む） | `2` | I1（[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の後） |
| Haskell の `isPos x = x > 0` の `isPos 3` と `isPos (0 - 3)` を（[ADR 0153](0153-keep-haskell-types-distinct.md) の後は `toBool` と `fromInt` を通して）、`True` は `1`、`False` は `2` に分ける | `1`、`2` | I1 |
| `Just (lazy (3 == 4))`、`Just (lazy (3 == 3))` を、`Just True` は `1`、`Just False` は `2` に分ける | `2`、`1` | I1（[ADR 0134](0134-keep-explicit-lazy-thunks.md) の後） |
| Haskell の `m x = Just (x > 0)` の `m 3` と `m (0 - 3)` を（[ADR 0153](0153-keep-haskell-types-distinct.md) の後は `toMaybe` を通し、中の値を `toBool` に通して）、同じく分ける | `1`、`2` | I1（[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) の後） |
| 構築子 `True` の枝を持つ `Case` を手で組んだ `mcore-ir` | `E09008` | I2 |
| `Prelude` の `Bool` を隠し、`data B = True \| False` を定義して `case` で分ける Haskell の `pick` を、Emet が import する。`pick 3` と `pick 0` | ビルドが通り、`1` と `2` | I2 |

## 受けいれ条件

- A1: 不変条件の表の I1 の行のうち、ほかの ADR を待たない行が、評価器、mSSA VM、aarch64-apple-darwin、x86_64-unknown-linux-gnu、wasm32-wasip1 で期待のとおりになる。Haskell を使う行は、Haskell を import できるネイティブと wasm で確かめる。
- A2: 手で組んだ `mcore-ir` の行は、`validate` が `E09008` を返す。Haskell の `pick` の行は、ネイティブと wasm で期待のとおりになる。
- A3: I3 の試験が通る。
- A4: 既存の試験が通る。

ほかの ADR を待つ行の試験は、待つ ADR と、この ADR のうち、最後に実装するものに含める。

## テスト設計

`tests/adr0148.rs` に、次の試験を置く。

- `adr0148_i1_bool_patterns_select_the_same_branch`: 不変条件の表。期待は定数で書く。
- `adr0148_i1_haskell_bool_results`
- `adr0148_i2_bool_constructor_alternatives_are_rejected`
- `adr0148_i2_haskell_constructors_named_true_are_accepted`
- `adr0148_i3_other_patterns_are_unchanged`: `Ordering`、`Maybe`、整数、組のパターンを使う一つのプログラムの `mcore-ir` を、保存した期待値と比べる。期待値は、変換を変える前のコミットで書き出し、`tests/fixtures/adr0148/` に置く。
- `adr0148_i1_guard_fallthrough`（[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の後）
- `adr0148_i1_lazy_bool_fields`（[ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) の後）

`main` は、枝ごとに違う整数を返す。
誤った枝を選んだことと、止まったことを、どちらも見つけるためである。

## トレードオフ

`True` と `False` の等式を続けて書くと、同じ値を 2 回調べる。
今の `Case` も、等式ごとに番号を読むので、調べる回数は増えない。

パターンを `1` との比較に変換する案もあった。
リテラルのパターンと同じ関数を使えるが、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の種別が要る。
条件にそのまま使うほうが、命令も少ない。

`Bool` の値を、番号 `0` と `1` の構築子に変える案もあった。
パターンの変換は今のままで済む。
しかし、比較、`&&`、`?:`、ホスト効果、Haskell の値の全てが生の `0` と `1` を使うので、変える範囲が広く、比較のたびに値を作ることになる。

mimoid の `Case` で生の値を受けいれる案もあった。
型が決まらない値では、生の `1` と、即値の `0` を区別できないので、採らない。

## 参考文献

- [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)
- [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)
- [ADR 0147](0147-compare-structured-values-natively.md)
- [ADR 0153](0153-keep-haskell-types-distinct.md)
