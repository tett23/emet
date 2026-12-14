# ADR 0079: 式のラムダ

Status: accepted-pending

## 文脈

Emet には、名前の無い関数を式の中で作る構文（ラムダ）が無い。
[ADR 0001](0001-language-core-syntax-and-evaluation.md) が、Golem の言語仕様に合わせて、無名ラムダ式を実装しないことに入れたからである。
その理由として、[ADR 0001](0001-language-core-syntax-and-evaluation.md) のトレードオフは、三項演算子と `where` に機能を絞ると構文と AST が単純になることを挙げている。

ラムダが無いと、高階関数に渡す小さな関数にも、`where` の局所束縛で名前を付けなければならない。
さらに、`where` の束縛からは等式の引数のパターン変数が見えない（[docs/specifications.md:146](../specifications.md)）。
そのため、等式の引数を使う関数を高階関数に渡すには、その引数を `where` の関数の引数として明示して渡し、部分適用する必要がある。

この ADR は、式のラムダ `\p1 … pn -> e` を足す。
ラムダは、名前の無い 1 本の等式の関数として扱い、作った場所で見える変数を捕捉する。
ランク N の型の引数にラムダを渡すときの型検査（ABS-check）は、[ADR 0076](0076-add-rank-n-types-and-type-operators.md)（System Fω の型、提案中）の実装すること 2 で決める。

## 用語

- ラムダ：式 `\p1 … pn -> e`。`p1 … pn` を引数のパターン、`e` を本体と呼ぶ。
- 捕捉：ラムダの本体が、ラムダの外で束縛した変数を参照すること。
- ABS-check：[Peyton Jones ほか 2007] の、期待する型に対してラムダを検査し、引数に多相な型を渡せる規則。[ADR 0076](0076-add-rank-n-types-and-type-operators.md) が足す。
- 検査の向き、推論の向き：型検査器が、期待する型を受け取って式を検査すること（`check_expr`）と、期待する型なしに式の型を求めること（`infer_expr`）。

## 調査した事項

この節のソースの行番号は、`origin/main` の [9381e9a](https://github.com/tett23/emet/commit/9381e9a) のものである。`src/` は `0f8c006` と同じである。

### 今の構文と診断

ラムダを書くと、構文の誤りになる。
`f :: Int -> Int -> Int` と `f x = \y -> x + y` のファイルを、`9381e9a` をビルドした `emet` で `emet build <file> --emit mcore-ir -o /dev/null` にかけると、`E01009 syntax error` になった。
文法 `grammar/Emet.hpeg` の式の規則は `Expr`（521 行）から `Assume_N`（683 行）までで、`\` で始まる規則は無い。
`\` は、文字列と文字のリテラルの中のエスケープと、閉じていない文字列 `BadStr` にだけ現れる（[grammar/Emet.hpeg:712、763-769](../../grammar/Emet.hpeg)）。

### 関数の値と捕捉の今の実装

直接評価器は、部分適用した関数の値を `RuntimeVal::PartialFn { fn_def, defining, args }` で表し、定義した場所の環境 `defining` を持つ（[src/eval.rs:190-194](../../src/eval.rs)）。
mCore への降下は、部分適用、値の位置の関数の参照、`where` の捕捉変数を `FrontendExpr::Closure { func, captures }` に降下し、`FrontendExpr::CallClosure` で呼ぶ（定義は [src/compiler/mcore_ir.rs:317-325](../../src/compiler/mcore_ir.rs)、`Closure` を作る箇所は [src/compiler/mcore_ir.rs:1789](../../src/compiler/mcore_ir.rs)、[ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md)）。
したがって、捕捉した変数を持つ関数の値を表す仕組みは、二つの実行系の両方にすでにある。

### 型検査と作用

型検査器は、検査の向きの `check_expr` と推論の向きの `infer_expr` を持つ（[src/typesys.rs:4705、4871](../../src/typesys.rs)）。
シグネチャの無い `where` の束縛は、引数を持つときだけ汎化し、引数の無い束縛は汎化しない（[src/typesys.rs:8999-9004](../../src/typesys.rs)）。
シグネチャの作用の位置は、`check_partial_app_effects` が等式の引数の数 `n` に照らして検査し、`n` 番目より前の矢印に作用を書くと `E04004` にする（[src/typesys.rs:9480](../../src/typesys.rs)、[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)）。

### 構文の入れ子の段数

構文の入れ子の段数は、`src/cst.rs` の `own_levels` と `child_levels` が数え、上限は `MAX_SYNTAX_DEPTH`（256）である（[src/cst.rs:539-604](../../src/cst.rs)、[src/syntax.rs:669](../../src/syntax.rs)、[ADR 0068](0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)）。
今は、`case`、`perform`、`handle` が自分で一段を開く。

## 実装すること

### 1. 構文

式に、ラムダ `\p1 … pn -> e`（`n ≥ 1`）を足す。
引数のパターンは、等式の引数と同じ `PatAtom` とする。
本体は `Expr` であり、できるだけ右へ伸びる。

ラムダは、式の規則の一番外側（`Expr` と `Expr_N`）にだけ置く。
そのため、関数の引数、演算子の項、三項演算子の真の枝にラムダを置くときは、括弧で囲む。
たとえば `map (\x -> x + 1) xs` と書き、`map \x -> x + 1` とは書かない。
三項演算子の偽の枝は `Expr` なので、`c ? f : \x -> x` は括弧なしで書ける。
`Expr` か `Expr_N` を取るすべての位置では、括弧なしで書ける。たとえば、等式とガードの右辺、`case` の枝とガードの右辺、ハンドラの節の右辺、`case`、`handle`、`assume` の対象、括弧、リストの要素、レコードのフィールドの値である。

文法に、トークン `Backslash <- '\\'` と、規則 `Lambda <- Sp Backslash (!SymId PatAtom)+ SpN Arrow SpN Expr` と、その `_N` 版を足す。
構文は、正本の文法 `grammar/Emet.hpeg` と、その構文木を変換する `src/cst.rs` に足す（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
引数の無い `\ -> e` は、今の構文の誤り `E01009` にする。

ラムダは、構文の入れ子の段数を一段開く。
`own_levels` に `Lambda` を足し、本体はその内側で数える。

### 2. 有効範囲と捕捉

ラムダの引数のパターンの変数は、本体の中でだけ見える。
本体からは、ラムダを書いた場所で見えるすべての変数が見える。
これには、等式の引数のパターン変数、`case` の枝の変数、`where` の束縛、ハンドラの節の変数、外側のラムダの引数が入る。
引数の変数が外側の変数と同じ名前のときは、引数の変数が外側の変数を隠す。
この規則は、等式の引数と `case` の枝の今の規則と同じである。

`where` の束縛から等式の引数が見えない規則（[ADR 0001](0001-language-core-syntax-and-evaluation.md)）は変えない。
`where` の束縛の右辺に書いたラムダも、等式の引数を捕捉できない。

### 3. 評価

ラムダの式を評価すると、関数の値ができ、本体は評価しない。
ラムダの式を評価する作用は `<>` である。
関数の値を呼ぶと、引数を左から右へ正格に評価してパターンと照合し、本体を評価する。
引数のパターンに `lazy` を付けたときは、等式の引数と同じく遅延評価する。

引数が二つ以上のラムダは、等式と同じく、すべての引数がそろったときに引数のパターンを照合し、それまでは部分適用できる。
引数のパターンが変数か `_` だけのときは、`\p1 p2 -> e` と `\p1 -> \p2 -> e` は同じ引数に同じ値を返す。
ラムダの本体の末尾の呼び出しは、等式の本体と同じく末尾呼び出しの最適化を受ける。

### 4. パターンと網羅性

ラムダは、引数のパターンを持つ 1 本の等式の関数として、今の網羅性の検査にかける。
網羅しないパターン（例：`\(Just x) -> x`）は、等式と同じく `E02103` にする。
使わない引数の変数は、等式と同じく `E07102` の警告にする。

### 5. 型検査

推論の向きでは、各引数に新しい推論変数を与えてパターンと照合し、本体の型 `τ` と作用 `ε` を推論する。
ラムダの型は `?a1 -> … -> ?an -> <ε> τ` である。
内側の `n - 1` 個の矢印の作用は `<>` とする。
これは、`n` 個の引数を持つ等式で、`n` 番目より前の矢印に作用を書けない規則（`E04004`）と同じ形である。

検査の向きでは、期待する型 `ρ` に対して、次の順に検査する。

1. `ρ` から矢印を `n` 個はがし、`σ1 -> … -> σn -> <ε> ρr` の形を得る。はがす途中で推論変数に当たったときは、その推論変数を新しい推論変数どうしの矢印 `?a -> <?e> ?r` に解いてから続ける。矢印でも推論変数でもない型に当たったときは、今の型の不一致の診断にする。
2. 各引数のパターン `pi` を、`σi` に対して照合する。
3. 本体を `ρr` に対して検査する。本体の作用は `ε` に収まらなければならない。
4. 内側の `n - 1` 個の矢印の作用は `<>` とし、期待する型の対応する作用と、今の行の単一化で合わせる。

期待する型が `forall` の型のときと、引数の型が `forall` の型のとき（ABS-check）の規則は、[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の実装すること 2 で決める。
この ADR を [ADR 0076](0076-add-rank-n-types-and-type-operators.md) より先に実装したときは、引数の型は単相の型だけである。

シグネチャの無い `where` の束縛 `g = \x -> x` は、引数の無い束縛なので、今の規則のとおり汎化しない。
`g` を多相に使うには、`g` にシグネチャを書くか、`g x = x` と等式で書く。

### 6. 実行系

直接評価器は、ラムダを名前の無い `FnDef` にし、その値を、ラムダを評価した場所の環境を `defining` に持つ `RuntimeVal::PartialFn` で表す。

mCore への降下は、ラムダを、囲む関数の名前と通し番号から作る名前（`__lambda_<関数名>_<番号>`）の関数に持ち上げる。
ラムダが捕捉した変数は、持ち上げた関数の先頭の引数にし、ラムダの値は `FrontendExpr::Closure` で表す。
囲む関数が型クラスの辞書の引数を持つときは、本体が使う辞書も捕捉した変数に入れる。
これは、`where` の捕捉変数を降下する今の経路（[ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md)）と同じ形である。

### 7. ツール

整形器 `src/fmt.rs` は、ラムダを `\p1 p2 -> e` の形に整える。
LSP は、ラムダの引数のホバーで型を表示し、定義への移動と意味のトークンで引数を変数として扱う。
`src/scope.rs` の名前の解決、`src/lint.rs` の未使用の変数の検査、`src/pattern.rs` の網羅性の検査、`src/effects.rs` の作用の検査に、ラムダを足す。
[ADR 0048](0048-check-inductive-contracts.md) の帰納的契約の検査は、ラムダを含む関数を、今の対応しない式と同じく対象から外す。

### 8. 仕様書と README

仕様書の「分岐と網羅性」の項（[docs/specifications.md:148](../specifications.md)）の「`if` と無名ラムダ式を持たず」を「`if` を持たず」に書き換え、ラムダの構文、有効範囲、評価、型検査を書く。
README は、README.md の構文の項（60 行の Layout-independent syntax）と README.ja.md の同じ項（63 行）に、ラムダを足す。どちらも、この ADR と同じ変更で直す。

## 実装しないこと

- ラムダの引数に型を注釈する構文（`\(x :: T) -> e`）。Emet は式の中の型の注釈を持たない（[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md) の調査した事項）。
- 複数の等式やガードを持つラムダ（GHC の `\case` と `\cases` にあたるもの）。
- 関数の引数の位置と中置演算子の項に、括弧なしでラムダを置くこと（GHC の BlockArguments と Haskell 2010 の形）。
- 演算子のセクション（`(+ 1)`）。

## 型とデータ構造

```rust
// src/syntax.rs
pub enum Expr {
    // 今のバリアントはそのまま
    Lambda {
        params: Vec<Spanned<Pattern>>,    // 1 個以上
        body: Box<Spanned<Expr>>,
    },
}
```

mCore と mCore IR には、新しい形を足さない。
ラムダは、持ち上げた関数と `FrontendExpr::Closure` で表す。

## 不変条件

- I1: `\p1 … pn -> e`（`n ≥ 1`）は式として解析され、本体はできるだけ右へ伸びる。`n = 0` は `E01009` になる。
- I2: ラムダの本体は、ラムダを書いた場所で見える変数を参照でき、引数の変数は同じ名前の外側の変数を隠す。
- I3: ラムダの式の評価は本体を評価せず、その作用は `<>` である。
- I4: 引数のパターンが変数か `_` だけのとき、`\p1 p2 -> e` と `\p1 -> \p2 -> e` は同じ引数に同じ値を返す。引数が二つ以上のラムダは部分適用できる。
- I5: 推論の向きのラムダの型は `?a1 -> … -> ?an -> <ε> τ` であり、内側の `n - 1` 個の矢印の作用は `<>` である。
- I6: 検査の向きのラムダの引数は、期待する型の対応する引数の型を受け取り、本体の作用は期待する型の最後の矢印の作用に収まる。
- I7: 網羅しない引数のパターンを持つラムダは `E02103` になる。
- I8: ラムダは構文の入れ子の段数を一段開き、段数が `MAX_SYNTAX_DEPTH` を超えると `E01009`（syntax nesting depth exceeds maximum）になる。
- I9: ラムダを含むプログラムは、直接評価器と mCore から Wasm への経路で同じ結果を返す。
- I10: ラムダを含まない、この ADR の前に型検査を通ったプログラムは、この ADR の後も型検査を通り、最上位の束縛の型も変わらない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `f x = \y -> x + y` と `f :: Int -> Int -> Int` | 通る、`f 1 2` は `3` | I1, I2 |
| `g :: Int` と `g = \ -> 1` | `E01009` | I1 |
| `h = \x -> x + 1 * 2`（`h :: Int -> Int`） | 本体は `x + 1 * 2`、`h 1` は `3` | I1 |
| `map \x -> x xs` | `E01009`（引数の位置のラムダには括弧が要る） | I1 |
| `sel :: Bool -> (Int -> Int) -> Int -> Int` と `sel c f = c ? f : \x -> x` | 括弧なしで通る | I1 |
| `k :: Int -> Int` と `k x = (\x -> x * 2) 3`（外側の `x` を隠す） | `k 10` は `6` | I2 |
| `k :: (Unit -> <Console> Unit) -> Int` と `k _ = 1` のもとで `k (\_ -> perform Console.print "x")` | 何も表示せず `1` を返す | I3 |
| `add = \x y -> x + y` と `add2 = \x -> \y -> x + y`（ともに `Int -> Int -> Int`） | `add 1 2` と `add2 1 2` は `3`、`map (add 1) [1, 2]` は `[2, 3]` | I4 |
| シグネチャの無い `where` の `w = \x _ -> perform Console.print x` | `w` の型は `String -> ?b -> <Console> Unit` の形 | I5 |
| `inc :: List Int -> List Int` と `inc xs = map (\x -> x + 1) xs` に `[1, 2]` | `x` は `Int` を受け取り、結果は `[2, 3]` | I6 |
| `run :: (Int -> Unit) -> Int` のもとで `run (\_ -> perform Console.print "x")` | 作用が `<>` に収まらないので今の作用の診断 | I6 |
| `fromJust' :: Maybe Int -> Int` と `fromJust' = \(Just x) -> x` | `E02103` | I7 |
| `sum2 :: (Int, Int) -> Int` と `sum2 = \(a, b) -> a + b` | 網羅するので通る | I7 |
| 256 段目にラムダを置いた入れ子 | 通る | I8 |
| 257 段目にラムダを置いた入れ子 | `E01009`（syntax nesting depth exceeds maximum） | I8 |
| 表の I1 から I7 のうち通るプログラム | 直接評価器と Wasm で同じ結果 | I9 |
| 今の `tests/` と `stdlib/` の `.emet` のうち、この ADR の前に型検査を通るもの | 通り、最上位の束縛の型が変わらない | I10 |

## 受けいれ条件

- A1: `cargo test` が、今あるテストと、この ADR のテストを含めて通る。
- A2: 整形器が、ラムダを含むソースを整えた結果を再び整えても変わらない。
- A3: 仕様書と README が、ラムダの構文、有効範囲、評価、型検査を書いている。
- A4: `docs/budgets.md` の LSP の予算を、`bin/budget-check` が超えない。`docs/budgets.md` に型検査の予算は無いので、型検査の時間は予算の対象にしない。

## テスト設計

テストは、今ある `tests/adr0073.rs` と同じ形の `tests/adr0079.rs` に置く。
テストの名前は、不変条件を `adr0079_i<番号>_<内容>`、受けいれ条件を `adr0079_a<番号>_<内容>` とする。

- `adr0079_i1_parses_lambdas`：表の I1 の 5 行。解析の結果の `Expr::Lambda` の形も確かめる。
- `adr0079_i2_captures_outer_variables`：表の I2 の 2 行。
- `adr0079_i3_lambda_creation_is_pure`：表の I3 の行。直接評価器で、表示が無いことを確かめる。
- `adr0079_i4_multi_parameter_lambdas_curry`：表の I4 の行。
- `adr0079_i5_infers_inner_arrows_pure`：表の I5 の行。
- `adr0079_i6_checks_parameters_against_expected`：表の I6 の 2 行。
- `adr0079_i7_checks_exhaustiveness`：表の I7 の 2 行。
- `adr0079_i8_counts_lambda_nesting`：表の I8 の 2 行。
- `adr0079_i9_lambdas_agree_across_backends`：表の I9 の行。
- `adr0079_i10_programs_without_lambdas_are_unchanged`：`tests/` と `stdlib/` の `.emet` を型検査し、最上位の束縛の型を、`9381e9a` の型検査器で作って記録した固定ファイルと比べる。
- `adr0079_a2_format_is_idempotent`：表の I1 から I7 のソースを整形器に 2 回かけ、結果を比べる。
- A3 は手で確かめ、A4 は `bin/budget-check` で確かめる。

テストは実装より先に書き、失敗することを確かめてから実装する。

## トレードオフ

### 得るもの

高階関数に渡す小さな関数を、その場で書ける。
等式の引数を使う関数を、`where` の関数と部分適用を経ずに作れる。
[ADR 0076](0076-add-rank-n-types-and-type-operators.md) を実装した後は、ランク N の型の引数に、多相な関数をその場で渡せる。

### 失うもの、費用

[ADR 0001](0001-language-core-syntax-and-evaluation.md) が挙げた単純さの一部を手放す。
構文に `Expr` の一番外側の形が一つ増え、AST、整形器、LSP、名前の解決、網羅性、作用、二つの実行系に、ラムダの場合が増える。
`Expr::Case` を扱うファイルは 14 個あり（`rg -l "Expr::Case" src`）、ラムダもおおむね同じ数のファイルに手が入ると見込む（見積もり）。

本体ができるだけ右へ伸びるので、ラムダの後ろに続けて書いた式は本体に入る。
たとえば `\x -> x + 1 == 2` の `== 2` は本体に入る。
引数の位置で括弧を忘れたとき（`map \x -> x xs`）は、`E01009` になる。

`where` の束縛から等式の引数が見えない規則と、ラムダから見える規則が並ぶ。
`where` の右辺のラムダは等式の引数を捕捉できないので、利用者は二つの規則を区別する必要がある。

注釈の無いラムダは、期待する型の無い位置では引数を多相に使えない。
推論の向きでは引数に新しい推論変数を与え、推論変数は単相の型にだけ解くからである。[ADR 0076](0076-add-rank-n-types-and-type-operators.md) を実装した後も同じである。

### 比べた案

Haskell 2010 は、ラムダを中置演算子の最後の項にも置ける（`x + \y -> y`）。
GHC の BlockArguments は、さらに関数の引数の位置にも括弧なしで置ける（`f \x -> e`）。
どちらも括弧を減らすが、本体が右へ伸びるので、ラムダの後ろに何が続くかを読み手が判断しにくくなる。
この ADR は、ラムダを `Expr` の一番外側にだけ置き、ほかの位置では括弧を求める。
これは Haskell 2010 より狭い。

## 既存の ADR との関わり

- [ADR 0001](0001-language-core-syntax-and-evaluation.md) は、実装しないことに無名ラムダ式を入れている。この ADR を採択するときは、[ADR 0001](0001-language-core-syntax-and-evaluation.md) の「実装しないこと」の無名ラムダ式の項目を、この ADR が置き換える（replace）と記録する。
- [ADR 0076](0076-add-rank-n-types-and-type-operators.md) は、実装すること 2 の「ラムダの検査」で、この ADR のラムダの検査の向きに ABS-check を足す。どちらを先に実装してもよい。
- [ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md) の `Closure` への降下を、ラムダの持ち上げにも使う。

## 参考文献

- [Haskell 2010] S. Marlow (ed.). Haskell 2010 Language Report, Chapter 3 Expressions. https://www.haskell.org/onlinereport/haskell2010/haskellch3.html 。ラムダが右へできるだけ伸びるメタ規則は、検索の結果の抜粋で確かめた。ラムダを中置演算子の最後の項に置ける文法の形は、記憶による（本文は確かめていない）。
- [GHC BlockArguments] GHC User's Guide, More liberal syntax for function arguments. https://haskell.org/ghc/docs/latest/html/users_guide/exts/block_arguments.html 。検索の結果の抜粋で確かめた。
- [Peyton Jones ほか 2007] は [ADR 0076](0076-add-rank-n-types-and-type-operators.md) の参考文献のとおり。
