# ADR 0157: 標準ライブラリの純粋な関数を、全ての経路で動かす

Status: accepted-pending {"depends":["docs/adr/0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md","docs/adr/0144-lower-int-and-nat-to-exact-integers.md","docs/adr/0146-add-float-and-double-types.md","docs/adr/0147-compare-structured-values-natively.md","docs/adr/0152-use-instances-in-comparison-operators.md","docs/adr/0156-use-standard-class-instances-everywhere.md"]}

## 文脈

`List.length (String.chars "hello")` は、評価器では `5` になるが、ネイティブでは SIGSEGV で異常終了し、wasm では `0` になる。
このプログラムは Haskell の関数を使っていない。
原因は、`String.chars` の処理が評価器にしか無いことである。

同じ形の関数は、`String.chars` のほかにも多い。
標準ライブラリの公開の関数のうち、ネイティブと wasm に処理の無いものは、データを扱うモジュールだけで 376 個ある。
`String`、`List`、`Map`、`Set`、`Char` の多くの関数がこれに当たる。

[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) は、処理の無い関数を呼ぶプログラムを、ビルドのときに拒むと決めた。
その実装は `tett23/emet` の PR 204 で main に入り、黙って誤る形の多くは無くなった。
しかし、`String.chars` や `Map.insert` を使うプログラムは、実行形式にできないままである。
どの関数が使えないかを、利用者が前もって知る方法も無い。

この ADR は、三つのことを決める。
足りない処理を実装する範囲と方法、処理の無い関数を拒む診断、全ての公開の関数を四つの経路で確かめる試験である。

この文書では、次の語を使う。

- **四経路**: 評価器（`compile_and_eval`）、mSSA VM（`compile_and_run_compiled`）、ネイティブ、wasm。
- **本体**: 標準ライブラリの `*.emet` に、Emet で書いた関数の定義。
- **本体の無い関数**: `*.emet` に署名だけがある関数。処理は、コンパイラの Rust のコードにある。
- **IR の補助関数**: コンパイラが mcore-ir に足す関数。[ADR 0114](0114-native-lowering-for-bytestring-and-text.md) が `Text` と `ByteString` のために入れた。

## 調査した事項

調査は、main の `89b53e9` と、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の実装の `bd1d154` のデバッグビルドで行った。
`bd1d154` は、PR 204 で main に入った。
`89b53e9` は mimoid `993e4b2` を、`bd1d154` は mimoid `d1692b9` を使う。
ネイティブは aarch64-apple-darwin、wasm は wasm32-wasip1 を wasmtime で動かした。

### 数え方

公開の関数は、`src/stdlib.rs` の `STD_EXPORTS` から集めた。
登録は 976 件で、同じ関数の別名をまとめると 830 個である。

次の三つを突き合わせて、経路ごとに処理の有無を決めた。

1. `stdlib/*.emet` に本体があるか。
2. ネイティブと wasm に処理があるか。`src/compiler/byte_text_lowering.rs` の名前の表、`src/compiler/mcore_ir.rs` の `lower_mutable_prim`、mimoid `d1692b9` の `BACKEND_BUILTINS`（`crates/mimoid-ir/src/builtins/backend.rs`）を見た。
3. mSSA VM に処理があるか。`src/compiler/mssa.rs` の `resolve_call_target` がたどる三つの表を見た。

| 分類 | 関数 | 本体が無い | ネイティブと wasm に処理が無い | mSSA VM に処理が無い |
| --- | --- | --- | --- | --- |
| データを扱うモジュール | 578 | 499 | 376 | 356 |
| 標準のクラスのモジュール | 112 | 97 | 97 | 91 |
| 入出力と効果（`File`、`Net`、`ST`、`Mut`、`Effect` など） | 62 | 62 | 50 | 62 |
| 試験（`Test` など） | 78 | 78 | 78 | 78 |

`not` は `*.emet` の表では本体が無いが、変換が演算子として扱い、ネイティブと wasm で正しく動いたので、処理の無い数から除いた。
標準のクラスの行は、名前の突き合わせだけの数である。型から選んで動くメソッドも、処理が無い側に数えている。

### 処理の無い関数

次の表は、データを扱うモジュールの関数のうち、ネイティブと wasm に処理の無いものの全てである。

| モジュール | 数 | 関数 |
| --- | --- | --- |
| `String` | 27 | `null` `concat` `intercalate` `split` `lines` `unlines` `words` `unwords` `trim` `toUpper` `toLower` `startsWith` `endsWith` `contains` `replace` `chars` `fromChars` `take` `drop` `reverse` `fromChar` `fromInt` `fromNat` `fromRat` `join` `map` `toNat` |
| `List` | 45 | `scanl` `scanl1` `scanr` `scanr1` `splitAt` `span` `break` `notElem` `lookup` `zip3` `zipWith3` `unzip3` `minimum` `maximum` `sort` `sortBy` `at` `partition` `group` `groupBy` `inits` `tails` `isPrefixOf` `isSuffixOf` `isInfixOf` `stripPrefix` `nubBy` `delete` `deleteBy` `union` `unionBy` `intersect` `intersectBy` `insert` `insertBy` `sortOn` `findIndex` `findIndices` `elemIndex` `elemIndices` `minimumBy` `maximumBy` `unfoldr` `iterateN` `mapMaybe` |
| `NonEmpty` | 14 | `last` `init` `length` `reverse` `map` `foldl1` `foldr1` `minimum` `maximum` `cons` `uncons` `append` `sort1` `group1` |
| `Map` | 30 | 全て |
| `Set` | 22 | 全て |
| `IntMap`、`IntSet` | 15、13 | 全て |
| `Sequence`、`Tree`、`Graph` | 18、6、7 | 全て |
| `Array` | 13 | `denseLength` のほかの全て |
| `Vec`、`Fin`、`Type.Equality` | 18、5、3 | 全て |
| `Char` | 16 | 全て |
| `Int` | 29 | 固定幅の定数、変換、計算の 28 個と `toRat` |
| `Word` | 28 | `fromNat` のほかの全て |
| `Bits` | 14 | 全て |
| `Ratio` | 10 | `add` `sub` `mul` `div` のほかの全て |
| `Text`、`Bytes` | 3、1 | `toLower` `toUpper` `toCaseFold`、`sha256` |
| `ByteString.Char8` | 13 | 全て |
| `Either` | 4 | `partitionEithers` `mapLeft` `fromLeftWith` `fromRightWith` |
| `Function` | 6 | `until` `asTypeOf` `fix` `bracket` `bracketEither` `bracketExcept` |
| `Symbol` | 2 | `name` `fromString` |
| クラスのメソッドとその別名 | 14 | `eq` `compare` `show`、`Maybe.pure` `Maybe.bind` `Maybe.fail`、`ArrowZero` などの 8 個 |

`ByteString` の 46 個と `Text.Encoding` の 3 個には、処理がある。

mSSA VM に無い関数は、この表とほぼ同じである。
違いは、`List.range` と `Array.denseLength` が無く、`Text`、`Bytes`、`ByteString.Char8` の全てと、`Arrow` の 5 個があることである。

### 動かした結果

処理の無い関数のうち 190 個と、本体のある関数のうち 68 個について、小さい呼び出しを一つずつ書いた。
一つのプログラムにまとめて一度だけビルドし、ネイティブは共有ライブラリの関数を一つずつ子プロセスで、wasm は `wasmtime run --invoke` で一つずつ呼んだ。
評価器は、全ての式で期待の値を返した。

処理の無い 190 個の、main での結果は次のとおりである。

| 結果 | ネイティブ | wasm |
| --- | --- | --- |
| 黙って誤った値 | 114 | 184 |
| SIGSEGV | 70 | 0 |
| 期待と同じ値 | 6 | 6 |
| ビルドの誤り | 0 | 0 |

期待と同じ値の 6 個は、処理が正しいのではない。
`Map.size (Map.delete 1 m) + 1` のように、期待の大きさが `0` の式で、処理の無い関数が返す `0` と偶然に合った。

結果が `Int` や `Bool` の関数は、ネイティブでも黙って誤る。
`Char.ord 'a'` は `0`、`String.null ""` は偽、`Bits.bitAnd 6 3` は `0` になった。
結果がリストや `Maybe` の関数は、`0` をポインタとして読み、ネイティブで落ちる。

mSSA VM は、処理の無い関数を呼ぶと `E02102` で止まった。
モジュールごとに一つのプログラムで確かめ、全ての関数では確かめていない。

`bd1d154` は、`String.chars` を呼ぶプログラムを、次の診断で拒んだ。

```text
error[E09008]: unknown builtin 'String.chars' with 1 argument(s)
  --> <mimoid>:1:1
```

位置は、利用者のソースコードを指さない。

### 本体のある関数の誤り

本体のある関数にも、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の実装の後に残る誤りがある。
`bd1d154` で、68 個から、`eq` を呼ぶ `List.elem` と `List.nub` を除いた 66 個を動かした。

| 関数 | 期待 | ネイティブ | wasm |
| --- | --- | --- | --- |
| `List.append [1] [2]` | `[1, 2]` | SIGSEGV | 正 |
| `List.concat [[1], [2]]` | `[1, 2]` | SIGSEGV | 正 |
| `List.concatMap` | `[1, 1]` | SIGSEGV | 正 |
| `List.intercalate [0] [[1], [2]]` | `[1, 0, 2]` | 8 秒で終わらない | 60 秒で終わらない |
| `Bool.bool 1 2 True` | `2` | SIGSEGV | `1` |

残りの 61 個は、ネイティブと wasm で期待の値になった。
main の `89b53e9` では、68 個をまとめた wasm が不正なモジュールになり、wasmtime が読み込みを拒んだ。
`bd1d154` では、`List.elem` と `List.nub` を除いた同じプログラムの wasm は動いた。

リストの四つの原因は、`++` の変換である。
変換は、`++` をいつも `FrontendPrimOp::Append` にする（`bd1d154` の `src/compiler/mcore_ir.rs:2272-2275`）。
mimoid の `Append` は文字列をつなぐ演算で、ネイティブのコード生成は、これを文字列の処理として呼ぶ（mimoid `d1692b9` の `crates/mimoid-native/src/aarch64.rs:6355-6370`）。
`[1] ++ [2]` を直接書いた式も、ネイティブで SIGSEGV になった。
`x : ap xs ys` の形で利用者が書いた連結は、ネイティブと wasm で正しく動いた。

`Bool.bool` の原因は、`Bool` のパターンの変換と推測する。
[ADR 0148](0148-lower-bool-patterns-to-conditions.md) がこれを直す。

### 処理があるのに値が違う関数

`String.length` は、ネイティブと wasm では文字の数ではなくバイトの数を返す。
`String.length "あい"` は、評価器では `2`、`bd1d154` のネイティブと wasm では `6` になった。
mimoid が名前を知っている組み込みなので、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の拒否には当たらない。
`Text.length` は、同じ文字列で `2` を返した。

### 標準ライブラリの構築子

モジュールの名前を付けた標準ライブラリの構築子は、評価器のほかで動かない。

| 式 | mSSA VM | ネイティブか wasm のビルド |
| --- | --- | --- |
| `NonEmpty.NonEmpty 1 [2]` | ``E02102: undefined function `NonEmpty::NonEmpty` `` | `E09008: unbound variable 'NonEmpty::NonEmpty'` |
| `Tree.Node 5 []` | ``undefined function `Tree::Node` `` | `unbound variable 'Tree::Node'` |
| `Vec.Cons 5 Vec.Nil` | ``undefined function `Vec::Cons` `` | 先に `Vec.head` で止まったので、確かめていない |
| `Fin.FS Fin.FZ` | ``undefined function `Fin::FS` `` | `unbound variable 'Fin::FS'` |

このため、`NonEmpty`、`Tree`、`Fin` は、関数の処理を足すだけでは使えない。

### 本体の速さと深さ

10 万要素のリストを `List.map` で変え、`List.foldr` で足す式は、`bd1d154` のネイティブと wasm で正しい値になり、異常終了しなかった。
再帰で書いた本体は、この大きさではスタックを使い切らない。

### mSSA VM の深さとリスト

mSSA VM は、本体と Rust の処理の両方がある関数では、本体を先に選ぶ（main の `src/compiler/mssa.rs:1348`）。
末尾でない呼び出しの深さは 10,000 までで、超えると `E04101` で止まる（同 1566 行、`src/eval.rs:51`）。
リストは連続した配列で、`:` は、作るたびに残りの要素を全て写す（`src/compiler/mssa.rs:2451-2457`）。
このため、`x : append xs ys` の形の本体は、VM では 10 万要素で止まり、短いリストでも要素の数の二乗の時間がかかる。
これはコードからの推測で、動かしていない。

### `String` と `Text` で結果が違う関数

名前か役割の近い関数でも、評価器の結果が違うものがある。
次の表は、`src/eval.rs:14015-14082` と `src/packed/builtins/text.rs:116,288,308` から読み取った。

| 入力 | `String` | `Text` |
| --- | --- | --- |
| `"a\r\nb"` の `lines` | `["a", "b"]` | `["a\r", "b"]` |
| 空の区切りで `"ab"` を分ける | `split` は `["a", "b"]` | `splitOn` は失敗で止まる |
| 空の文字列の `replace` | 全ての文字の間に入れる | 失敗で止まる |

### `++` の型検査

`++` の型検査は、両辺が `String` どうしか、`List` どうしのときと、片方の型がまだ決まっていないときに通す（`src/typesys.rs:10855-10875`）。
署名で型変数と書いた値どうしの `++` は、どれにも当たらず、`E02101` になる。
このため、`app a b = a ++ b` は署名が無ければ通り、`app :: a -> a -> a` と書くと拒まれると推測する。

### CI の今の時間

PR 203、204、202 の CI の、成功した三つの実行（51049878201、51086200754、50968747740）で、ジョブの時間を調べた。

| ジョブ | 時間（秒） |
| --- | --- |
| `rust-integration` の 0、1 | 525 から 722、639 から 1301 |
| `rust-windows` | 1088 から 1159 |
| `rust-test` | 258 から 271 |
| `rust-wasi-core`、`rust-wasi-regressions` | 127 から 196、139 から 167 |

CI の所要時間は、300 秒の予算をすでに超えている。
51086200754 の `rust-integration` の 1 では、最適化を使う `test` プロファイルのビルドだけで 254 秒かかった。

main の `.github` と `scripts` には、`wasmtime` を入れる手順が無い。
`tests/adr0136.rs` の wasm の行は、`wasmtime` が見つからなければ、何も言わずに飛ばす。
したがって、wasm の行は今の CI で動いていないと推測する。

### 確かめていないこと

- x86_64 では動かしていない。
- Haskell の `import` の実装のブランチ `impl/adr-0141` では動かしていない。`89b53e9` との差は `src/compiler/mcore.rs`、`src/compiler/mod.rs`、`src/haskell_import.rs`、`src/typesys.rs` の四つで、mimoid の版は同じなので、`String.chars` の結果も同じと推測する。
- 標準のクラスのモジュールの関数は、この調査では動かしていない。[ADR 0156](0156-use-standard-class-instances-everywhere.md) の表が結果を示す。
- 本体と Rust の処理の両方がある関数で、評価器は、import した名前を Rust の処理に結ぶ（`src/eval.rs:3344-3358`）。`List.append` のようにモジュールの名前を付けた呼び出しでも同じかは、確かめていない。違えば、Rust の処理を先に選ぶように直す。
- 型変数の `++` の二つの形は、動かしていない。確かめるときのマシンの負荷が高く、`emet check` が終わらなかった。
- 処理のある `Text`、`Bytes`、`ByteString` の関数は、3 個だけを動かした。
- 実行形式の大きさと、`emet check` の時間は、計っていない。
- 関数を引数に取る関数に、効果を持つ関数を渡すプログラムは、ネイティブと wasm で動かしていない。

## 実装すること

### 範囲

ネイティブと wasm に処理の無い 376 個を、次のように分ける。

| 扱い | 数 | 関数 |
| --- | --- | --- |
| この ADR で実装する | 284 | 下の行のほかの全て |
| 整数の決定に従う | 63 | `Int` の固定幅の 28 個、`Word` の 28 個、`Bits` の `bitAnd` `bitOr` `bitXor` `shiftL` `shiftR`、`String` の `fromInt` `fromNat`。[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) が実装する |
| クラスのメソッドの決定に従う | 14 | `eq`、`compare` は [ADR 0147](0147-compare-structured-values-natively.md) と [ADR 0152](0152-use-instances-in-comparison-operators.md)、ほかは [ADR 0156](0156-use-standard-class-instances-everywhere.md) |
| 拒むままにする | 15 | `Rat` を使う 12 個（`Ratio` の 10 個、`Int.toRat`、`String.fromRat`）、`bracket` の 3 個 |

`Rat` の関数を拒むのは、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) が、ネイティブと wasm の `Rat` を拒むと決めたためである。
`bracket` の 3 個を拒むのは、後始末の動きが、例外と効果の実装に依存するためである。

mSSA VM では、284 個に加えて、`String.fromInt`、`String.fromNat`、`List.range`、`Array.denseLength`、`Bits` の関数、`Ratio` の関数、`Int.toRat`、`String.fromRat` も動かす。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) などから変える決まりは、「前の決定との関係」に書く。

### 実装の方法

処理の書き方は、次の順に選ぶ。

1. **本体を書く**。リストの再帰、構築子の分解、ほかの関数の組み合わせで書けるものに使う。
2. **IR の補助関数を使う**。文字列やバイト列の中を読むものに使う。
3. **mimoid に組み込みを足さない**。言語に固有の名前を、共通の部品に増やさないためである。

本体を書いた関数でも、評価器は、今ある Rust の処理を使い続ける。
評価器の速さと、`emet test` の時間を変えないためである。

mSSA VM も、この ADR が処理を足す関数と `List.append` では、評価器と同じ Rust の処理を先に選ぶ。
本体を選ぶと、「mSSA VM の深さとリスト」のとおり、長いリストで止まるためである。
今ある本体で動く `List.map` などの選び方は、変えない。
[ADR 0156](0156-use-standard-class-instances-everywhere.md) が本体を足す関数も、[ADR 0156](0156-use-standard-class-instances-everywhere.md) のとおり、VM では本体を使う。

`Text` と `ByteString` は、すでに `src/packed/builtins.rs` の `PackedValue` を通して、評価器と VM で処理を共有している。
この ADR の関数の処理も、同じ形に移す。
VM の値には `Map` などの入れものの形を足し、評価器と同じ `AvlMapNode` を使う。
関数の引数は、`Text.map` などと同じく、`call_packed_callback` で呼ぶ。
比較を使う関数には、[ADR 0152](0152-use-instances-in-comparison-operators.md) が型ごとに作る比較の関数を、引数として渡す。

ネイティブと wasm は、本体か補助関数を使う。
したがって、一つの関数の定義は、評価器と VM の Rust の処理と、ネイティブと wasm の処理の二つになる。

関数を引数に取る関数では、渡された関数を呼ぶ順と回数を、評価器に合わせる。
渡す関数は効果を持てるので、順と回数の違いが結果に出るためである。

モジュールごとの方法は、次のとおりである。

| モジュール | 方法 |
| --- | --- |
| `List`、`NonEmpty`、`Either`、`Function`、`Tree`、`Vec`、`Fin`、`Type.Equality` | 本体 |
| `Map`、`Set` | 本体。下の「`Map` と `Set`」 |
| `IntMap`、`IntSet` | キーを `Int` とした `Map` と `Set` を呼ぶ本体 |
| `Sequence` | 部分木の大きさを持つ平衡木の本体 |
| `Graph` | `IntSet` を使う本体 |
| `Array` | 要素の列は、今ある配列の `Prim` に置く。添字の計算は [ADR 0156](0156-use-standard-class-instances-everywhere.md) の `Ix` のメソッドで行う |
| `String`、`Symbol` | `Text` の補助関数と、同じ形の補助関数 |
| `Char` | `ord` と `chr` は変換、ほかは補助関数。下の「文字の表」 |
| `Bits` の残りの 9 個 | [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) が決めた範囲の検査と、ビットの演算の `Prim` |
| `Bytes.sha256` | 32 ビットの演算の `Prim` で書いた補助関数 |
| `ByteString.Char8` | `ByteString` の補助関数を、文字とバイトの変換で包む |

`String` は `Text` と同じ UTF-8 の表現なので、`String.words` と `Text.words` のように意味の同じ関数は、同じ補助関数を使う。
意味の違う関数は、評価器の `String` の結果を正とし、別の補助関数を作る。
「`String` と `Text` で結果が違う関数」の `lines`、`split`、`replace` が、これに当たる。

### 整数の受け渡し

`Char.ord`、`String.take`、`String.length` などの補助関数は、整数を生の 64 ビットで受け渡す。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の後は、Emet の `Int` が正確な整数になるので、呼び出しの側で変換が要る。
この ADR の補助関数にも、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の「固定幅の値との変換」の表を当てはめる。

段 1 が [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) より先なら、補助関数の表に、引数と結果の整数の種類（個数、添字、作る列の長さ、文字の番号、生の結果）を書いておく。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の実装は、その種類から変換を作る。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) が先なら、段 1 が、初めから変換を入れる。
Emet で書いた本体の整数は、ふつうの `Int` の計算なので、この変換は要らない。

### 整列

`List.sort`、`List.sortBy`、`List.sortOn`、`NonEmpty.sort1` の本体は、[ADR 0146](0146-add-float-and-double-types.md) の「比較と等しさ」が決めた、分割と併合の手順で書く。
段 1 の `List.sortBy` も、初めからこの手順で書く。
比較が全順序なら、[ADR 0146](0146-add-float-and-double-types.md) の前の評価器とも結果が同じである。
比較の関数を呼ぶ順と回数は、[ADR 0146](0146-add-float-and-double-types.md) が評価器を同じ手順に変えるまで、評価器と違ってよい。
呼ぶ順の行と、全順序でない比較の行は、その後の段 2 で確かめる。

### `Map` と `Set`

`Map` と `Set` は、評価器の `AvlMapNode`（`src/containers.rs`）と同じ高さ平衡の木を、本体で書く。
木の型は標準ライブラリの中だけで使い、構築子を公開しない。
木をたどる順と、比較の関数に渡す引数の順も、`AvlMapNode` と同じにする。
[ADR 0146](0146-add-float-and-double-types.md) が、`Map` と `Set` の手順と引数の順を、全ての経路で揃えると決めたためである。

キーの比較には、`compare` を使う。
`compare` の選び方は [ADR 0147](0147-compare-structured-values-natively.md) と [ADR 0152](0152-use-instances-in-comparison-operators.md) に従う。

`Map`、`Set`、`IntMap`、`IntSet`、`Seq` の値の `==` と `compare` は、`toList` の結果を比べる。
木の形は、入れた順で変わるためである。
この五つの型は、ネイティブと wasm でも比べられる型になる。
要素が比べられない型なら、今までどおり `E09008` で拒む。

### 文字の表

`Char.isAlpha` や `toUpper` は、Unicode の表を使う。
評価器は Rust の標準ライブラリの表を使うので、同じ内容の表を補助関数に渡す。

表は、前もって作ったものを `src/compiler/unicode_tables.rs` に置く。
`cargo run --example gen_unicode_tables` が、`rust-toolchain.toml` の Rust の標準ライブラリから、このファイルを作る。
試験は、同じ手順で表を作り直し、置いてある表と違えば落ちる。
Rust の版を上げて Unicode の版が変わったときに、評価器との食い違いを見つけるためである。

`isAlpha` などの分類と、一文字の大文字と小文字は、`char` のメソッドの結果から作る。
表は、範囲の列を文字列の定数として持ち、補助関数が二分探索で引く。
`Text.toCaseFold` は、評価器の表（`src/packed/builtins/text.rs` が使う `case_folding::FOLDS`）を同じ形に直して使う。

一つの文字が複数の文字になる変換（`ß` の大文字など）は、`String` と `Text` では複数の文字にし、`Char` では評価器と同じく最初の文字にする。
前後の文字で結果が変わる変換（語の終わりの `Σ` の小文字）も、評価器に合わせる。
この変換には、大文字と小文字の区別を持つ文字と、判定のときに読み飛ばす文字の、二つの表が要る。
`char` の公開のメソッドには、この分類が無い。
そこで、文字 `c` ごとに、`str::to_lowercase` の結果から分類を求める。

- `cΣ` の `Σ` が `ς` になれば、`c` は、区別を持ち、読み飛ばさない文字である。
- そうでなく、`AcΣ` の `Σ` が `ς` になれば、`c` は、読み飛ばす文字である。
- どちらでもなければ、`c` は、語を区切る文字である。

`Σ` の前で、読み飛ばす文字の次に見つかる文字が区別を持ち、後ろではそうでないとき、`Σ` を `ς` にする。
全ての文字の分類をこの方法で求め、乱数で作った 300,000 個の文字列をこの決まりで変換すると、`str::to_lowercase` の結果と全て一致した（rustc 1.100.0）。

### `++` の変換

ネイティブと wasm では、`++` の変換を、型検査器が記録した型で選ぶ。
mSSA VM は、今の `Concat` のままとする。
VM の `Concat` は、値の形を見て、文字列もリストも正しくつなぐためである（main の `src/compiler/mssa.rs:2442-2449`）。

| 型 | 変換 |
| --- | --- |
| `String` | 今と同じ `Append` |
| `List a` | `List.append` の呼び出し |
| 型変数 | 関数を複製するときに渡す型で選ぶ。決まらなければ `E09008` で拒む。署名の無い関数で現れる |

`List.append` の本体は、`++` を使わず、`x : append xs ys` の形で書く。
今の本体のままでは、自分を呼び続けるためである。
VM は、この本体ではなく Rust の処理を使う。

署名で型変数と書いた値どうしの `++` は、今と同じく、型検査の `E02101` のままとする。

型の記録と複製は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の「数の演算に型を付ける」と同じ仕組みを使う。
先に実装するほうが、仕組みを入れる。

### `String.length`

`String.length` は、`Text.length` と同じ補助関数で、文字の数を返す。
emet は、mimoid の `String.length` の組み込みを使わない。

### 構築子の名前

モジュールの名前を付けた標準ライブラリの構築子を、変換のときに、その型の構築子として解決する。
式とパターンの両方で行う。
mSSA VM、ネイティブ、wasm は、同じ変換を使う。

### 処理の無い関数を拒む診断

emet は、mimoid に渡す前に、処理の無い組み込みを探して拒む。
番号は、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) と同じ `E09008` を使う。
新しい番号は作らない。

```text
error[E09008]: `Ratio.floor` is not supported on this target
  --> main.emet:9:8
```

位置は、利用者のソースコードの中の参照を指す。
標準ライブラリの本体を通して届くときは、利用者が書いた、最初の関数の参照を指す。
文面は、[ADR 0156](0156-use-standard-class-instances-everywhere.md) のメソッドの診断と同じ形にする。
検査は一つにまとめ、先に実装するほうが入れる。

検査は、入口から届く参照を最後まで調べ、拒む参照を、一度のビルドで全て報告する。
報告は、ソースコードの位置の順に並べる。
同じ位置の同じ名前は、一度だけ報告する。
mimoid に渡すのは、拒む参照が一つも無いときだけである。

拒むのは、入口から届く参照だけとする。
`emet check` と評価器は拒まない。
mSSA VM は、今と同じ `E02102` で止まる。
mimoid の拒否は、emet の検査が見落としたときの備えとして残す。

検査に使う「処理のある名前」の一覧は、手で書かない。
変換が終わった後に残った組み込みの呼び出しのうち、mimoid の `is_backend_builtin` が偽を返すものを、処理が無いとみなす。
この関数は、`mimoid::builtins::is_backend_builtin(name, arity)` として公開されている（mimoid `d1692b9` の `src/lib.rs:3`）。

### 全ての関数を確かめる試験

試験の表を `tests/adr0157/cases.tsv` に置く。
行は、関数の名前、式、期待の値である。

試験は、`STD_EXPORTS` の純粋な関数を全て集め、次のどちらかに当てはまらない関数があれば落ちる。

1. 表に、一つ以上の行がある。
2. 除く関数の一覧 `tests/adr0157/excluded.tsv` にあり、理由と、確かめている ADR が書いてある。

このため、標準ライブラリに関数を足すと、行を書くまで試験が通らない。
除く関数は、試験のモジュールの関数と、[ADR 0156](0156-use-standard-class-instances-everywhere.md) の試験が確かめるクラスのメソッドである。
拒むままにする 15 個は、除かずに、期待を `E09008` とした行を書く。
入出力と効果の関数は、`STD_EXPORTS` の `is_effectful` か、モジュールの名前で除く。

関数ごとに、期待の値が `0` でも空でもない行を、一つ以上書く。
処理の無い関数が返す `0` と、区別するためである。

### CI での動かし方

試験は、プルリクエストごとに、新しいジョブ `rust-stdlib` で動かす。
今のジョブには足さない。
`rust-integration` は 300 秒をすでに超え、`rust-test` には 30 秒ほどしか残らないためである。

`rust-stdlib` は、対象で二つに分ける。

| ジョブ | 試験のファイル | 動かすもの |
| --- | --- | --- |
| `rust-stdlib (native)` | `tests/adr0157.rs` | 評価器、mSSA VM、x86_64-unknown-linux-gnu、関数の漏れ、ネイティブの拒否 |
| `rust-stdlib (wasm)` | `tests/adr0157_wasm.rs` | wasm32-wasip1 と、wasm の拒否 |

ビルドには、`rust-wasi-regressions` と同じ `dev` プロファイルを使う。
`test` プロファイルは、ビルドだけで 254 秒かかったためである。
`native-test-targets.sh` に `stdlib-native` と `stdlib-wasm` の分類を足し、`rust-integration` と、`wasi` の分類からは除く。
手元では、aarch64-apple-darwin のネイティブと、wasm32-wasip1 で動かす。

#### プログラムのまとめ方

期待が値の行は、対象ごとに 8 個以下のプログラムにまとめる。
プログラムの `main` は、期待と違う最初の行の番号を返し、全て合えば `0` を返す。
失敗したときと異常終了したときだけ、行を一つずつ別の子プロセスで動かし、誤った関数の名前を全て出す。

期待が `E09008` の行は、対象ごとに一つのプログラムにまとめる。
段 1 の後では、この行は 170 を超える。
試験は、一度のビルドの報告に、全ての行の関数の名前と位置があり、ほかの報告が無いことを調べる。
`Rat` の値は、作らずに関数の引数で受け取る。値を作る式があると、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の `E09002` が先に出ることがあるためである。

乱数の試験の 1,000 個の入力は、対象ごとに 4 個のプログラムにまとめる。

#### `wasmtime`

`rust-stdlib (wasm)` は、wasmtime 50.0.1 を使う。
`scripts/ci/install-wasmtime.sh` が、公式のリリースの `wasmtime-v50.0.1-x86_64-linux.tar.xz` を取り、SHA-256 を次の値と比べてから展開する。

```text
685466455dd42a14774a86c36c8f2e45cbb9bd6d92a850139315df60a75498a5
```

値が違えば、展開せずに失敗する。
`tests/adr0157_wasm.rs` は、`wasmtime` が見つからなければ、飛ばさずに落ちる。
ほかの ADR の、`wasmtime` が無ければ飛ばす試験は、この ADR では変えない。

#### 時間の見積もり

ビルドの時間は、関数の数よりも、一回ごとの固定の分が大きい。
デバッグビルドの emet で、2 個の関数のプログラムの `mcore-ir` への変換は CPU 時間で 8.0 秒、68 個の関数の共有ライブラリのビルドは 8.7 秒だった。

ビルドの回数は、対象ごとに、値の行の 8 回、拒む行の 1 回、乱数の 4 回、ほかの試験の 8 回ほどで、およそ 21 回になる。
一つのジョブの CPU 時間は 180 秒ほど、4 コアでは 50 秒ほどになる。
`dev` プロファイルで似た準備をする `rust-wasi-regressions` は、試験を含めて 139 秒から 167 秒である。
これに足すと、一つのジョブは 190 秒から 220 秒ほどになると推測する。
CI の実行環境では計っていない。

一つのジョブにまとめると 230 秒から 260 秒ほどになり、予算までの余りが小さいので、二つに分ける。
どちらかのジョブが 300 秒を超えたら、そのジョブの表の行を半分に分け、三つめのジョブを足す。

プルリクエストの CI の予算（第 95 百分位で 300 秒、[ADR 0030](0030-lsp-and-ci-performance-budgets.md)）は変えない。
今の超過は `rust-integration` と `rust-windows` によるもので、この ADR では直さない。

### 段と順序

二つの段に分け、それぞれを別の PR にする。

| 段 | 内容 | 前提 |
| --- | --- | --- |
| 1 | 診断、試験、`++`、`String.length`、構築子の名前と、比較も正確な整数も使わない 125 個 | [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) |
| 2 | 残りの 159 個と、mSSA VM の `String.fromInt`、`String.fromNat`、`Bits`、`Ratio` | 段 1、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)、[ADR 0147](0147-compare-structured-values-natively.md)、[ADR 0152](0152-use-instances-in-comparison-operators.md)、[ADR 0146](0146-add-float-and-double-types.md)。`Array` は [ADR 0156](0156-use-standard-class-instances-everywhere.md) の段 2 |

段 1 は、すぐに始められる。
前提の [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の実装は main にあり、main は、`is_backend_builtin` を持つ mimoid `d1692b9` を使う。
[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) のステータスは、`accepted-pending` のままである。

段 2 までの順序は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)、[ADR 0147](0147-compare-structured-values-natively.md)、[ADR 0152](0152-use-instances-in-comparison-operators.md)、[ADR 0146](0146-add-float-and-double-types.md)、[ADR 0156](0156-use-standard-class-instances-everywhere.md) の段 2、この ADR の段 2 とする。
[ADR 0146](0146-add-float-and-double-types.md) と [ADR 0156](0156-use-standard-class-instances-everywhere.md) の段 2 は、どちらが先でもよい。
[ADR 0146](0146-add-float-and-double-types.md) は、整列と `Map` の手順を決めているので、その段 1 を前提とする。
待たずに段 2 を実装すると、全順序でない比較で、評価器とほかの経路の結果が食い違う。

段 1 の 125 個は、次のとおりである。
「比較も正確な整数も使わない」とは、`compare` と `eq` を使わず、64 ビットを超える整数を扱わないことである。

- `List` の、`Eq` と `Ord` の制約の無い 28 個。
- `NonEmpty` の、同じく 10 個。
- `Tree`、`Vec`、`Fin`、`Sequence`、`Type.Equality`、`Symbol` の全て（52 個）。
- `Either` の 4 個と、`Function` の `until` `asTypeOf` `fix`。
- `String` の、`toUpper` `toLower` `fromInt` `fromNat` `toNat` `fromRat` のほかの 21 個。
- `Char` の `ord` `chr` `isDigit` `isHexDigit` `isOctDigit` `digitToInt` `intToDigit`。

段 1 の後、段 2 の関数の行は、期待を `E09008` として表に書く。
段 2 で、期待を値に直す。

### 前の決定との関係

次の決まりを置き換える。
置き換わるのは、段 2 の後である。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と [ADR 0147](0147-compare-structured-values-natively.md) の行番号は、採択の版（コミット `954669f`）のものである。
[ADR 0152](0152-use-instances-in-comparison-operators.md) の行番号も同じ版、[ADR 0156](0156-use-standard-class-instances-everywhere.md) の行番号は、採択の版（コミット `558644e`）のものである。

| ADR | 行 | 決まり | この ADR の後 |
| --- | --- | --- | --- |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 410 | mSSA VM は `Bits` の関数を拒む | 評価器と同じ Rust の処理で計算する。`Integral` は変えない |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 411、482 | ネイティブと wasm は、0144 が挙げた七つの関数のほかの `Bits` の関数を拒む | 今ある残りの 9 個も計算する |
| [ADR 0147](0147-compare-structured-values-natively.md) | 197、221 | `Map`、`Set` などは比べられない型で、処理を足さない | `Map`、`Set`、`IntMap`、`IntSet`、`Seq` は比べられる。`Array` は変えない |
| [ADR 0152](0152-use-instances-in-comparison-operators.md) | 504、611 から 615、646 | `List.sort`、`Map`、`Set` を、VM は `E02102`、ネイティブと wasm は `E09008` で拒む | 評価器と同じ結果になる |
| [ADR 0156](0156-use-standard-class-instances-everywhere.md) | 326、561 | `Map`、`Set`、`Seq` のインスタンスの本体は、処理が無いので `E09008` のまま。`Map Int T` の `show` を拒む | 四経路で動く |

[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) が VM の `Bits` を拒んだ理由は、「今と同じく」だけである。
[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) は、範囲の計算を VM と評価器の同じ Rust の関数で行うと決めたので、VM が `Bits` を計算しても、同じ決まりを保てる。

採択するとき、この四つの ADR のステータスに、それぞれの置き換えを記録する。
本文は変えない。

### ほかの ADR との境目

| ADR | 境目 |
| --- | --- |
| [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) | 固定幅の整数の関数と、`Bits` の範囲の決まりは 0144 が決める。この ADR は、0144 が拒むままにした `Bits` の関数を足す |
| [ADR 0146](0146-add-float-and-double-types.md) | 整列の手順と、`Map` と `Set` の比較の順は 0146 が決める。この ADR は、その手順でネイティブと wasm の処理を書く。浮動小数点数を含む構造を要素やキーにしたときの `E09015` は、0146 と 0147 に従う |
| [ADR 0147](0147-compare-structured-values-natively.md) | 比較の方法は 0147 が決める。この ADR は、入れものの五つの型を、比べられる型にする |
| [ADR 0148](0148-lower-bool-patterns-to-conditions.md) | `Bool.bool` の誤りは 0148 が直す。この ADR の試験が、`Bool.bool` の行で確かめる |
| [ADR 0152](0152-use-instances-in-comparison-operators.md) | `List.sort` や `Map` が使うインスタンスは 0152 が決める。この ADR は、その関数の処理を足す |
| [ADR 0153](0153-keep-haskell-types-distinct.md) | Haskell の `Map` や `Text` は、Emet の型とは別の型である。この ADR の関数は、Emet の型だけを受けとる |
| [ADR 0156](0156-use-standard-class-instances-everywhere.md) | クラスのメソッドと、標準のクラスの制約を持つ関数の本体は 0156 が決める。`Array` の `Ix` を使う 7 個は、0156 の本体が、この ADR の配列の処理を呼ぶ。0156 が「`E09008` のままとする」とした `Map`、`Set`、`Seq` のインスタンスは、段 2 の後に動く |
| [ADR 0158](0158-remove-the-4096-bit-limit-of-exact-numbers.md) | 0158 は採択済みで、実装されると、`String.toNat` が読める数の上限と、上限を超えたときの診断が変わる。上限の値は 0158 が決め、この ADR は、上限の手前の値だけを試験の表に書く。実装されるまでは、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の `2^4096` のままである |

### 文書

[仕様](../specifications.md)に、経路ごとに使えない関数の一覧と、`E09008` の文面を書く。
`String.length` の単位が Unicode のスカラー値であることも、仕様に書く。今の仕様には、単位の記述が無い。
`String.length` がネイティブと wasm で文字の数を返すことを、リリースノートに書く。
変わるのは、`emet build` で作るプログラムだけである。評価器と mSSA VM は、今も文字の数を返す。

## 実装しないこと

- `File`、`Net`、`Process`、`ST`、`Mut`、`Effect` など、入出力と効果の関数。
- `Test` などの試験の関数を、ネイティブと wasm で動かすこと。
- ネイティブと wasm の `Rat`。
- `bracket`、`bracketEither`、`bracketExcept` の、ネイティブと wasm の実装。
- 新しい公開の関数を足すこと。
- 評価器の結果と速さを変えること。
- 今の CI の、300 秒の予算の超過を直すこと。
- ほかの ADR の wasm の試験を、CI で動かすこと。
- `List.map` など、今ある本体で動く関数を、mSSA VM で 10 万要素に使えるようにすること。
- 実行形式の `main` の結果として、`Map` などの値を表示すること。

## 型とデータ構造

`Map` の木は、`stdlib/Map.emet` の中に、公開しない型として置く。

```text
data MapTree k v = MapTip | MapBin Int k v (MapTree k v) (MapTree k v)
```

`Int` は、木の高さである。
ネイティブと wasm では、`Map k v` の値を `MapTree k v` で表す。
評価器と mSSA VM は、`AvlMapNode` の値を持つ。
`Set` は、値を持たない同じ形の木とする。

`src/stdlib.rs` に、試験が関数を集めるための関数を足す。

```rust
/// Every pure standard-library export, one entry per canonical name.
pub fn pure_exports() -> impl Iterator<Item = StdExportSig>;
```

## 不変条件

- I1: `STD_EXPORTS` の純粋な関数は、試験の表か、除く関数の一覧のどちらかにある。
- I2: 試験の表の全ての行で、四経路の結果は、期待の値と同じか、期待に書いた診断である。
- I3: ネイティブと wasm のビルドが成功したプログラムは、処理の無い組み込みを呼ばない。
- I4: 処理の無い関数を拒む `E09008` は、関数の名前と、利用者のソースコードの位置を示す。
- I5: `xs ++ ys` は、リストでも文字列でも、四経路で同じ値になる。
- I6: `String` と `Text` の長さと位置は、四経路で文字を単位とする。
- I7: モジュールの名前を付けた標準ライブラリの構築子は、式とパターンの両方で、四経路で同じ結果になる。
- I8: `Map`、`Set`、`IntMap`、`IntSet`、`Seq` の `==` と `compare` の結果は、値を作った順によらない。
- I9: この ADR が処理を足す関数と `List.append` は、10 万要素のリスト、文字列、`Map` を扱っても、四経路で値を返す。
- I10: 関数を引数に取る純粋な関数が、渡された関数を呼ぶ順と回数は、評価器、ネイティブ、wasm で同じである。`List.sortBy` では、段 2 から成り立つ。
- I11: 拒む参照が二つ以上あるビルドは、その全てを一度に報告する。

次の表の「段」は、期待の値になる段である。
段 2 の行は、段 1 の後では、mSSA VM は `E02102`、ネイティブと wasm は `E09008` になる。

| 入力 | 期待 | 段 | 不変条件 |
| --- | --- | --- | --- |
| `List.length (String.chars "hello")`、`String.chars ""` | `5`、`[]` | 1 | I2 |
| `String.length "あい"`、`String.length ""` | `2`、`0` | 1 | I6 |
| `String.take 1 "あい"`、`String.take 3 "あい"`、`String.take (-1) "あい"` | `"あ"`、`"あい"`、`""` | 1 | I2, I6 |
| `String.split "," "a,b"`、`String.split "," ""`、`String.split "" "ab"` | `["a", "b"]`、`[""]`、`["a", "b"]` | 1 | I2 |
| `String.lines "a\r\nb"`、`Text.lines` に同じ文字列 | `["a", "b"]`、`["a\r", "b"]` | 1 | I2 |
| `String.replace "" "-" "ab"` | `"-a-b-"` | 1 | I2 |
| `[1] ++ [2]`、`[] ++ [2]`、`[1] ++ []`、`"a" ++ "b"` | `[1, 2]`、`[2]`、`[1]`、`"ab"` | 1 | I5 |
| 署名の無い `app a b = a ++ b` を、リストと文字列に使う | どちらも連結になる | 1 | I5 |
| 署名の `app :: a -> a -> a` を付けた、同じ `app` | 型検査の `E02101` | 1 | I5 |
| `List.intercalate [0] [[1], [2]]`、`List.concat []` | `[1, 0, 2]`、`[]` | 1 | I2, I5 |
| `NonEmpty.length (NonEmpty.NonEmpty 1 [2])`、`Tree.rootLabel (Tree.Node 5 [])` | `2`、`5` | 1 | I2, I7 |
| `List.splitAt 0 [1]`、`List.splitAt 1 [1]`、`List.splitAt 2 [1]` | `([], [1])`、`([1], [])`、`([1], [])` | 1 | I2 |
| `Char.ord 'a'`、`Char.chr 97`、`Char.chr (-1)`、`Char.chr 55296`、`Char.chr 1114112` | `97`、`Just 'a'`、`Nothing`、`Nothing`、`Nothing` | 1 | I2 |
| `List.sort []`、`List.sort [2, 1]` | `[]`、`[1, 2]` | 2 | I2 |
| `Map.size Map.empty`、`Map.lookup 1 (Map.singleton 1 5)`、`Map.lookup 2 (Map.singleton 1 5)` | `0`、`Just 5`、`Nothing` | 2 | I2 |
| 1 から 7 を、昇順と降順で入れた二つの `Map` の `==`。評価器は今も真を返す | 真 | 2 | I8 |
| `Map.keys (Map.fromList [(2, 0), (1, 0), (2, 1)])` | `[1, 2]` | 2 | I2 |
| `Char.isAlpha 'あ'`、`String.toUpper "ß"`、`String.toLower "ΑΣ"`、`String.toLower "ΑΣΑ"`、`String.toLower "Α.Σ"` | 真、`"SS"`、`"ας"`、`"ασα"`、`"α.ς"` | 2 | I2 |
| 空のバイト列、55、56、64 バイトの `Bytes.sha256` | 評価器と同じ | 2 | I2 |
| `Bits.popCount 0`、`Bits.popCount (-1)` | `0`、`64` | 2 | I2 |
| 10 万要素の `List.append`、`String.chars`、`Map.fromList` | 長さが 10 万の値 | 1、1、2 | I9 |
| 要素を記録する効果を持つ関数を、`List.scanl`、`List.span`、`List.sortBy` に渡す | 記録が、評価器、ネイティブ、wasm で同じ | 1、1、2 | I10 |
| 比較がいつも `1` を返す `List.sortBy` に、3 個の要素を渡す | 四経路で同じ並び | 2 | I2, I10 |
| `Ratio.floor` と `Ratio.ceiling` を、`main` から届く二つの関数で呼ぶ | 二つの `E09008` | 1 | I11 |
| `Ratio.floor` を呼ぶ `main` | ネイティブと wasm は、`Ratio.floor` と位置を示す `E09008` | 1 | I3, I4 |
| `Ratio.floor` を、`main` から届かない関数だけで使う | ビルドが通る | 1 | I3 |
| `STD_EXPORTS` に、表にも一覧にも無い関数を足す | 試験が落ち、その名前を示す | 1 | I1 |

`Ratio.floor` の行で `Rat` の値を作る式は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の `E09002` が先に出ることがある。
どちらの診断でも、ビルドは止まる。

## 受けいれ条件

- A1: 試験の表の全ての行が、段ごとに期待のとおりになる。評価器、mSSA VM、x86_64-unknown-linux-gnu、wasm32-wasip1 は CI の `rust-stdlib` で、aarch64-apple-darwin は手元で確かめる。wasm の行は、CI で一つも飛ばさない。
- A2: 乱数で作った入力 1,000 個で、`String`、`List`、`Map`、`Set` の関数の結果が、四経路で同じになる。
- A3: 全ての Unicode の文字で、`Char` の 16 個の関数の結果が、評価器とネイティブで同じになる。
- A4: 10 万要素の `Map.fromList` と `List.sort` の時間が、1 万要素の時間の 20 倍を超えない。ネイティブで確かめる。
- A5: 評価器の試験の期待の値を変えずに、今ある試験が通る。
- A6: `rust-stdlib` の二つのジョブが、それぞれ 300 秒以内に終わる。CI 全体の [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算は `bin/budget-check` で確かめ、満たさないことは issue で追う。今の超過が残る間は、CI 全体の予算は満たさない。
- A7: 段ごとに、変更の前と後の、実行形式と wasm の大きさ、ビルドの時間、`emet check` の時間を、`docs/benchmarks/` に記録する。対象は、`main = 1`、`String.words`、`Map.insert`、`Char.toUpper` を使う四つのプログラムである。前の版がビルドできないプログラムは、後の値だけを記録する。`main = 1` の大きさは、変更の前と同じである。
- A8: `bin/budget-check` の LSP の行が、予算を満たす。標準ライブラリの本体が増えると、解析と検査の時間が増えうるためである。

## テスト設計

テストは `tests/adr0157.rs` に、wasm で動かすものは `tests/adr0157_wasm.rs` に置く。
二つのファイルは、行の表と、プログラムを作る処理を共有する。
下の表のうち、wasm で確かめるテストは、二つめのファイルにも同じ名前で置く。
実装の前に表の行を書き、今の版で落ちることを確かめる。
作ったプログラムは子プロセスで動かし、時間は 60 秒、常駐メモリは 1 GB で打ち切る。

| テスト | 確かめること |
| --- | --- |
| `adr0157_i1_every_pure_export_is_listed` | 関数の漏れと、除く理由の書き漏れ |
| `adr0157_i2_a1_table_agrees_on_every_backend` | 表の全ての行 |
| `adr0157_i3_i4_unsupported_is_rejected` | `E09008` の文面と位置。標準ライブラリの本体を通るとき、届かないとき |
| `adr0157_i5_list_and_string_append` | `++` の行と、型変数の `++` |
| `adr0157_i6_lengths_count_characters` | 1 から 4 バイトの文字と、その混ざった文字列 |
| `adr0157_i7_qualified_constructors` | 標準ライブラリの全ての公開の構築子の、式とパターン |
| `adr0157_i8_container_equality` | 入れる順と、消す順を変えた値の比較 |
| `adr0157_i9_large_inputs` | 10 万要素の行 |
| `adr0157_i10_callback_order` | 渡した関数を呼ぶ順と回数。利用者の効果のハンドラーで記録する。mSSA VM は、ハンドラーを変換できず、処理を評価器と共有するので、動かさない |
| `adr0157_i2_unicode_tables_are_current` | 置いてある文字の表が、作り直した表と同じこと |
| `adr0157_i11_all_unsupported_are_reported` | 拒む行をまとめたプログラムの報告 |
| `adr0157_a2_random_inputs` | 乱数の入力。シード値を固定する |

A3、A4、A7 は、時間がかかるので、CI の毎回の試験には入れず、`scripts/bench/` のスクリプトで動かす。
`#[ignore]` を付けた試験にしないのは、[ADR 0102](0102-test-skip-zero-budget.md) が、飛ばす試験を 0 件と決めたためである。

## トレードオフ

### Emet の本体と IR の補助関数

処理を足す方法には、三つの案がある。

| 案 | 良い点 | 悪い点 |
| --- | --- | --- |
| 本体を Emet で書き、文字列の中を読むものだけ補助関数にする（採用） | ネイティブと wasm が同じ定義を使う。読んで確かめやすい | 評価器と mSSA VM の Rust の処理と、定義が二つになる |
| 全てを IR の補助関数で書く | 変換の結果を細かく決められる | `Map` のような木を、IR の構造体で書くことになる |
| mimoid に組み込みを足す | 速くできる | aarch64、x86_64、wasm の三つに書く。ほかの言語に要らない名前が、共通の部品に増える |

定義が二つになる害は、三つの試験で抑える。
I1 が関数の漏れを、A2 が値の違いを、I10 が渡された関数を呼ぶ順の違いを見つける。

### mSSA VM で本体を使うこと

mSSA VM も本体を使えば、VM の試験で本体の誤りを見つけられ、VM に処理を足さずに済む。
この案は採らない。
VM の深さの上限とリストの表現のため、今動く `List.append` も、長いリストで止まるようになる。
VM の上限と表現を変える案は、VM の全ての計算に影響するので、この ADR では扱わない。

### 評価器も本体を使うこと

評価器の Rust の処理を消し、本体だけにすれば、定義は一つになる。
この案は採らない。
`emet test` と REPL が遅くなり、評価の段数の上限に当たるプログラムが変わるためである。

### 実装せずに拒むだけにすること

[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) の拒否だけでも、黙って誤る形の多くは無くなる。
この案は採らない。
`String.chars` も `Map` も使えない実行形式では、Emet で書けるプログラムが限られるためである。
`++` と `String.length` の誤りは、拒否だけでは直らない。

### 段 2 を待たせること

`Map` を先に実装し、キーを `Int` と `String` に限る案もある。
この案は採らない。
比較の仕組みを [ADR 0147](0147-compare-structured-values-natively.md) と別に作り、後で捨てることになるためである。

### 生成するコードの大きさ

`Map` や文字の表を使うプログラムは、実行形式が大きくなる。
使わないプログラムには、届く関数だけを入れる今の仕組みで、入らない。
大きさは、実装の前には計れないので、上限は決めず、A7 で記録する。

## 参考文献

- [ADR 0114: ByteString、Bytes、Text、および Text.Encoding 組み込み演算のネイティブと Wasm 向け IR 降下](0114-native-lowering-for-bytestring-and-text.md)
- [mimoid ADR 0163](https://github.com/tett23/mimoid/blob/main/docs/adr/0163-reject-unknown-builtins-and-abort-on-match-failure.md)
