# ADR 0146: 浮動小数点数の型 `Float` と `Double` を加える

Status: superseded-pending [{"part":"Haskell の境界","by":["docs/adr/0153-keep-haskell-types-distinct.md"],"kind":"replace","note":"Double と Float を自動で対応させず、std::Haskell の関数で変換する"}]

## 文脈

Emet の数の型は、正確な数の階層 `Nat <: Int <: Rat` だけである。
[ADR 0001](0001-language-core-syntax-and-evaluation.md) は、浮動小数点数を言語仕様から除いた。
[ADR 0007](0007-standard-library-and-independent-runtime.md) は標準ライブラリから、[ADR 0043](0043-expand-prelude-from-haskell-and-std.md) は `Prelude` から、それぞれ浮動小数点数を除いた。

この決定は、組版システムの一部だった Emet には合っていた。
しかし、指示者は、Emet を汎用言語にするので `Float` と `Double` を載せると決めた。
数値計算、グラフィックス、測定値の処理では、計算の費用が桁数とともに増える `Rat` は使いにくい。

Haskell の import も、この型を必要とする。
今は Haskell の `Double` を Emet の `Rat` に対応させていて、検査を通ったプログラムが誤った値を返す。
[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md)は、この誤りの修正を別の ADR に任せている。

この ADR は、IEEE 754 の binary32 を `Float`、binary64 を `Double` として加える。
名前と振る舞いは Haskell に合わせる。
Emet は Haskell のモジュールを import するので、同じ名前の型と関数が違う値を返すと、利用者を混乱させるためである。
合わせない点は、理由とともに「Haskell との違い」の節に示す。
既存のプログラムの意味は変えず、同じプログラムが全ての実行経路で同じ結果を返すようにする。

## 調査した事項

調査は 2026-12-22 に行った。
コードは emet `4d3ab5a` と mimoid `68d88ab` を読んだ。
Emet の振る舞いは、[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) と同じ emet `e8d33d3` のリリースビルドで確かめた。

### 今の Emet の数

1. 小数点か指数を持つリテラルは、期待される型によらず `Rat` になる（`src/typesys.rs:9074`、`src/cst.rs:3074-3081`）。`emet repl` で `:type 1.5` は `1.5 :: Rat`、`show 1.5` は `"3/2"`、`1e3` は `1000` になった。
2. 算術演算子の型は、両辺の階層の大きいほうで決まる。`/` の結果はいつも `Rat` である（`src/typesys.rs:10851-10866`）。型クラスは関与しない。
3. 固定幅の整数は、算術演算子で同じ型どうしか `Nat` とだけ混ぜられる（`src/typesys.rs:10887-10923`）。
4. 期待される型は、関数の引数、三項演算子の枝、`case` の枝などには渡るが、演算子の両辺、リスト、タプルには渡らない（`src/typesys.rs:8868-9058,9192-9235`）。
5. 式に型の注釈を付ける構文は無い。`(1.5 :: Rat)` は `E01009` になった。`1.5d` のような接尾辞は、字句としては数に含まれ（`grammar/Emet.hpeg:889`）、`E01014` で拒まれた。
6. `Float` と `Double` を使うプログラムは、今は拒まれる。`pub main :: Double` は `E02102` になった。`tests/adr0007.rs:152-168` も、拒むことを確かめている。利用者は、同じ名前のデータ型を自分で定義できる。`pub data Double = D Int` は検査を通った。
7. 篩型の検査は、条件の式の型を見ない。`x > 0` が偽の枝では、`x <= 0` を仮定に加える（`src/typesys.rs:5089-5113,8960-8975`）。`x` が NaN のとき、この仮定は誤りになる。
8. `Ratio.round` は、ちょうど半分の値を 0 から遠いほうへ丸める。`emet repl` で `Ratio.round 2.5` は `3`、`Ratio.round 3.5` は `4` になった。
9. 数のリテラルは、型変数の場所には書けない。`Nat` と型変数は統一できず、`E02101` になる（`src/typesys.rs:10871-10885`）。`Fractional a =>` の関数の中の `x / 2` は、このために拒まれると読める。

### 今の実行経路

1. 木構造の評価器と mSSA VM は、値に付いた型の印を見て演算を選ぶ（`src/eval.rs:18194-18268`、`src/compiler/mssa.rs:2262-2345`）。
2. mCore への変換は、演算子をオペランドの型を見ずに一つの演算に写す（`src/compiler/mcore.rs:3331-3370,4156-4174`）。`ByteString` と `Text` の比較だけは、式の形から型を推し量って区別する。
3. そのため、ネイティブの構造の比較は値を見ない。`[1,2] == [1,2] ? 1 : 0` は、aarch64-apple-darwin の実行形式で `0` になった。
4. 型検査は、クラスの制約を持つ関数の参照ごとに、型変数に入る型を記録する（`src/typesys.rs:1401-1412`）。mCore への変換は、その型ごとに関数の複製を作る（`src/compiler/mcore.rs:639-700`）。
5. ネイティブと wasm は `Rat` を表せない。`emet check` も、`3/2` になるリテラルを `E09002` で拒んだ。
6. ネイティブと wasm の `Int` は 64 ビットで桁あふれする。[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)（提案中）は、これを正確な整数に直し、演算子の位置ごとにオペランドの型を記録する。
7. `main = compare 7 4 > 0` は、aarch64-apple-darwin の実行形式で偽になった。検査とビルドは成功した。`compare` は、クラスの型が記録されたときだけ型ごとの関数に写り（`src/compiler/mcore.rs:3799-3814`）、`Int` の `Ord` はその記録の対象に無い（`src/typesys.rs:1576-1593`）。原因はこの点と、未解決の組み込みを `0` にする振る舞い（[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)）だと推測する。
8. `mcore-ir v2` の直列化は、`FloatLit`、値型 `Float64`、`FAdd` から `FRound32` までの演算を既に持つ（`src/compiler/mcore_ir.rs:127-144,287,3413-3428`）。Lean のモデルも、このタグの範囲を既に含む（`formal/McoreIr.lean:623-658`）。

### mimoid の浮動小数点数

1. mimoid は、binary64 の四則、`FNeg`、`FAbs`、`FSqrt`、比較、`IntToFloat`、`FloatToInt`、`FRound32` を、aarch64、x86_64、wasm で実装している（`crates/mimoid-native/src/aarch64.rs:5909-5937,6281-6310`、`crates/mimoid-native/src/x86_64.rs:6143-6175,6554-6610`、`crates/mimoid-wasm/src/wasm/codegen.rs:555-582,1057-1072`）。
2. binary32 の値型は無い。`FRound32` は、binary64 の値を binary32 に丸め、binary64 に戻す。
3. `FloatToInt` は、範囲の外の値と NaN で、使う命令が経路ごとに違う。aarch64 は `fcvtzs`、x86_64 は `cvttsd2si`、wasm は `i64.trunc_f64_s` である（上の 1 の箇所）。
4. 型の分からない位置の binary64 は、`TAG_BOXED_F64` の箱に入れる（`crates/mimoid-ir/src/mssa/mod.rs:70`、`tett23/mimoid ADR 0053`）。Haskell の `Double` も、この表現を使う（`languages/haskell/src/lower.rs:18-19`）。
5. mimoid の Haskell の `Prelude` は、`type Float = Double`、`type Rational = Double` と定義する（`languages/haskell/lib/Prelude.hs:22,24`）。型の別名は展開される（`languages/haskell/src/infer.rs:865-876`）ので、Emet は Haskell の `Float` を `Double` と区別できない。

### 丸めと表示

1. binary32 の計算を binary64 で行い、最後に binary32 へ丸めても、直接計算した値と一致した。C のプログラムで、乱数の 3 億組の `+`、`-`、`*`、`/` と平方根を比べ、不一致は 0 件だった。このうち 36,423,586 件は、結果が非正規化数だった。
2. 整数から binary32 への変換は、同じ方法では正しくない。`9007199791611905` は、直接変換すると `9007200328482816` になり、binary64 を経由すると `9007199254740992` になった。
3. 最短の十進表現は、処理系によって違うことがある。`1e23` は、Rust と Python では `1e23` に当たる桁になり、GHC では `9.999999999999999e22` になった。
4. この違いは、隣の値とのちょうど中点を候補に入れるかどうかで説明できる。中点を除いて最短の桁を選ぶ Python のプログラムの出力は、GHC の `show` と、`Double` の 22,716 個と `Float` の 20,289 個の値で全て一致した。値は、2 の冪、10 の冪、乱数のビット列である。
5. WebAssembly の仕様は、演算が返す NaN の符号とペイロードを一つに決めない。
6. Rust の標準ライブラリは、`sin` などの精度が、プラットフォーム、版、実行の中の呼び出しごとに違いうるとする。

### Haskell の振る舞い

GHC 9.14.1（aarch64-apple-darwin）で、1 から 8、10、11 のプログラム、14、15 のプログラムを `-O0` と `-O1` で、9、12、13 のプログラムを `-O0` で動かした。
二つの段階で結果が違ったものは、その項目に両方の値を示す。
次の `n` は `0 / 0`、`i` は `1 / 0` である。

1. `compare n 1`、`compare 1 n`、`compare n n` は、どれも `GT` になった。`==`、`<`、`<=`、`>`、`>=` は、どれも `False` になった。
2. `max n 1` は `NaN`、`max 1 n` は `1.0`、`min n 1` は `1.0`、`min 1 n` は `NaN` になった。`max (-0.0) 0` は `0.0`、`max 0 (-0.0)` は `-0.0` になった。
3. 構造の比較は、型によって違った。リストの `[n]` と `[1]` では `<` と `>` がどちらも `True`、組の `(n,1)` と `(1,1)` では `<=` と `>=` がどちらも `True` になった。`compare` は、どちらも `GT` になった。Haskell 2010 Report の `Ord` の既定の定義は、四つの演算子を `compare` から導く（9 章）。
4. `sort [3,n,1,2]` は `[1.0,2.0,3.0,NaN]`、`sort [2,1,n,0]` は `[1.0,2.0,NaN,0.0]` になった。`Data.Map` では、キーに入れた NaN を `lookup` で見つけられなかった。
5. `round` は、`0.5`、`1.5`、`2.5`、`-2.5` を `0`、`2`、`2`、`-2` にした。
6. `toRational n` は `3 * 2^1023`、`toRational i` は `2^1024` になった。`round`、`truncate` も、`Integer` を返すとき同じ値になった。`Float` では `3 * 2^127` と `2^128` になった。`properFraction` の小数部は、`-0.0`、NaN、無限大のどれでも `0.0` になった。
7. `realToFrac` で NaN を `Double` から `Float` に変えると、`-O0` では `Infinity`、`-O1` では `NaN` になった。`Float` の `0.1` を `Double` に変えると、`-O0` では `0.10000000149011612`、`-O1` では `0.1` になった。`realToFrac (3 :: Int) :: Double` は `3.0` になった。
8. `readMaybe` は、`1E3`、`0x10`、`0X1F`、`0o17`、`0O17`、`0b11`、`0B11`、`- 1.5`、`(-1.5)`、`( ( 2 ) )` を読み、`1.`、`.5`、`+1`、`1_0`、`-(1.5)`、`0x1p3`、`nan` には `Nothing` を返した。`1e400` は `Infinity`、`-0` は `-0.0` になった。ソースのリテラル `1e400` も `Infinity` になった。
9. `[a..c]` と `[a,b..c]` の `k` 番目の要素は、調べた 8 組の全てで `a + k * d` と一致した。`d` は刻みで、列は `c + d / 2` を越える前に終わる。`[0,0.1..1]` の 7 番目の要素は `0.6000000000000001` になった。`k` は、その浮動小数点数の型で 1 ずつ増える。`[0..1.7e7 :: Float]` と `[0,1..1.7e7 :: Float]` は、`16777216.0` から先へ進まず、終わらなかった。`[1e16..1e16+4]` は、同じ値を含む 6 個の要素で終わった。
10. `encodeFloat` は、`2^53 + 1` を `2^53` に、`2^53 + 3` を `2^53 + 4` に丸めた。`decodeFloat` は、NaN と無限大にも整数の組を返した。`decodeFloat 5.0e-324` は `(4503599627370496,-1126)` になった。`encodeFloat (-1) (-1080)` は、`-O0` では `-0.0`、`-O1` では `0.0` になった。
11. `1 ** n` と `(-1) ** i` は `1.0`、`atan2 i i` は `NaN` になった。FDLIBM 5.3 の `e_pow.c` は、この二つの冪を NaN とする。
12. `Float` の `logBase 2 21` は `4.392318` になった。`Double` で計算してから丸めると `4.3923173` になる。`Float` の `log` の結果を `Float` で割ると、調べた 7 組の全てで GHC と一致した。
13. `Float` の `atan2 1 6` は `0.16514869` になった。`1 / 6` を `Float` で計算し、`Double` の `atan` に渡して丸めると `0.16514868` になる。同じ方法で、ほかの 6 組は GHC と一致した。
14. `min (Down n) (Down 1)` は `Down 1.0`、`max (Down (-0.0)) (Down 0.0)` は `Down 0.0` になった。
15. 結果を `Int` で受けると、64 ビットに収まる値になる。`truncate 1e20` は `7766279631452241920`、`round i` は `-O0` では `0`、`-O1` では `9223372036854775807` になった。

## 実装すること

### 実装の段

実装は三つの段に分ける。
各段は、それだけで使える状態にして取り込む。

| 段 | 使えるようになるもの | 前提 |
| --- | --- | --- |
| 1 | `Float` と `Double` の型、リテラル、演算、比較、型クラスのインスタンス、変換、表示、読み取り、平方根を、全ての実行経路で使う。Haskell の `Double` を正しく受け渡す | [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)（`accepted-pending`）、[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md)、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)（提案中）、`tett23/mimoid ADR 0170`（提案中） |
| 2 | Haskell の `Float` を Emet の `Float` として受け渡す | `tett23/mimoid ADR 0169` |
| 3 | 冪の演算子 `**`、指数、対数、三角関数と、型クラス `Floating`、`RealFloat` | 段 1 |

段 1 が [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) を前提にするのは、未実装の組み込みが `0` に変わらず、ビルドで拒まれるようにするためである。
[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) は、Haskell の境界で値を変換し、渡せない型を拒む土台になる。

### 型

`Float` は binary32、`Double` は binary64 の値の型とする。
どちらも、`Nat <: Int <: Rat` の部分型にも、互いの部分型にもしない。
正確な数から浮動小数点数への変換は丸めを起こすので、プログラムに書いた場所だけで行う。

`Float` と `Double` は、`Word8` などと同じく、import なしで使える型の名前とする。
同じ名前の型を定義したモジュールでは、今と同じく利用者の定義を使う。
型検査器の中では組み込みの二つの型を専用の変種で表し、利用者の型と取り違えない。

### リテラル

新しい字句は加えない。
数のリテラルは、`Float` か `Double` が期待される場所では、その型の値になる。
それ以外の場所では、今と同じく `Nat` か `Rat` である。

`Float` か `Double` が期待される場所は、次のとおりである。

1. 型検査が期待される型を既に渡している場所。関数の引数、シグネチャを持つ定義の本体、三項演算子と `case` の枝がこれに当たる。
2. 期待される型が `Float` か `Double` である式の中の、`+`、`-`、`*`、`/` の両辺、`**` の両辺、単項の `-` の中。
3. 期待される型が `Float` か `Double` を含むときの、リストとタプルの要素、コンストラクタと関数の引数。適用の式では、引数より先に、結果の型を期待される型と照合する。
4. 算術演算子か比較演算子の片方の辺が `Float` か `Double` のときの、もう片方の辺。ただし、その辺がリテラルだけの式である場合に限る。
5. `Float` か `Double` の値を照合するパターン。

型変数の場所にも、制約があればリテラルを書ける。
上の規則の「`Float` か `Double`」を、制約から `Num` のインスタンスを持つと分かる型変数に読み替えて、同じ場所で使う。
小数点か指数を持つリテラルには、`Fractional` のインスタンスを持つと分かることが要る。
たとえば `half :: Fractional a => a -> a` の本体に `x / 2` と書ける。
型検査は、リテラルの位置と型変数を記録する。
値は、その型変数に入る型で決める。

| 型変数に入る型 | リテラルの値 |
| --- | --- |
| `Float`、`Double` | 書かれた値を、その型へ一度だけ丸めた値 |
| `Nat`、`Int`、`Rat` | 書かれた正確な値 |
| ほかの型 | 呼び出しの位置で `E02101` とする |

最後の行には、利用者が `Num` のインスタンスを書いた型と、`Word8` などの固定幅の整数が入る。
Emet の `Num` は `fromInteger` を持たないので、利用者の型の値は作れない。
固定幅の整数は、範囲を超えるリテラルの扱いを決める必要があるので、この ADR では受けいれない。
型検査は、型変数の場所にリテラルを使う関数を記録し、その関数を呼ぶ関数にも、この条件を引き継ぐ。

リテラルだけの式は、数のリテラルと、それを単項の `-`、`+`、`-`、`*`、`/`、`**`、括弧で組み合わせた式である。
`x :: Double` のとき、`x * 2` と `x + 1 / 3` は `Double` になり、`1 / 3` は binary64 の割り算になる。
段 3 の後は、`x + 2 ** 3` の `2` と `3` も `Double` になる。
`n :: Int` のとき、`x + n` は `E02101` で拒み、help に `Double.fromIntegral n` を示す。

リテラルの値は、書かれた十進の値を、その型の最も近い値に一度だけ丸めたものとする。
同じ距離のときは、仮数部が偶数のほうを選ぶ（最近接偶数）。
`1e400` のように範囲を超えるリテラルは、Haskell と同じく無限大になる。

期待される型が無い場所では、`Double.fromRational 1.5` と書く。
`Double.fromRational` と `Float.fromRational` にリテラルだけの式を直接渡したときは、検査のときに正確な値を計算して一度だけ丸める。
式の中の 0 での除算は `E04103`、整数でない指数の `**` は `E02101` で拒む。
どちらも、評価器が今出す診断と同じである。
この形は、`Rat` を表せないネイティブと wasm でも使える。

負の数は、今と同じく単項の `-` で書く。
`Double` の `-0.0` は負のゼロになる。
NaN と無限大のリテラルは作らず、`Double.nan`、`Double.infinity`、`-Double.infinity` と書く。
`Float` にも同じ名前の値を置く。

### 演算子

`+`、`-`、`*`、`/` は、両辺が同じ浮動小数点数の型のとき、その型の値を返す。
結果は、正確な計算の結果を最近接偶数で一度だけ丸めた値である。
`Float` と `Double` を混ぜた式は `E02101` で拒む。

割り算は、`Rat` とは違って、0 で割っても失敗しない。
`1.0 / 0.0` は正の無限大、`0.0 / 0.0` は NaN になる。
`Rat` と `Int` のゼロ除算は、今と同じ `E04103` である。

`%` を浮動小数点数に使うと、`E02101` で拒む。
Haskell の `mod` も、`Double` には使えない。

`**` は、Haskell と同じく、両辺が同じ浮動小数点数の型のときの冪とし、段 3 で加える。
計算の手順は「数学関数」の節に示す。
`n :: Int` のとき、`x ** n` は `E02101` で拒み、help に `Double.fromIntegral n` を示す。
段 1 と段 2 では、浮動小数点数の `**` を `E02101` で拒む。
`Nat`、`Int`、`Rat` の `**` は変えない。

演算を融合しない。
`a * b + c` を、一度だけ丸める積和演算に変えてはならない。
浮動小数点数の式を、結果のビット列が変わる形に書き換える最適化もしない。

### 比較と等しさ

比較の演算子 `==`、`/=`、`<`、`<=`、`>`、`>=` は、IEEE 754 の比較である。
NaN は自分とも等しくなく、NaN を含む大小の比較は `False` になる。
`-0.0 == 0.0` は `True` である。
`Eq` の `eq` と `neq` も同じ結果を返す。

`Ord` のメソッドは、GHC と同じ結果を返す。

| メソッド | 結果 |
| --- | --- |
| `compare x y` | `x < y` なら `-1`、`x == y` なら `0`、ほかは `1` |
| `ordering x y` | 同じ条件で `LT`、`EQ`、`GT` |
| `max x y` | `x <= y` なら `y`、ほかは `x` |
| `min x y` | `x <= y` なら `x`、ほかは `y` |

どちらかが NaN なら、`compare` はいつも `1` を返す。
そのため、`compare` は NaN を含む値の全順序ではない。
`List.maximum` と `List.minimum` は、先頭の要素から順に `max` と `min` を当てた結果とする。

リスト、タプル、データ型の組み込みの比較と、`deriving` で作った比較は、中の浮動小数点数にも同じ決まりを当てはめる。
次の四つの決まりは、この二つの比較だけのものである。
手書きの `Eq` と `Ord` のインスタンスのメソッドは、書かれたとおりに計算する。

- 構造の `==` は、要素を `==` で比べる。
- 構造の `compare` は、先頭から見て初めて `0` でない要素の `compare` の結果とする。
- 構造の `<`、`<=`、`>`、`>=` は、`compare` の結果と `0` の比較とする。
- 浮動小数点数を含む構造の `max` と `min` は、上の表の式で決める。

`std::Ord` の `Down` の `max` と `min` は、GHC の値に合わせて次の定義に変える。
今の定義は、中の `min` と `max` に渡す引数の順が逆である（`stdlib/Ord.emet`）。

```emet
min (Down x) (Down y) = Down (max y x)
max (Down x) (Down y) = Down (min y x)
```

`compare` が `0` になる二つの値を区別できる型では、浮動小数点数を使わなくても、選ばれる値が変わる。
この変更は I1 の例外とする。

NaN を含む値では、整列と、`Map` と `Set` のキーは当てにならない。
`List.sort` の結果は昇順とは限らず、NaN のキーは入れた後に検索しても見つからない。
NaN をキーに持つ `Map` では、ほかのキーの検索も失敗しうる。
この注意は、標準ライブラリの文書に書く。
NaN が無ければ、整列もキーの検索も正しく働く。
`-0.0` と `0.0` は同じキーになる。

当てにならない場合も、結果は全ての経路で同じにする。
そのため、`List.sort`、`List.sortBy`、`List.sortOn`、`NonEmpty.sort1` は、要素の型によらず、次の一つの手順で行う。
長さ `n` の列を、先頭の `n / 2` 個（切り捨て）と残りに分け、それぞれを整列する。
併合では、左の先頭と右の先頭を、この順で比較の関数に渡す。
結果が正なら右の要素を、ほかは左の要素を先に取る。
Rust の `sort_by` は、比較が全順序でないと panic することがあるので使わない。
どちらの手順も安定なので、比較が全順序なら、結果は今と同じである。
`List.sortOn` のキーや `List.sortBy` の関数が浮動小数点数を使うことは、要素の型からは分からないので、手順を型で分けない。
`Map` と `Set` は、今の木の手順と比較の引数の順を全ての経路で揃える。

パターンのリテラルは、`==` で照合する。
パターン `0.0` は `-0.0` にも一致し、NaN に一致するリテラルのパターンは無い。

### 型クラス

`Float` と `Double` は、`Eq`、`Ord`、`Show`、`Read`、`Num`、`Real`、`Fractional`、`RealFrac`、`Enum` のインスタンスを持つ。
`Num` と `Fractional` のメソッドの結果は、次の表のとおりとする。

| メソッド | 有限で 0 でない値 | `0.0` | `-0.0` | 無限大 | NaN |
| --- | --- | --- | --- | --- | --- |
| `abs` | 絶対値 | `0.0` | `0.0` | 正の無限大 | NaN |
| `negate` | 符号を反転した値 | `-0.0` | `0.0` | 符号を反転した無限大 | NaN |
| `signum` | `1.0` か `-1.0` | `0.0` | `-0.0` | `1.0` か `-1.0` | NaN |
| `recip` | `1.0 / x` | 正の無限大 | 負の無限大 | 符号を保ったゼロ | NaN |

単項の `-` は `negate` と同じである。
`negate` を `0 - x` で計算してはならない。
`0.0` の結果が `0.0` になり、表と違うためである。

`fromRational` は、正確な値を一度だけ丸める。
引数の型 `Rat` は、NaN と無限大と `-0.0` を持たない。
引数の `0` は `0.0` になり、範囲を超える値は符号の付いた無限大になる。
絶対値が小さくて 0 に丸まる値は、元の符号の付いたゼロになる。

`toRational` は、有限の値を正確な `Rat` にする。
有限でない値には、結果を `Integer` で受けた GHC と同じ、次の数を返す。
`truncate`、`round`、`ceiling`、`floor`、`properFraction` の整数部も、これらの値では同じ数である。

| 値 | `Double` | `Float` |
| --- | --- | --- |
| 正の無限大 | `2^1024` | `2^128` |
| 負の無限大 | `-2^1024` | `-2^128` |
| NaN | `3 * 2^1023` | `3 * 2^127` |

GHC の NaN の結果は、NaN の符号によって変わる。
Emet は、NaN の符号を区別せず、いつも正の数を返す。
有限かどうかは、変換の前に `isNaN` と `isInfinite` で調べる。

`round` は、ちょうど半分の値を偶数へ丸める。
`properFraction` は、0 の方向へ丸めた整数と、残りの小数部を返す。
小数部が 0 のときと、値が NaN か無限大のときは、小数部を `0.0` とする。

`Enum` のメソッドは次のとおりとする。

- `succ x` は `x + 1`、`pred x` は `x - 1` である。
- `toEnum` は `fromIntegral`、`fromEnum` は `truncate` と同じである。
- `enumFromTo x z` は、`x + k` を、`z + 1 / 2` 以下の間だけ並べる。
- `enumFromThenTo x y z` は、`d = y - x` として、`x + k * d` を並べる。`y >= x` なら `z + d / 2` 以下の間、ほかは `z + d / 2` 以上の間だけ並べる。

`k` は、要素と同じ浮動小数点数の型の値とし、`0.0` から `1.0` ずつ足す。
ほかの計算も、全てその型で行う。

`k` は、`Double` では `2^53`、`Float` では `2^24` に達すると、1 を足しても変わらない。
この値を `K` とする。
要素は `k` について単調なので、`k = 0` と `k = K` の要素がどちらも上の条件を満たす列は終わらず、ほかの列は終わる。
列を作る前にこの二つを調べ、終わらない列は、要素を作らずに失敗させる。
刻みが 0 の列、上限が無限大の列、`Float` の `enumFromTo 0 1.7e7` のように途中で進まなくなる列は、この判定で失敗になる。
`k = 0` の要素が条件を満たさない列は、空である。

失敗の形は、経路ごとに次のとおりとする。

| 経路 | 失敗の形 |
| --- | --- |
| 木構造の評価器、mSSA VM | `E04100` |
| ネイティブ、wasm | 標準エラー出力にメッセージを書き、終了コード `70` で止まる。[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の「実行時の停止」と同じ仕組みを使う |

ネイティブと wasm の失敗には、`tett23/mimoid ADR 0170`（提案中）が決める、フロントエンドが失敗を起こすための組み込みが要る。

`Bounded` と `Integral` のインスタンスは、Haskell と同じく作らない。

`default` に `Float` と `Double` を書くことは、今と同じ `E02115` で拒む。
決まらない数の型は、今と同じく `Rat` になる。

### 変換と調べる関数

型を名指しする関数は、標準モジュール `std::Double` と `std::Float` に置く。
次の表は `Double` の関数である。
`Float` にも、最後の行を除いて同じ名前の関数を置く。

| 関数 | 結果 |
| --- | --- |
| `fromIntegral :: Int -> Double` | 最近接偶数で一度だけ丸めた値。`Nat` も渡せる |
| `fromRational :: Rat -> Double` | `Fractional` の `fromRational` と同じ |
| `isNaN`、`isInfinite`、`isNegativeZero :: Double -> Bool` | 値の種類 |
| `sqrt :: Double -> Double` | 正確な平方根を一度だけ丸めた値。負の数は NaN、`-0.0` は `-0.0` |
| `nan`、`infinity :: Double` | NaN と正の無限大 |
| `float2Double :: Float -> Double` | 同じ値。丸めは起きない |

`Float` には、最後の行の代わりに `double2Float :: Double -> Float` を置く。
二つの名前は、GHC の `GHC.Float` と同じである。
`double2Float` は、最近接偶数で一度だけ丸める。
`Float.fromIntegral` と `Float.fromRational` は、`Double` を経由せずに丸める。
変換の結果が範囲を超えたときは、符号の付いた無限大になる。

整数への変換には、`RealFrac` の `truncate`、`round`、`ceiling`、`floor` を使う。
`realToFrac` は、浮動小数点数どうしでは `float2Double`、`double2Float` と同じ値を返し、NaN、無限大、`-0.0` を保つ。
同じ型どうしでは、値を変えない。
`Nat` と `Int` からは、`fromIntegral` と同じ値にする。
この変換は `Rat` を作らないので、ネイティブと wasm でも使える。
`Rat` との間では、`toRational` と `fromRational` で変換する。

ネイティブと wasm の `Int` は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) で正確な整数になる。
整数との変換は、この正確な整数で計算する。
`FloatToInt` は、値が 64 ビットの整数に入ると確かめた後だけに使う。
`toRational`、リテラルだけの式ではない `fromRational`、`Rat` との間の `realToFrac` は、ネイティブと wasm が `Rat` を表せるようになるまで、`E09002` で拒む。

### 仮数部の分解と組み立て

段 1 で、`std::Double` と `std::Float` に、公開しない次の二つの組み込みを加える。
`p` は仮数部のビット数で、`Double` は 53、`Float` は 24 である。

| 組み込み | 結果 |
| --- | --- |
| `__decode x` | 有限の `x` に、`x = m * 2^e` となる `(m, e)`。0 でなければ `2^(p-1) <= abs m < 2^p`、0 は `(0, 0)`。NaN と無限大では、`m * 2^e` が `toRational` の値になる同じ形の組 |
| `__encode m e` | `m * 2^e` を最近接偶数で一度だけ丸めた値。範囲を超えれば無限大。0 に丸まる値は、`m` の符号の付いたゼロ。`m` が `0` なら `0.0` |

木構造の評価器と mSSA VM は、二つの組み込みを Rust で計算する。
ネイティブと wasm では、emet が、2 の冪の掛け算、比較、`FloatToInt`、`IntToFloat` の列に変換する。
`__encode` は、`abs m` が `2^p` 以上のとき、先に正確な整数の演算で一度だけ丸める。
結果が非正規化数になるときも、丸めは一度だけにする。
そのため、mimoid に新しい浮動小数点数の演算は要らない。

ネイティブと wasm の `show`、`read`、`fromIntegral`、整数への変換は、64 ビットの整数に収まらない値を、この二つの組み込みと正確な整数の演算で計算する。
段 3 で、この二つを `decodeFloat` と `encodeFloat` の名前で公開する。

### 表示と読み取り

`show` は、次の文字列を返す。
`emet repl` と `emet test` の表示も同じである。

1. NaN は `NaN`、無限大は `Infinity` と `-Infinity` とする。NaN の符号は示さない。
2. それ以外の値は、隣の値との中点より内側にある十進の数のうち、桁が最も短いものを使う。中点そのものは候補にしない。同じ長さの候補が複数あるときは、元の値に最も近いものを使い、それも同じなら大きいほうを使う。
3. 絶対値が `0.1` 以上 `10^7` 未満の値と 0 は、`12.5` の形で書く。ほかは `1.25e-3` の形で書く。どちらの形でも、小数点の両側に少なくとも一つの桁を書く。

例は、`1.0`、`-0.0`、`0.1`、`1.0e7`、`9.999999999999999e22`（`1e23` の値）、`5.0e-324` である。
一つの値の `show` は GHC と同じ文字列になる。
Rust の標準ライブラリの書式は、中点を候補に入れるので、そのままでは使えない。

`Read` の `read` は、次の形の文字列に値を返し、ほかには `Nothing` を返す。
受けいれる形は、GHC の `readMaybe` に合わせる。

- 数は、`12`、`1.5`、`1e3`、`1.5E-3`、`1e+3` のような十進の数か、`0x10`、`0o17`、`0b11` のような整数である。接頭辞は `0X`、`0O`、`0B` とも書ける。小数点の両側には桁が要る。
- 数、`NaN`、`Infinity` の前に、`-` を一つ付けられる。
- 全体を括弧で何重にでも囲める。括弧の外には `-` を付けられない。
- 字句の間と前後に空白を置ける。

数は、書かれた値から、その型へ一度だけ丸める。
`Float` の `read` は `Double` を経由しない。
範囲を超える数は無限大になる。

### 篩型

`Float` と `Double` を基にする篩型は、新しい診断 `E02127` で拒む。
篩型の検査は線形の整数の式を扱うので、丸めと NaN を持つ値の性質を証明できない。

条件の式に浮動小数点数の比較があるとき、その比較は真でも偽でも仮定に加えない。
型検査器は、比較の型が決まった後で仮定を作る。

### 実行経路

演算の選び方は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) の仕組みに載せる。
この仕組みは、演算子の位置ごとにオペランドの型を記録し、mCore の演算に表現の種別を付ける。
この ADR は、種別に浮動小数点数を加え、リテラルの位置ごとの型も記録する。
経路ごとの変更は、次のとおりである。

| 経路 | 変更 |
| --- | --- |
| 木構造の評価器 | `RuntimeVal` に `Float(f32)` と `Double(f64)` を加える。リテラルは、型検査の記録に従って値にする |
| mSSA VM | `CoreLit` と `VmVal` に同じ二つを加える |
| mCore への変換 | 記録した型から、浮動小数点数の演算と比較を選ぶ |
| ネイティブと wasm | `Double` は `Float64` とする。`Float` は、値が binary32 で表せる `Float64` とし、演算のたびに `FRound32` を通す。実行形式の `main` の値は `show` の文字列で書く |
| `emet repl`、`emet test`、LSP | 新しい型の値の表示、補完、hover を加える |

クラスの制約を持つ関数の中の演算子とリテラルは、呼び出しの型ごとに作る複製で決まる。
リテラルの値は、記録した型変数に複製の型を入れてから、複製ごとに作る。
複製を作らない経路では、[ADR 0054](0054-pass-standard-class-evidence.md) の辞書参照が示す型から、リテラルの値を作る。
型が決まらないまま残った演算子は、[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) のとおり `E09008` で拒む。

リスト、タプル、データ型の、組み込みと `deriving` の比較は、中に `Float` か `Double` を含むとき、ネイティブと wasm では新しい診断 `E09015` で拒む。
今のネイティブは構造の値を比べられず、誤った結果を返すためである。
対象は次のとおりである。

- 両辺がこの構造である比較演算子。
- この構造に使う、`Eq` の `eq` と `neq`、`Ord` の `compare`、`ordering`、`min`、`max`。
- この構造を要素とする `List.sort` と、キーとする `Map` と `Set` の関数。

`Float` か `Double` そのものを比べる場合は拒まない。
手書きのインスタンスのメソッドも、本体がこの構造を比べなければ拒まない。
`Down Double` の `compare`、`ordering`、`min`、`max` は、中の `Double` を比べるので使える。
`Down Double` を比較演算子で比べる式は、構造の比較なので拒む。
`Eq` と `Ord` のメソッドは、浮動小数点数の型ごとの関数に写す。
`List.sort`、`Map`、`Set` は、要素かキーの型に合う `compare` と、「比較と等しさ」の節の手順を使う。
これらの関数にネイティブの実装がまだ無ければ、[ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) のとおりビルドで拒まれる。

`E09015` は、mCore を `mcore-ir` に変換するときに出す。
`emet check` は、どの `--target` と `--emit` でもこの変換までを行うので、同じ式を必ず拒む。
木構造の評価器と mSSA VM はこの変換を通らず、構造の比較を計算できる。
`emet repl` か、ライブラリの `compile_and_eval` と `compile_and_run_compiled` で動かす。
ネイティブの構造の比較を直す ADR ができれば、この制限は無くす。

直列化する `mcore-ir` には、新しいタグを加えない。
`FloatLit` と `Float64` を含むモジュールは、今の決まりのとおり `schema_version = 2` になる。
Lean のモデルは変えない。

構文の文法 `grammar/Emet.hpeg` も変えない。
`emet fmt` は、リテラルの書き方を今と同じく保つ。

### 埋め込み API とホストの境界

公開する `Value` に、`Float` と `Double` を加える。
`Value` は `Eq` を実装しているので、中身はビット列で比べる型とし、NaN のビット列は一つに揃える。

JSON の境界では、`{"$double": "0.1"}` と `{"$float": "0.1"}` で表す。
文字列は `show` と同じで、読み取りは `read` と同じである。
JSON の数にしないのは、NaN と無限大を表せず、`Rat` や `Int` と区別できなくなるためである。

ネイティブと wasm のホストの関数には、`Float` も `Double` も値型 `Float64` で渡す。
ホストが `Float` として返した値は、`FRound32` を通してから使う。
この境界を通る NaN のビット列は決めない。

### Haskell の境界

段 1 で、Haskell の `Double` を Emet の `Double` に対応させ、`Rat` への対応をやめる。
両方の表現は同じなので、値は Haskell の側の評価だけを行ってそのまま渡す。

逆の向きでは、今は Emet の関数の型の `Rat` を Haskell の `Double` として公開する（`src/haskell_import.rs:1537,2237`）。
この対応もやめ、Emet の `Double` を Haskell の `Double` として公開する。
型に `Rat` を含む Emet の関数を Haskell のモジュールが使うと、`E03006` で拒む。
メッセージは関数の名前と `Rat` を示し、help は `export a function that takes or returns Double` とする。
Haskell が使わない関数は、型に `Rat` を含んでいても拒まない。
Emet の `Float` は、段 2 までは `Rat` と同じく拒む。

段 1 では、`HaskellInterface` の型に `Prelude.Float` を含む Haskell の関数への参照も、`E03006` で拒む。
段 1 の前に `tett23/mimoid ADR 0169` を含む mimoid に更新すると、この型が現れるためである。
今の対応は `Double` と `Float` を一つの枝で扱う（`src/haskell_import.rs:2070,2175`）ので、分ける。

mimoid が `Float` と `Rational` を `Double` の別名にしている版では、これらを使う Haskell の関数は、Emet では `Double` の関数に見える。
値は mimoid の計算と一致するが、`Float` の計算は binary64 で行われる。
段 2 で、`tett23/mimoid ADR 0169` を含む mimoid を使い、Haskell の `Float` を Emet の `Float` に対応させる。

[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) の「同じ形の型」に、`Float` と `Double` を加える。

### 数学関数

段 3 で、標準モジュール `std::Floating` と `std::RealFloat` に、同じ名前の型クラスを加える。
メソッドの名前と型は、Haskell 2010 と同じである。

| クラス | 上位のクラス | メソッド |
| --- | --- | --- |
| `Floating` | `Fractional` | `pi`、`exp`、`log`、`sqrt`、`logBase`、`sin`、`cos`、`tan`、`asin`、`acos`、`atan`、`sinh`、`cosh`、`tanh`、`asinh`、`acosh`、`atanh` |
| `RealFloat` | `RealFrac`、`Floating` | `floatRadix`、`floatDigits`、`floatRange`、`decodeFloat`、`encodeFloat`、`exponent`、`significand`、`scaleFloat`、`isNaN`、`isInfinite`、`isDenormalized`、`isNegativeZero`、`isIEEE`、`atan2` |

Haskell の `Floating` のメソッド `**` は、演算子としてだけ使える。
インスタンスは `Float` と `Double` に作る。
`std::Double` と `std::Float` にも、型を固定した同じ名前の関数を置く。
段 1 で置いた `sqrt`、`isNaN` などは、そのメソッドの実装になる。

`Double` の関数は、FDLIBM 5.3 の手順を、Emet のソースとして `stdlib/Double.emet` に書く。
使う演算は、段 1 の四則、平方根、比較、`decodeFloat`、`encodeFloat` だけとする。

FDLIBM の手順と Haskell の結果が違う場合は、Haskell に合わせる。

- `1 ** y` は、`y` が NaN でも `1.0` とする。`(-1) ** y` は、`y` が無限大なら `1.0` とする。
- `logBase b x` は `log x / log b` とする。
- `atan2` は、Haskell 2010 Report の `RealFloat` の既定の定義（9 章）を使う。両方の引数が無限大なら NaN になる。

`decodeFloat` と `encodeFloat` は、段 1 の `__decode` と `__encode` を公開したものである。

FDLIBM は、binary64 のビット列の上位と下位の 32 ビットを読み書きする。
移植では、上位の語と下位の語を `decodeFloat` の結果から整数の演算で作り、値を `encodeFloat` で組み立てる。
NaN、無限大、ゼロの符号は、`decodeFloat` の前に比較と `isNegativeZero` で分ける。

全ての経路が同じソースを動かし、同じ演算が同じ結果を返すので、結果も一致する。
OS の libm、Rust の標準ライブラリの関数、CPU の専用の命令は使わない。

`Float` の関数は、`logBase` と `atan2` を除いて、`Double` の関数の結果を binary32 に丸めた値とする。
`Float` の `logBase` と `atan2` は、上の定義の割り算と足し算を `Float` で行い、`log` と `atan` には `Float` の関数を使う。
GHC の値との一致は、「Haskell の振る舞い」の 12 と 13 に示す。

### Haskell との違い

次の点は、Haskell に合わせない。

| 項目 | Haskell | Emet | 理由 |
| --- | --- | --- | --- |
| 型の決まらない数のリテラル | `1.5` は `Double` | `Rat` | 既存のプログラムの値を変えないため |
| 構造の `<`、`<=`、`>`、`>=` と、それで決まる `max`、`min` に NaN があるとき | GHC では、`[n]` と `[1]` で `<` と `>` がどちらも `True` になるなど、型によって違う | 全て `compare` から導く | GHC の結果は標準ライブラリの実装の都合で決まる。Haskell 2010 Report の既定の定義に合わせる |
| NaN を含むリストの整列の並び | GHC の整列の手順で決まる | 「比較と等しさ」の節の手順で決まる | どちらの並びにも意味が無い。全ての経路で同じ結果にすることを優先する |
| NaN をキーに持つ `Map` と `Set` の並びと検索 | `Data.Map` の木の形で決まる | Emet の木の形で決まる | 同上 |
| `-0.0` を持つ `Set` に `0.0` を入れる | `0.0` に置き換わる | `-0.0` が残る | 既存の `Set.insert` は元の要素を残す（`src/containers.rs:470`） |
| `realToFrac` | GHC では、最適化の段階で変わる | NaN、無限大、`-0.0` を含めて、値を保ってから丸める | GHC の結果が一つに決まらないので、`float2Double`、`double2Float` と同じ値に揃える |
| NaN の `toRational` と `round` など | 符号は NaN の符号で決まる | いつも正 | NaN の符号は、実行経路で一致しない |
| `truncate`、`round`、`floor`、`ceiling` の結果を `Int` で受けるときと、`fromEnum` に、NaN、無限大、大きな値を渡す | GHC では 64 ビットに収まる値になる。`truncate 1e20` は `7766279631452241920` | 正確な整数。`truncate 1e20` は `10^20` | Emet の `Int` には上限が無い |
| `compare` の結果の型 | `Ordering` | `Int`。`ordering` が `Ordering` を返す | 既存の `Ord` の定義に従う |
| `fromIntegral` | `Num b` を返す多相の関数 | 型ごとの `Double.fromIntegral` と `Float.fromIntegral` | Emet の `Num` は `fromInteger` を持たない（`stdlib/Num.emet`）。必須のメソッドを加えると、利用者が書いた `Num` のインスタンスも直す必要がある |
| `Rat` の `round` と `Ratio.round` | 偶数へ丸める | 0 から遠いほうへ丸める | DTP オペレーターの混乱を抑えるために、今の丸め方を維持する。`round 2.5` は、`Rat` なら `3`、`Double` なら `2` になる |
| `List.sum` と `List.product` | `Double` にも使える | `Int` だけ | 今の型が `List Int -> Int` で、`Rat` にも使えない |
| 数学関数の名前 | `Prelude` にある | `std::Floating` などから使う | [ADR 0043](0043-expand-prelude-from-haskell-and-std.md) が `Prelude` に加えないと決めた |
| 数学関数の最後の桁 | 処理系と OS で違いうる（推測）。`Float` の `atan2 1 6` は `0.16514869` | FDLIBM 5.3 の結果。`Float` は、それを丸めた値。同じ式は `0.16514868` | 全ての経路で同じ値にするため |
| `encodeFloat` で負の値が 0 に丸まるとき | GHC では、最適化の段階で `-0.0` か `0.0` になる | `-0.0` | 元の符号を保つ |
| 整数の冪 `^` と `^^` | ある | 作らない | Emet に同じ演算子が無い。`x ** 3` と書ける |
| 終わらない `[1, 1 .. 5]` など | 無限リスト | 列を作る前に失敗させる | Emet のリストは有限で、既存の `enumFromThenTo` も、刻みが 0 なら `E04100` で止める |
| `Num a =>` の関数の中のリテラル | 全ての `Num` の型で使える | `Nat`、`Int`、`Rat`、`Float`、`Double` だけで使える | Emet の `Num` は `fromInteger` を持たない。固定幅の整数の扱いは、この ADR では決めない |
| 構造の中の負の数の `show` | `Just (-1.5)` | `Just -1.5` | 既存の `show (Just (0 - 1))` が `"Just -1"` になるので、揃える |
| `nan` と `infinity` | `0 / 0` と `1 / 0` で書く | 名前の付いた値もある | Emet では、型の決まらない `0 / 0` が `Rat` のゼロ除算になる |

`Rat` の `round` が 0 から遠いほうへ丸めるのは、意図した仕様である。
組版の寸法を扱う DTP オペレーターが、ちょうど半分の値の丸め方で混乱しないように、指示者が維持すると決めた。
`Double` と揃えるためだけに、この丸め方を変えない。
この違いと理由は、標準ライブラリの文書にも書く。

### 前の決定との関係

この ADR は、次の決定を置き換える。

- [ADR 0001](0001-language-core-syntax-and-evaluation.md) の「実装すること」4 のうち、浮動小数点数を言語仕様から除く部分と、「実装しないこと」の浮動小数点数型の項目。`Nat <: Int <: Rat` の階層と、その正確さは変えない。
- [ADR 0007](0007-standard-library-and-independent-runtime.md) の「実装すること」、「実装しないこと」、I1 のうち、浮動小数点数を除く部分。`IO` と `unsafePerformIO` を除く部分は保つ。
- [ADR 0043](0043-expand-prelude-from-haskell-and-std.md) の「実装しないこと」のうち、`exp` などの関数を導入しない部分。関数は `Prelude` には加えない。

この ADR を採択するとき、三つの ADR のステータスに置き換えを記録する。
段 1 を取り込むとき、`docs/specifications.md` の 14、142、222、571 行の記述と README を直す。
保証は「`Nat`、`Int`、`Rat` は正確な数で、浮動小数点数へ暗黙に変わらない」とする。

## 実装しないこと

- `Rat` の `round` と `Ratio.round` の丸めの変更。
- ネイティブと wasm の、`Nat` と `Int` の `compare` の誤りの修正（「今の実行経路」の 7）。別の ADR で直す。
- `Float` と `Double` のほかの形式（binary16、binary128、十進の浮動小数点数）。
- 丸めの方向の切り替えと、例外フラグの読み取り。
- NaN のペイロードと、値のビット列を読み書きする関数。
- ネイティブと wasm の `Rat` と、構造の比較。別の ADR で決める。
- Haskell の `Rational` を Emet の `Rat` に対応させること。
- 効果の行と型の引数に書く数のリテラル。今と同じく `Rat` である。
- SIMD を使った計算。

## 型とデータ構造

```rust
// src/syntax.rs
pub enum FloatWidth { F32, F64 }

// src/typesys.rs
pub enum Ty {
    // 既存の変種に加える。利用者が定義した同じ名前の型は Ty::Con のままである。
    Floating(FloatWidth),
}

pub(crate) struct ResolvedClassSites {
    // 既存のフィールドに加える。
    /// 浮動小数点数か型変数の場所にあるリテラルの位置から、その型。
    /// 型は Ty::Floating か、囲む関数の型変数である。
    pub(crate) literals: BTreeMap<ByteRange, Ty>,
}

// src/compiler/mcore.rs
pub enum OperandRepr {
    // ADR 0144 の変種に加える。
    Float(FloatWidth),
}

// src/eval.rs
// Eq はビット列で比べる。NaN は作るときに一つのビット列へ揃える。
pub struct FloatBits(u32);
pub struct DoubleBits(u64);
pub enum Value {
    // 既存の変種に加える。
    Float(FloatBits),
    Double(DoubleBits),
}
```

新しい診断は次のとおりである。

| コード | 意味 |
| --- | --- |
| `E02127` | `Float` か `Double` を基にする篩型 |
| `E09015` | ネイティブと wasm で、浮動小数点数を含む構造を、組み込みか `deriving` の比較で比べる |

## 不変条件

- I1: `Float` と `Double` の名前も、それを型に持つ関数も使わず、この ADR の前に検査を通ったプログラムは、今も検査を通り、同じ値を返す。例外は二つある。`Down` の `max` と `min` が、`compare` では等しい二つの値から選ぶ値と、全順序でない比較の関数を渡した整列の並びである。
- I2: `Float` と `Double` の値は、リテラル、「変換と調べる関数」の節の変換の関数、`Fractional` と `Enum` のメソッド、`__encode`（段 3 の後は `encodeFloat`）、`read`、ホストと Haskell の境界のほかでは、別の型の値から作られない。
- I3: 四則、`sqrt`、リテラル、`fromIntegral`、`fromRational`、`double2Float`、`__encode`、`read` の有限の結果は、正確な値を最近接偶数で一度だけ丸めた値である。
- I4: 比較の演算子は IEEE 754 の比較と一致する。`compare` は、どちらかが NaN なら `1` を返し、`max` と `min` は `x <= y` で値を選ぶ。`compare x y == 0` と `x == y` は、いつも同じ結果になる。
- I5: 全ての値 `x` で、`read (show x)` は、`x` が NaN なら NaN、ほかは `x` と同じビット列の値を `Just` で返す。
- I6: 木構造の評価器、mSSA VM、ネイティブ、wasm は、受けいれた同じプログラムに、同じ値と同じ `show` の文字列を返す。ある経路が「型クラス」の節の決まりで失敗させる列は、ほかの経路でも失敗させる。段数やメモリの上限による停止は含まない。
- I7: `toRational`、`truncate`、`floor`、`ceiling` は正確な結果を返し、`round` はちょうど半分を偶数へ丸める。NaN と無限大には、「型クラス」の節の表の数を返す。
- I8: 浮動小数点数の条件は、篩型の検査の仮定に入らない。
- I9: `emet check` を通ったプログラムで、Haskell の `Double` の値は、境界を越えた後も同じ値である。`Rat` の値は境界を越えない。段 2 の後は、`Float` も同じである。
- I10: 段 3 の関数は、全ての経路で同じビット列を返す。NaN は一つの値とみなす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `1.5`、`1 / 2`、`[1, 2.5]` を、期待される型なしで使う | 今と同じ `Rat` | I1 |
| `pub data Double = D Int` を定義するモジュール | 今と同じく利用者の型 | I1 |
| `x + n`（`x :: Double`、`n :: Int`） | `E02101`、help に `Double.fromIntegral` | I2 |
| `half :: Fractional a => a -> a`、`half x = x / 2` を、`Double` の `3`、`Float` の `3`、`Rat` の `3` で呼ぶ | `1.5`、`1.5`、`3/2`。`Rat` はネイティブと wasm では `E09002` | I2, I3, I6 |
| 利用者が `Num` のインスタンスを書いた型で、リテラルを含む `Num a =>` の関数を呼ぶ | `E02101` | I2 |
| `Double.fromRational (1 / 0)` と `Double.fromRational (2 ** 0.5)` | `E04103` と `E02101` | I3 |
| `x + 1 / 3`、`x * 2`、`x == 0` | 検査に成功し、`Double` で計算 | I2, I3 |
| 段 3 の後の `2 ** 3`、`2 ** 0.5`（`Double`）と、`x ** n`（`n :: Int`） | `8.0`、`1.4142135623730951`、`E02101` | I2, I10 |
| `Just 1.5 :: Maybe Double` を返す定義と、`[1, 2.5]` を返す `List Double` の定義 | 検査に成功 | I2 |
| `0.1 + 0.2` を `Double` として計算 | `0.30000000000000004` | I3, I6 |
| `Float.fromIntegral 9007199791611905` | `9007200328482816` と等しい | I3 |
| `Double.fromIntegral 9007199254740993` | `9007199254740992` と等しい | I3 |
| `1e400` を `Double` のリテラルに使う | 正の無限大 | I3 |
| `1.7976931348623157e308` を `Double` のリテラルに使う | 最大の有限の値 | I3 |
| `Double.nan == Double.nan` と `compare Double.nan Double.nan` | `False` と `1` | I4 |
| `n = Double.nan` の `max n 1`、`max 1 n`、`min n 1`、`min 1 n` | `NaN`、`1.0`、`1.0`、`NaN` | I4 |
| `max (-0.0) 0.0` と `max 0.0 (-0.0)` | `0.0` と `-0.0` | I4 |
| `[n] == [n]`、`[n] < [1]`、`[n] > [1]` を `compile_and_eval` と `compile_and_run_compiled` で動かす | `False`、`False`、`True` | I4 |
| `-0.0 == 0.0` と `compare (-0.0) 0.0` | `True` と `0` | I4 |
| `min (Down n) (Down 1)` と `max (Down (-0.0)) (Down 0.0)` | `Down 1.0` と `Down 0.0` | I4 |
| NaN を含むリストの `List.sort`、NaN のキーを返す `List.sortOn`、`Double` を比べる `List.sortBy` | 全ての経路で同じ並び。評価器は panic しない | I6 |
| NaN だけをキーに持つ `Map` を NaN で検索 | `Nothing` | I4, I6 |
| 空の `Map` に、キー `-0.0` で `1`、キー `0.0` で `2` を順に入れる | 大きさは `1`、どちらのキーで引いても `2` | I4 |
| `negate 0.0`、`signum (-0.0)`、`recip (-0.0)`、`abs Double.nan` の `show` | `-0.0`、`-0.0`、`-Infinity`、`NaN` | I6 |
| `5e-324`、`1e23`、`-0.0`、`Infinity` の `show` | `5.0e-324`、`9.999999999999999e22`、`-0.0`、`Infinity`。`read` で同じ値に戻る | I5 |
| `Float` の `read` に、`1 + 2^-24 + 2^-60` の正確な十進の表記を渡す | `1.0000001`。`Double` を経由した `1.0` ではない | I3 |
| `read` に `1e400`、`0x10`、`0X1F`、`( - 1.5 )`、`1.`、`+1` を渡す | `Just Infinity`、`Just 16.0`、`Just 31.0`、`Just -1.5`、`Nothing`、`Nothing` | I3 |
| `1.0 / 0.0`、`0.0 / 0.0` の `show` | `Infinity`、`NaN` | I6 |
| `Ord a =>` の関数で `x < y` を使い、`Double` と `Int` で呼ぶ | どちらも正しい結果 | I6 |
| `List Double` の `==`、`compare`、`min` と、`List (List Double)` の `List.sort` を `emet check` で調べる | `E09015` | I6 |
| `Down Double` の `compare` をネイティブで動かす | `E09015` にならず、評価器と同じ結果 | I6 |
| `compare x y > 0`（`x = 7.0`、`y = 4.0`、どちらも `Double`）をネイティブで動かす | `True` | I6 |
| `Double` の `0.5`、`1.5`、`2.5`、`-2.5` の `round` | `0`、`2`、`2`、`-2` | I7 |
| `Rat` の `round 2.5` | 今と同じ `3` | I1 |
| `floor Double.nan` と `floor Double.infinity` | `3 * 2^1023` と `2^1024` | I6, I7 |
| `floor` に `Double` の `1e300` を渡す | 全ての経路で、`1e300` に最も近い binary64 の値と等しい整数 | I6, I7 |
| `realToFrac` で `Double.nan` を `Float` に、`Int` の `3` を `Double` に変える | 全ての経路で `NaN` と `3.0` | I6 |
| `enumFromThenTo 0 0.1 1` を `List Double` として作る | 7 番目は `0.6000000000000001`、最後は `1.0` | I6 |
| `enumFromTo 1e16 (1e16 + 4)`（`Double`） | GHC と同じ 6 個の要素 | I6 |
| `enumFromThenTo 1 1 5`、`enumFromTo 1 Double.infinity`、`Float` の `enumFromTo 0 1.7e7` | 全ての経路で失敗 | I6 |
| `enumFromThenTo 1 1 0` と `enumFromTo Double.nan 3` | 空のリスト | I6 |
| `__encode (-1) (-1080)` | `-0.0` | I3 |
| `x > 0`（`x :: Double`）の偽の枝で、`x <= 0` でなければ成り立たない篩型の値を作る | 証明に失敗 | I8 |
| `isHalf (half 1)`（Haskell の `Double -> Double` と `Double -> Int`） | `1` | I9 |
| `Rat -> Rat` の Emet の関数を Haskell のモジュールから使う | `E03006`、help に `Double` | I9 |
| 同じ関数を公開するが、Haskell から使わない | 検査に成功 | I9 |
| 段 1 で、型に `Prelude.Float` を含む Haskell の関数を参照する | `E03006` | I9 |
| `Double.sin 1e22` | 全ての経路で同じ値 | I10 |
| `Float` の `logBase 2 21` | 全ての経路で `4.392318` | I10 |
| `1 ** Double.nan` と、両方が無限大の `Double.atan2` | `1.0` と `NaN` | I10 |

## 受けいれ条件

- A1: 段 1 で、`tests/adr0146.rs` が I1 から I9（I9 は `Double` だけ）を、木構造の評価器、mSSA VM、aarch64-apple-darwin のネイティブ、wasm32-wasip1 で確かめる。
- A2: x86_64-unknown-linux-gnu のネイティブで、I3 から I7 の試験が CI で通る。
- A3: 既存の試験が通る。`tests/adr0007.rs` は、`Float` と `Double` を拒む部分だけを取り除く。
- A4: 段 2 で、`Float` の I9 の試験が通る。
- A5: 段 3 で、I10 の試験が A1 と A2 の全ての経路で通る。
- A6: `docs/specifications.md`、`README.md`、`README.ja.md` が、取り込んだ段の振る舞いを説明する。

## テスト設計

`tests/adr0146.rs` に次の試験を置く。

- `adr0146_i1_programs_without_floats_are_unchanged`
- `adr0146_i2_no_implicit_conversion_and_literal_positions`
- `adr0146_i3_results_are_correctly_rounded`
- `adr0146_i4_comparison_matches_ghc`
- `adr0146_i5_show_read_roundtrip`
- `adr0146_i6_backends_agree`
- `adr0146_i7_real_and_real_frac_match_ghc`
- `adr0146_i8_float_conditions_are_not_assumptions`
- `adr0146_i9_haskell_boundary_preserves_values`
- `adr0146_i10_math_functions_agree`

I3 の期待する値は、正確な有理数で計算して求める。
binary32 の四則では、丸めの境目に近い組と、結果が非正規化数になる組を必ず含める。

I5 と I6 は、固定したシード値の乱数のビット列と、境界の値の表で確かめる。
境界の値は、2 つのゼロ、最小の非正規化数、最小の正規化数、最大の有限の値、2 の冪、`0.1`、`10^7`、`1e23` とその隣の値である。
ネイティブと wasm では、一つの実行形式で多くの値を調べ、ビルドの回数を抑える。

I4、I5、I7 の期待する値の表は、GHC の出力から作り、版とプログラムを試験のファイルに記す。

I10 の試験は、経路どうしの一致に加えて、FDLIBM 5.3 の C のソースから作った期待する値の表と比べる。
FDLIBM と違う値にすると決めた入力は、Haskell の値と比べる。

## トレードオフ

`Int` から `Double` への暗黙の変換を許せば、`x + n` を書けて短くなる。
しかし、2^53 を超える整数は、変換で値が変わる。
Emet の今の暗黙の変換は値を変えないので、この性質を保つために採らない。

リテラルに接尾辞を付ける案（`1.5f64` など）は、型検査を変えずに実装できる。
しかし、数値計算のプログラムの全ての定数に接尾辞が付く。
期待される型から決める案は型検査の変更が大きいが、変わるのは `Float` か `Double` が関わる式だけである。

期待される型から決める案には、効かない場所が残る。
たとえば `List.foldl` の初期値 `0` は、式の全体に期待される型が無いと、リストの要素の型より先に `Nat` に決まる。
このときは `Double.fromRational 0` と書く。
この不便が大きければ、後から接尾辞を加えられる。

小数点を持つリテラルの既定を `Double` にする案は、多くの言語と同じになる。
しかし、`0.1 + 0.2 == 0.3` のような今のプログラムの結果が変わるので採らない。

比較を Haskell に合わせるので、NaN を含む値の整列と `Map` のキーは当てにならない。
`compare` だけを、NaN を最も大きい値とする全順序にすれば、この問題は無くなる。
しかし、同じ名前の関数が Haskell と違う値を返し、`compare x y == 0` と `x == y` も食い違うので採らない。
NaN がありうる値は、整列の前に `isNaN` で除ける。

`Real` と `RealFrac` のインスタンスを作るので、無限大の `floor` が `2^1024` になるような値を、失敗を示さずに返す。
`Maybe Int` を返す別の関数にすれば安全だが、Haskell と型が変わり、`Real a =>` の制約を持つ関数に `Double` を渡せない。

`round` は、`Double` と `Rat` で丸め方が違う状態になる。
`Rat` も偶数へ丸めれば揃うが、既存のプログラムの値が変わるので、この ADR では行わない。

型変数の場所のリテラルを拒めば、型検査と複製の変更は小さくて済む。
しかし、`Fractional a =>` の関数にリテラルを書く形は Haskell でよく使うので、Haskell のコードを Emet に移しにくくなる。

数学関数を Emet のソースで書くと、OS の libm や CPU の命令より遅くなる見込みである（未計測）。
代わりに、どの OS と CPU でも同じ結果になる。
常に正しく丸める関数にすれば、実装によらず結果が一つに決まるが、実装と検証の量が大きい。
FDLIBM は、主な関数の誤差が 1 ulp 未満であるとする。

型の分からない位置の `Double` は、ネイティブと wasm でヒープの箱に入る。
多相のコンテナに多くの `Double` を入れると、確保の費用がかかる。

## 参考文献

- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0007](0007-standard-library-and-independent-runtime.md)
- [ADR 0043](0043-expand-prelude-from-haskell-and-std.md)
- [ADR 0054](0054-pass-standard-class-evidence.md)
- [ADR 0136](0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)
- [ADR 0141](0141-convert-or-reject-haskell-boundary-types.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)
- `tett23/mimoid ADR 0020`、`tett23/mimoid ADR 0053`、`tett23/mimoid ADR 0067`
- `tett23/mimoid ADR 0169`（`docs/adr/0169-make-haskell-float-binary32.md`）
- IEEE Std 754-2019, IEEE Standard for Floating-Point Arithmetic. <https://doi.org/10.1109/IEEESTD.2019.8766229>（有料のため本文は未取得）
- Haskell 2010 Language Report, 6.4 Numbers. <https://www.haskell.org/onlinereport/haskell2010/haskellch6.html>
- Haskell 2010 Language Report, 9 Standard Prelude. <https://www.haskell.org/onlinereport/haskell2010/haskellch9.html>
- WebAssembly Core Specification, 4.3 Numerics. <https://webassembly.github.io/spec/core/exec/numerics.html>
- Rust 標準ライブラリ、`f64` の Unspecified precision. <https://doc.rust-lang.org/std/primitive.f64.html>
- Rust 標準ライブラリ、`slice::sort_by`. <https://doc.rust-lang.org/std/primitive.slice.html#method.sort_by>
- FDLIBM 5.3 readme. <https://www.netlib.org/fdlibm/readme>
- FDLIBM 5.3 `e_pow.c`. <https://www.netlib.org/fdlibm/e_pow.c>
