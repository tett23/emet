# ADR 0076: System Fω の型（ランク N の全称型と型演算子）を入れる

Status: superseded-pending [{"part":"実装すること","by":["docs/adr/0077-row-kind-and-row-parameterized-types.md"],"kind":"supplement","note":"実装すること 7 の束縛変数の種類の表し方と、行の変数のカインドの構文を補う"},{"part":"実装すること","by":["docs/adr/0078-prenex-kind-polymorphism.md"],"kind":"supplement","note":"実装すること 7 の決まらないカインドを * に倒す既定を、宣言の先頭での一般化に変える"},{"part":"実装しないこと","by":["docs/adr/0078-prenex-kind-polymorphism.md"],"kind":"supplement","note":"カインド多相のうち、宣言の先頭で量化するものを足す"}]

## 文脈

Emet の型システムは、最上位シグネチャを必須とする Hindley-Milner 型推論に、高階カインド（HKT）、型クラス、GADTs、依存型と精製型を足したものである（[ADR 0003](0003-type-system-hkt-dependent-refinements.md)）。
全称量化は、シグネチャの先頭で暗黙に行うものだけである。
型の内側に全称型を書くことはできず、型の式に `forall` に当たる構文も無い。

System Fω は、二つの要素を持つ型の体系である。
一つは System F の要素で、型の内側のどこにでも全称型 `∀a. T` を置ける。
もう一つは型演算子の要素で、型から型への関数（型レベルのラムダ）を型として書き、カインド `*` と `κ1 -> κ2` で検査する。
Emet の HKT は、二つ目の要素のうち、型構築子を型の変数として扱う部分だけを持つ。
型の内側の全称型と、型構築子でない型演算子（部分適用した型シノニムなど）は持たない。

この二つが無いため、Emet では次のものを型で書けない。

- 多相な関数を引数に取る関数（例：`(forall a. a -> a) -> (Int, Bool)`）。自然変換 `forall a. f a -> g a` を引数やフィールドに持つ関数とデータもここに入る。
- 局所的に型を隠すための、ランク 2 の型による型の閉じ込め（例：`runST` の形の `forall s.`）。
- 型構築子でない型演算子を高階の型の引数に渡すこと（例：`type Pair a = (a, a)` の `Pair` を `f :: * -> *` に渡す）。

一方で、注釈の無い項に System Fω の型を推論することは決定可能でない。
System F で、注釈の無い項の型付け可能性と型検査はどちらも決定不能である（[Wells 1999]）。
型演算子を持ち込むと、型の単一化が高階の単一化になり、これも一般には決定不能である（[Goldfarb 1981]）。
これに対して、すべての束縛に型を注釈した項の型検査は決定可能である。
そのため、この ADR は、System Fω の型を書けるようにしつつ、推論は注釈を手がかりにした決定可能な範囲に絞る。

## 用語

この ADR では、次の語を次の意味で使う。

- 推論変数：型検査が解を求める未知の型。今の `Ty::Meta`。この ADR では `?f` と書く。
- スコーレム：どの型とも等しくない、名前だけの型の定数。今の `Ty::Skolem` と `RowTail::Skolem`。
- スコーレム化：`forall` の束縛変数を新しいスコーレムに置き換えること。
- 具体化：`forall` の束縛変数を新しい推論変数に置き換えること。
- レベル：推論変数とスコーレムを作った時点の、スコーレム化の入れ子の深さ。レベルが大きいほど内側である。
- 剛体：型構築子、スコーレム、束縛された型の変数のどれか。推論変数でないもの。
- 頭の正規形：型の適用の頭にある型シノニムの適用を、引数がそろう限り展開した形。
- 単相の型：`forall` を含まない型。
- 可述的：推論変数を単相の型にだけ解くこと。推論変数を `forall` の型に解くことを非可述的と呼ぶ。
- 単純な包摂：期待する型の先頭の `forall` をスコーレム化し、推論した型の先頭の `forall` を具体化してから、本体を単一化で比べること。
- 深い包摂：単純な包摂に加えて、関数の矢印の引数と戻り値の内側の `forall` まで具体化（深い具体化）やスコーレム化（深いスコーレム化）をして比べること。
- Miller パターン：推論変数が、互いに異なる束縛変数だけに適用された形（[Miller 1991]）。パターン照合（`case` と等式の引数の照合）とは別の語である。

## 調査した事項

この節のソースの行番号は、`origin/main` の [0f8c006](https://github.com/tett23/emet/commit/0f8c0068aa2d8bad9fb0e9ac04da314a2104ee61) のものである。

### 今のカインドと型の表現

カインドは `Kind::{Star, Value(String), Arrow, Var(usize)}` の 4 つで表す（[src/typesys.rs:548-553](../../src/typesys.rs)）。
`Value` は `Vec (n :: Int) a` の `n` のような、値を添字に取るパラメータのカインドである。
`KindChecker` は、代入表と occurs check を持つカインドの単一化器である（[src/typesys.rs:2571-2645](../../src/typesys.rs)）。
型の適用 `f a` では、新しいカインドの変数 `k1 -> k2` を `f` のカインドと、`k1` を `a` のカインドと単一化する（[src/typesys.rs:2843-2872](../../src/typesys.rs)）。

推論で使う型 `Ty` は、カインドを持たない（[src/typesys.rs:634 の `enum Ty`](../../src/typesys.rs)）。
`Ty::Skolem(usize, String)` と `Ty::Meta(usize)` は、レベルを持たない（[src/typesys.rs:657-658](../../src/typesys.rs)）。
全称量化の変数は、`Scheme` の `ty` の中の `Ty::Var` として暗黙に表す（[src/typesys.rs:878-881](../../src/typesys.rs)）。
`Ty` に全称型を表すバリアントは無く、型の式 `TypeExpr` にも無い（[src/syntax.rs:367-407](../../src/syntax.rs)）。

予約語は、文法の `Reserved` の規則が決める（[grammar/Emet.hpeg:718-720](../../grammar/Emet.hpeg)）。
`forall` は `Reserved` にも、LSP とレイアウトが使う `CORE_KEYWORDS`（[src/syntax.rs:700-721](../../src/syntax.rs)）にも無い。
`git grep -n -w forall origin/main -- '*.emet'` は 0 行を返し、`.emet` のソースに `forall` という識別子は無い。

### 型の適用の単一化

`decompose_app` は、型を「頭」と「最後の引数」に分ける（[src/typesys.rs:754-770](../../src/typesys.rs)）。
`List a`、`Maybe a`、2 要素のタプル（`__Tuple2 a b`）、純粋な関数（`__Fun a b`）も、この形に直す。
単一化は、両辺をこの形に分けて、頭どうしと引数どうしを単一化する（[src/typesys.rs:4361-4369](../../src/typesys.rs)）。
この規則は、型の適用が生成的である（`f a ~ g b` なら `f ~ g` かつ `a ~ b`）ことを前提にしている。
型レベルのラムダがあると、この前提は成り立たない。
エフェクト付きの関数を `p a b` の形に当てはめるときは、行を `<>` に単一化しようとする（[src/typesys.rs:4374-4388](../../src/typesys.rs)）。

### 型シノニム

型シノニムは、引数の数がちょうどそろったときだけ展開する（[src/typesys.rs:3158 の `lower_type_expr_aliases`](../../src/typesys.rs)）。
引数が足りないときも多すぎるときも、展開せずに `Ty::App` を積む。
カインド検査では、型シノニムのパラメータを本体から推論せず、すべて `*` とする（[src/typesys.rs:2712-2717](../../src/typesys.rs)）。

### 確かめた制限

次の 3 つは、手元の `target/debug/emet`（12 月 13 日のビルド、`e053111` の版）で `emet build <file> --emit mcore-ir -o /dev/null` を動かして確かめた。
`e053111` と `0f8c006` のあいだの `src/typesys.rs` の差分は、この 3 つに関わる箇所（型の適用のカインド、型シノニムのカインド、`default_star` の呼び出し）を変えていない。
`0f8c006` でのビルドでは確かめ直していない（未確認）。

| 入力 | 結果 |
| --- | --- |
| `data Proxy t = Proxy` のもとで `p2 :: Proxy Maybe` | `E02110 kind mismatch in type argument: expected '*', found '* -> *'` |
| `type App f a = f a` のもとで `x :: App Maybe Int` | 同じ `E02110` |
| `data A f = A (B f)` を `data B g = B (g Int)` より前に書き、`x :: A Maybe` | 同じ `E02110`。二つの `data` の順を逆にすると通る |

3 つ目の原因は、`data` の宣言ごとにパラメータのカインドを `default_star` で `*` に確定させることにある（[src/typesys.rs:8022-8031](../../src/typesys.rs)）。
後の宣言が決めるはずのカインドの変数を、前の宣言の時点で `*` に倒してしまう。

修飾付きの型名 `TypeExpr::QualifiedCon` は、定義のカインドを引かずに常に `*` を返す（[src/typesys.rs:2727](../../src/typesys.rs)）。
これを高階の位置に置いたときに誤って弾くかは、動かして確かめていない（未確認）。

### 今の双方向の検査とスコーレム

型検査器は、すでに検査と推論の二つの方向を持つ。
`check_expr` は期待する型を受け取って式を検査し（[src/typesys.rs:4705](../../src/typesys.rs)）、`infer_expr` は式の型を推論する（[src/typesys.rs:4871](../../src/typesys.rs)）。
これは、GADT の分岐の型の精製のために [ADR 0003](0003-type-system-hkt-dependent-refinements.md) の実装すること 4 が入れた両方向の型検査である。

最上位シグネチャの暗黙に量化した変数は、`rigidify_scheme` が型の変数と行の変数をスコーレムに置き換える（[src/typesys.rs:3954-3985](../../src/typesys.rs)、呼び出しは 8824 と 8914 行）。
変数を参照するときは、`instantiate_scheme` が量化した変数を推論変数に置き換える（[src/typesys.rs:3869](../../src/typesys.rs)、呼び出しは 4891、4915、4936、5108 行）。
GADT の構築子の変数は、`unify_gadt_pattern` が `fresh_skolem` でスコーレムに置き換える（[src/typesys.rs:6435-6445](../../src/typesys.rs)）。
GADT の分岐の局所的な型の等式は、`unify_gadt_pattern` の引数 `local_eqs` に集め（[src/typesys.rs:6436](../../src/typesys.rs)）、`subst_skolem` で型に当てる（[src/typesys.rs:3453](../../src/typesys.rs)）。
スコーレムの漏れを検査する処理は無い（`rg -n "escap" src/typesys.rs` は 0 行）。

### 実行系と型クラスの証拠

直接評価器と mCore の降下は、`Ty` をほとんど参照しない。
`rg -c "typesys::|Ty::"` は、`src/eval.rs`、`src/compiler/mcore.rs`、`src/compiler/mcore_ir.rs`、`src/compiler/mod.rs` でそれぞれ 1 件を返した。

一方で、降下は型検査が記録した具体化した型を使う。
利用者が定義した型クラスの制約を持たない関数は、具体化した型の組ごとに複製して降下し、具体化した型に型変数が残る参照は、複製を作らずに従来の経路で降下する（[docs/specifications.md:177-178](../specifications.md)）。
利用者が定義した型クラスの制約を持つ関数は、辞書引数と単相化で降下する（[docs/specifications.md:182](../specifications.md)、[src/compiler/mcore.rs:716 の `ensure_monomorphic_spec`](../../src/compiler/mcore.rs)）。
標準クラスのインスタンスは、型検査が呼び出し元で解いた証拠を渡す（[ADR 0054](0054-pass-standard-class-evidence.md)）。
どれも、呼び出し元で型が決まることを前提にしている。

### 評価の順

Emet は、関数の引数を左から右へ正格に評価する。
`where` の 0 引数の束縛と `lazy` を付けた対象だけを、遅延してメモ化する（[docs/specifications.md:13](../specifications.md)）。

### 局所束縛の汎化

`where` の局所束縛は、等式が引数を持つときだけ汎化する（[src/typesys.rs:8999-9004](../../src/typesys.rs)）。
引数を持たない束縛は、推論した型をそのまま使い、汎化しない。
これは、構文で決める値の制限と同じ働きをする。
汎化は、型に残った推論変数と行の推論変数を型の変数に置き換えるだけで、束縛の作用を見ない（[src/typesys.rs:4093-4116 の `generalize`](../../src/typesys.rs)）。

### 推論の決定可能性についての文献

- System F で、注釈の無い項の型付け可能性と型検査は同値で、どちらも決定不能である（[Wells 1999]）。
- 任意ランクの全称型は、シグネチャの注釈を手がかりにした双方向の型検査で、可述的に扱える（[Peyton Jones ほか 2007]）。
- 2 階の単一化は決定不能である（[Goldfarb 1981]）。一方、Miller パターンに限れば、単一化は決定可能で、解があれば最も一般的な解を持つ（[Miller 1991]）。この単一化は βη 同値を法とする。
- GHC は、提案 #287 で、深い包摂をやめた。提案を採択する推薦文は、深い包摂が精緻化で η 展開を入れ、プログラムの意味を変えることを理由に挙げている（[GHC #287]）。
- Haskell 2010 は、カインドを宣言の依存関係のまとまりごとに推論し、決まらない部分を `*` に倒すと定める（[Haskell 2010 4.6]、本文は二次情報で確かめた）。

## 実装すること

### 1. `forall` の構文

型の式に `forall binder+ . T` を足す。
`binder` は、型の変数 `a` か、カインドの注釈付きの `(a :: κ)` である。
`binder` は一つ以上で、無いときは構文エラーにする。
カインドの注釈は、`data` のパラメータと同じ `KindExpr` を使う。

`forall` を置ける位置は、シグネチャ全体、関数の矢印の引数と戻り値、構築子のフィールド、`forall` の本体である。
型の適用の引数（`List`、`Maybe`、タプルの要素、`data` の型の引数、型シノニムの引数）には置けず、置いたときは `E02121` にする。

`forall` を予約語にする。
文法の `Reserved` に `KwForall` を足し、`CORE_KEYWORDS` と仕様書の予約語の一覧にも足す。
`forall` の無いシグネチャは、今と同じく、自由な型の変数を先頭で暗黙に量化する。

`forall` が束縛する変数は、エフェクト行の変数にもなれる。
変数が `<|e>` や `<E | e>` の行の末尾に現れるとき、その変数は行の変数である。
同じ変数を型の位置と行の位置の両方で使うと `E02110` にする。
行の変数のために新しいカインドの構文は足さない。

構文は、正本の文法 `grammar/Emet.hpeg` と、その構文木を変換する `src/cst.rs` に足す（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
`src/syntax.rs` の型の式、整形器 `src/fmt.rs`、LSP のホバーの表示も合わせて直す。

### 2. ランク N の型検査

型検査は、[Peyton Jones ほか 2007] の双方向の型検査に従う。
期待する型が `forall` の型のときはスコーレム化して検査し、推論した型が `forall` の型のときは具体化する。
型検査は可述的とする。

部分型の比較は単純な包摂とし、深い包摂は行わず、η 展開を入れない。
Emet は正格評価とエフェクトを持つので、η 展開は、エフェクトが起きる時点と、引数を評価する時点を変えてしまう。
この選び方は [GHC #287] の理由と同じである。
本体の比較には、`Nat <: Int <: Rat` の拡大を含む今の単一化を使う。

二つの `forall` の型を単一化で比べるときは、束縛変数の数と、順に並べた束縛変数の種類（カインドか行か）とカインドが一致することを求める。
一致すれば、両辺の束縛変数を同じ新しいスコーレムに置き換えて本体を比べる（α 同値）。

ランク 2 以上の型を持つ変数は、注釈から型を受け取る。
等式の引数は、最上位シグネチャの対応する引数の型を受け取る。
パターン照合の変数は、構築子のフィールドの型を受け取る。
ラムダの引数は、検査の向きでは、期待する型の対応する引数の型を受け取る（下の「ラムダの検査」）。
シグネチャの無い `where` の局所束縛は、今と同じく、引数を持つときだけ推論して汎化する。
局所束縛そのものがランク 2 以上の型を持つときは、その束縛にシグネチャを書く。

`forall` のスコーレム化が作ったスコーレムについて、次の二つは `E02116` にする。

- スコーレムが、具体の型や別のスコーレムと単一化される（多相性が足りない）。
- スコーレムが、そのスコーレムより外側のレベルの推論変数の解に入る（スコーレムの漏れ）。

行のスコーレムにも同じ規則を当てる。
GADT のパターン照合が作るスコーレムとの不一致は、今の診断のままにする。

ランク N の型検査のために、新しい双方向の検査器は作らない。
GADT のために入った今の仕組みを、次のように広げて使う。

| 今の仕組み | ランク N での使い方 |
| --- | --- |
| `check_expr` と `infer_expr` の二つの方向 | `check_expr` に、期待する型が `Ty::Forall` のときにスコーレム化してから本体を検査する枝を足す。関数の適用の引数は、今も、関数の型が分かっていれば仮引数の型に対して `check_expr` で検査している（[src/typesys.rs:5228-5255](../../src/typesys.rs)）ので、そのまま使う |
| `rigidify_scheme`（シグネチャの暗黙の変数のスコーレム化） | `Ty::Forall` の束縛変数を受け取れるように引数を広げ、内側の `forall` のスコーレム化にも使う |
| `instantiate_scheme`（参照した変数の具体化） | `Ty::Forall` の束縛変数（行の変数を含む）を受け取れるように引数を広げ、推論した型の先頭が `Ty::Forall` のときにも使う。制約の無い `forall` では、制約の義務（`pending_classes`）と辞書の呼び出し位置（`pending_calls`）を積まない |
| `fresh_skolem` と `fresh_row_skolem` | そのまま使い、レベルと出どころ（`SkolemOrigin`）を足す |
| `local_eqs` と `subst_skolem`（GADT の局所的な型の等式） | 検査と単一化が引き回すので、ランク N の経路でもそのまま通る。ランク N は型の等式を足さない |
| スコーレムの漏れの検査 | 今は無いので新しく書く。`forall` のスコーレムにだけ当て、GADT のスコーレムには当てない（I4） |

Odersky と Läufer の体系（[Odersky と Läufer 1996]。Hindley-Milner の型推論に、型のスキームの明示の注釈を足した体系）の規則だけを採り、期待する型を内へ運ぶ検査を持たない形は採らない。
GADT の検査が、期待する型を内へ運ぶ検査に頼っているからである。
`check_expr` の `case` は、期待する型を局所的な型の等式で書き換えてから、各枝に渡している（[src/typesys.rs:4787](../../src/typesys.rs)）。
期待する型が無い `infer_expr` の `case` では、各枝の型を推論してから合わせる（[src/typesys.rs:5404](../../src/typesys.rs)）。
したがって、GADT と共有できるのは期待する型を運ぶ経路であり、この ADR はその経路にスコーレム化の枝を足す。
もう一つの理由は、式のラムダ（[ADR 0079](0079-lambda-expressions.md)、提案中）の引数に、期待する型を運ぶためである。
なお、包摂の判定は、どちらの規則を採っても、§2 の単純な包摂にとどめる。

#### ラムダの検査

[ADR 0079](0079-lambda-expressions.md) が入れる式のラムダ `\p1 … pn -> e` を、[Peyton Jones ほか 2007] のラムダの二つの規則で検査する。
検査の向きの規則（以下 ABS-check）は、引数に多相な型を渡せる。
推論の向きの規則は、引数に単相の型だけを渡す。

ラムダの検査の向きと推論の向きの規則は、[ADR 0079](0079-lambda-expressions.md) の実装すること 5 が決める。
ABS-check は、検査の向きの規則に次の二つを足す。

1. 期待する型 `σ` が `forall` の型なら、矢印をはがす前に、§2 のとおりスコーレム化する。
2. はがした引数の型 `σi` が `forall` の型のとき、引数のパターン `pi` が変数なら、その変数は `σi` をそのまま受け取る。`pi` が変数でも `_` でもないときは、`σi` を具体化してから照合する。

推論の向きの規則は変えない。
推論変数は可述的に単相の型にだけ解くので、本体で引数を多相に使うラムダは、期待する型が無ければ型が付かない。
たとえば、シグネチャの無い `where` の束縛 `w = \g -> (g 1, g True)` は、`g` を `Int` と `Bool` の両方に使うので、今の型の不一致の診断になる。

ラムダの式を評価する作用は `<>` なので、ラムダを `forall` の型の引数に渡しても、§3 の `E02122` にはならない。

### 3. 作用を持つ式の多相化の制限

スコーレム化して検査する式は、その式を評価する作用が純粋（`<>`）でなければならない。
対象は、`forall` の型の引数に渡す式と、`forall` を含むシグネチャを持つ引数の無い `where` の束縛である。
作用が純粋でないときは `E02122` にする。
ここで言う作用は、式を評価すること自体の作用であり、式の値である関数を呼んだときの作用ではない。
たとえば、`forall e. (Int -> <|e> Int)` の引数に渡す部分適用は、評価しても作用を起こさないので、この制限に当たらない（部分適用の位置にエフェクトを書けないことは [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) が決めている）。

この制限を置く理由は、Emet が型を消し、型の抽象が評価を遅らせないことにある。
値呼びの System F に作用を足した体系では、型の抽象 `Λa. e` を値として扱い、具体化のたびに `e` を評価することが多い（この節の筆者の理解で、文献では確かめていない）。
Emet では、`forall` の型の式は一度だけ評価され、引数の無い `where` の束縛はメモ化されるので、作用の結果を別の型の具体化のあいだで共有する。
エフェクトの操作は自分の型の変数を持てる（[src/typesys.rs:1139-1145 の `EffectOpInfo` の `extra_vars`](../../src/typesys.rs)）ので、共有した結果が型の安全性を壊す例を作れるかもしれない。
そのような例を作れるかは確かめていない（未確認）ので、この制限は安全側に倒したものである。

この制限は、今の局所束縛の扱い（引数を持たない束縛を汎化しない）を、`forall` で明示した多相化にも広げたものになる。
Koka は、状態のエフェクトの型付けによって、構文上の値の制限を使わずに let 多相と状態を両立させている（[Leijen 2014] の要旨）。
Emet でも、作用の行を見て制限を緩める余地があるが、この ADR では緩めない。

### 4. 型演算子としての型シノニム

型シノニムを、名前の付いた型演算子として扱う。
`type Pair a = (a, a)` の `Pair` は、引数を与えずに書くと、カインド `* -> *` の型である。
型シノニムのパラメータのカインドは、本体から推論する。
`type App (f :: * -> *) a = f a` のように注釈も書ける。

型シノニムの適用は、引数がそろったら展開する。
引数が多すぎるときは、パラメータの数だけの引数で展開し、残りの引数をその結果に適用する。
引数が足りないときは、展開せずに `Ty::SynApp` として持つ。

型シノニムの定義が自分自身を直接または間接に参照するときは `E02120` で拒否する。
この制限があるので、型の正規化は止まる。
型シノニムの展開は、カインドで型付けした型レベルの単純型付きラムダ計算の β 簡約になり、単純型付きラムダ計算は強正規化性を持つからである。

名前の無い型レベルのラムダの構文は足さない。
型シノニムで名前を付けた型演算子で足りると判断したからである。
式のラムダ（[ADR 0079](0079-lambda-expressions.md)）を入れるかどうかとは、別に決める。

### 5. 型の同値と型の適用の単一化

二つの型は、βη 正規形が α 同値のとき、同じ型である。
β 簡約は型シノニムの展開と `Ty::Lam` の適用で、η 簡約は `λx. g x`（`x` が `g` に現れない）を `g` にすることである。
単一化は、両辺を頭の正規形にしてから比べる。

両辺の頭が剛体のときだけ、今の `decompose_app` で頭と引数に分ける。
頭が推論変数 `?f` の適用 `?f τ1 … τn ~ σ` は、次の順に扱う。

1. `τ1 … τn` が、互いに異なり、`?f` より内側のレベルで `forall` のスコーレム化が作ったスコーレムであるときは、Miller パターンとして解く。
   解は、`σ` を `τ1 … τn` について抽象した `λτ1 … τn. σ` を η 簡約したものである。
   この解は、次の三つが成り立つときに限る。
   `?f` が `σ` に現れない。
   `σ` に現れる、`?f` より内側のレベルのスコーレムは、`τ1 … τn` のどれかである。
   `σ` に現れる推論変数のうち、`?f` より内側のレベルのものは、`τ1 … τn` を含まない解を持てるよう、レベルを `?f` のレベルまで下げる。
2. 1 に当たらないときは、今と同じく `decompose_app` で一階に分ける。
3. `τ1 … τn` が `forall` のスコーレムを含むのに 1 の条件を満たさず、2 でも解けないときは、制約を後に回す。検査の終わりに残った制約は `E02117` にし、注釈を足す位置を示す。

1 の規則は、GADT のパターン照合が作るスコーレムには当てない。
今ある GADT のプログラムの推論結果を変えないためである。
今あるプログラムは `forall` のスコーレムを持たないので、1 と 3 に当たる制約は生じない。
したがって、`forall` を持たないプログラムの型の適用の単一化は、今と同じ結果になる。

`Ty::Lam` は型検査器の中だけの表現とし、診断では `\a. T` と表示する。

### 6. インスタンスと型演算子

インスタンスの頭には、引数のそろわない型シノニムと `Ty::Lam` を置けない。
置いたときは `E02118` で拒否する。
インスタンスの頭の照合（[src/typesys.rs:7094 の `unify_instance_heads`](../../src/typesys.rs)）が、型の適用が生成的であることを前提にしているからである。
クラスの制約の引数に η 簡約できない `Ty::Lam` が解として入ったときは、合うインスタンスが無いので、今のインスタンス未解決の診断になる。
η 簡約できる解（例：`?f s ~ Maybe s` の解 `Maybe`）は、型構築子として今のとおりインスタンスを引く。

### 7. カインド

System Fω のカインドは `*` と `κ1 -> κ2` であり、Emet は [ADR 0003](0003-type-system-hkt-dependent-refinements.md) の値種別 `Value` をこれに加えて持つ。
カインド多相は足さない。

`data`、`class`、`type` の宣言のカインドは、宣言の依存グラフの強連結成分ごとに推論する。
成分の中の宣言をすべて検査してから、決まらないカインドの変数を `*` に倒す（[Haskell 2010 4.6]）。
これで、宣言の順によって結果が変わる今の振る舞いを直す。

修飾付きの型名のカインドは、定義したモジュールの `DataInfo` から引く。

### 8. エフェクト行との関わり

内側の `forall` で行の変数を束縛すると、エフェクトに多相な関数を引数に要求できる。
たとえば `(forall e. (Int -> <|e> Int) -> <|e> Int) -> Int` の引数は、どの行でも働く関数でなければならない。
行を `<Console>` に固定した関数を渡すと、行のスコーレムが具象な行と単一化されるので `E02116` になる。

行の量化は、`forall` の束縛変数の種類 `BinderSort::Row` として表し、カインドの体系には入れない。
そのため、行の変数を内側の `forall` で量化できる一方で、行をパラメータに取る型構築子（`data Comp (e :: Row) a` の形）は書けない。
これを書けるようにするには、カインドに行を足し、カインドの単一化と行の単一化をつなぐ必要があるので、別の ADR で決める。

[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) のエフェクトの配置の規則と、行の変数をシグネチャの先頭で暗黙に量化する今の扱いは変えない。

### 9. [ADR 0044](0044-typeclassopedia-hierarchy.md) の橋渡しとの関わり

[ADR 0044](0044-typeclassopedia-hierarchy.md) の `__Fun` と `__Tuple2` への橋渡しは、5 の 2（剛体の頭と推論変数の頭の一階の分解）のもとで、今と同じく働く。
5 の 1 は `forall` のスコーレムがあるときだけ働くので、今ある `__Fun` と `__Tuple2` の一階の解を `Ty::Lam` に変えない。
`forall` の型は単相の型でないので、`__Fun a b` の形に分けない。

### 10. 型クラスの制約

内側の `forall` に型クラスの制約を付けた型（例：`(forall a. Show a => a -> String) -> Int`）は、この ADR では `E02119` で拒否する。
制約を最上位の `forall` に付ける今の書き方は変えない。
内側の制約を許すには、辞書を実行時の値として渡す必要がある。
今の実行系は、呼び出し元で決まった型からインスタンスを選ぶので、別の ADR で決める。

### 11. 実行系

`forall` と型演算子は、型検査の後に消す。
直接評価器、mCore、mSSA の降下の仕組みは変えない。
ランク 2 の引数を本体で呼ぶ参照の具体化した型は、スコーレムを含む。
降下は、スコーレムを型変数と同じく扱い、複製を作らずに従来の経路で降下する。
従来の経路でランク 2 の引数が正しく動くかは確かめていない（未確認）ので、受けいれ条件の A2 で両方の実行系を動かして確かめる。

### 12. 診断と文書

新しい診断のコードは次のとおりとし、`emet explain` の項目を足す（[ADR 0005](0005-diagnostic-principles-and-explain.md)）。

| コード | 意味 |
| --- | --- |
| `E02116` | `forall` のスコーレムについて、多相性が足りない、またはスコーレムが外へ漏れる |
| `E02117` | `forall` のスコーレムを含む型の適用の単一化が決まらない。注釈を求める |
| `E02118` | インスタンスの頭に、引数のそろわない型シノニムがある |
| `E02119` | 内側の `forall` に型クラスの制約がある |
| `E02120` | 型シノニムが自分自身を参照する |
| `E02121` | `forall` を型の適用の引数に置いた |
| `E02122` | スコーレム化して検査する式の評価に作用がある |

仕様書の型システムの節、予約語の一覧、README を、この ADR と同じ変更で直す。

## 実装しないこと

- 非可述的な具体化。Quick Look などは別の ADR で決める。
- 名前の無い型レベルのラムダの構文。
- 型を明示して渡す構文（`f @Int` の形）。`@` は宣言の注釈に使っている（[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md)）。
- カインド多相と、カインドを表す `Type :: Type`。
- 内側の `forall` の型クラスの制約と、辞書を値として渡すこと。
- 行をパラメータに取る型構築子と型シノニム（カインド `Row -> *`）。行は `forall` の束縛変数の種類として量化できるが、カインドの体系には入れない。
- 深い包摂と η 展開。
- 型族と、型レベルの任意の計算。型レベルの計算は、[ADR 0003](0003-type-system-hkt-dependent-refinements.md) の線形整数算術と、型シノニムの展開だけにとどめる。

## 型とデータ構造

```rust
// src/syntax.rs
pub enum TypeExpr {
    // 今のバリアントはそのまま
    Forall {
        binders: Vec<TypeParam>,          // `a` または `(a :: κ)`、一つ以上
        ty: Box<Spanned<TypeExpr>>,
    },
}

// src/typesys.rs
pub enum BinderSort {
    Type(Kind),
    Row,
}

pub enum SkolemOrigin {
    Forall,  // スコーレム化が作った
    Gadt,    // GADT のパターン照合が作った
}

pub enum Ty {
    // Skolem と Meta 以外の今のバリアントはそのまま
    Skolem { id: usize, name: String, level: usize, origin: SkolemOrigin },
    Meta { id: usize, level: usize },
    Forall {
        binders: Vec<(String, BinderSort)>,
        body: Box<Ty>,
    },
    /// 引数のそろわない型シノニムの適用。args.len() < arity。
    SynApp { name: String, args: Vec<Ty> },
    /// Miller パターンの単一化の解。型検査器の中だけで使う。
    Lam { params: Vec<String>, body: Box<Ty> },
}

pub enum RowTail {
    Closed,
    Var(String),
    Skolem { id: usize, name: String, level: usize, origin: SkolemOrigin },
    Meta { id: usize, level: usize },
}

struct TypeEnv {
    // 今の type_aliases を置き換える
    type_synonyms: BTreeMap<String, SynonymInfo>,
}

struct SynonymInfo {
    params: Vec<(String, Kind)>,
    body: Ty,
    kind: Kind,
}
```

## 不変条件

- I1: 引数の型が `forall` の型のとき、束縛変数を具体の型や具象な行に固定した関数を渡すと `E02116` になり、同じ `forall` の型を持つ関数を渡すと型検査を通る。
- I2: 推論変数の解は、どの検査の後も `Ty::Forall` を含まない。
- I3: 型 `Int -> (forall a. a -> a)` の値を、期待する型 `forall a. Int -> a -> a` の位置に置くと `E02116` になる。
- I4: `forall` のスコーレムが、そのスコーレムより外側のレベルの推論変数の解に入る検査は `E02116` になる。行のスコーレムでも同じである。
- I5: 推論変数を含まない二つの型は、βη 正規形が α 同値のときだけ単一化できる。
- I6: 自分自身を直接または間接に参照する型シノニムは `E02120` になり、型検査は止まる。
- I7: 5 の 1 の条件を満たす `?f τ1 … τn ~ σ` は、`?f` を `λτ1 … τn. σ` の η 簡約形に解き、`?f s ~ Maybe s` の解は `Maybe` になる。
- I8: `forall` のスコーレムを含まない `?f τ ~ σ` は、今と同じく一階に分けて解く。
- I9: インスタンスの頭に引数のそろわない型シノニムを置くと `E02118` になる。
- I10: 内側の `forall` に型クラスの制約を付けると `E02119` になる。
- I11: `forall` を型の適用の引数に置くと `E02121` になる。
- I12: `data`、`class`、`type` の宣言のカインドは、宣言の順を並べ替えても同じになる。
- I13: 型シノニムのパラメータのカインドは本体から推論され、`type App f a = f a` のもとで `App Maybe Int` は通り、`App Int Int` は `E02110` になる。
- I14: 修飾付きの型名のカインドは、定義したモジュールでのカインドと等しい。
- I15: この ADR の前に型検査を通った、`forall` を持たないプログラムは、この ADR の後も型検査を通り、推論した型も変わらない。
- I16: `forall` の束縛した変数を型の位置と行の位置の両方で使うと `E02110` になる。
- I17: 束縛変数の無い `forall` は構文エラーになる。
- I18: `forall` のスコーレムを含み、5 の 1 と 2 のどちらでも解けない型の適用の制約は `E02117` になる。
- I19: GADT のパターン照合が作るスコーレムに適用された推論変数は、5 の 1 では解かれず、今と同じ結果になる。
- I20: スコーレム化して検査する式の評価の作用が `<>` でないとき `E02122` になり、`<>` のときはこの規則で拒否されない。
- I21: 検査の向きのラムダは、期待する型の引数の型をそのまま引数の変数に与え、その型が `forall` の型でもよい。推論の向きのラムダの引数は、単相の型だけを受け取る。

I15 は、この ADR の前に拒否したプログラムについては何も言わない。
I12、I13、I14 のとおり、今 `E02110` になる次のプログラムは、この ADR の後に型検査を通るようになる。

- 宣言の順のせいで、カインドを `*` に倒していたプログラム。
- 型シノニムのパラメータに `*` でないカインドの型を渡すプログラム。
- 修飾付きの型名を高階の位置に置くプログラム（今弾いているかは未確認）。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `pair :: (forall a. a -> a) -> (Int, Bool)` に `id` を渡す | 通る | I1 |
| 同じ `pair` に `inc :: Int -> Int` を渡す | `E02116` | I1 |
| 同じ `pair` に、シグネチャの無い `where` の束縛 `myId x = x` を渡す | 通る（局所束縛は今と同じく汎化される） | I1, I2 |
| `(forall e. (Int -> <|e> Int) -> <|e> Int) -> Int` に `<Console>` に固定した関数を渡す | `E02116` | I1 |
| `f :: Int -> (forall a. a -> a)` を `forall a. Int -> a -> a` の引数へ | `E02116` | I3 |
| `data Ref s = Ref Int` のもとで、`run :: (forall s. Ref s -> a) -> a` に、引数の `Ref s` をそのまま返す関数を渡す | `E02116` | I4 |
| `(forall e. (Int -> <|e> Int) -> r) -> r` に、引数の関数をそのまま返す関数を渡す | `E02116` | I4 |
| `type Pair a = (a, a)` のもとで `Pair Int` と `(Int, Int)` | 同じ型 | I5 |
| 同じく `Pair Int` と `(Int, Bool)` | 違う型 | I5 |
| `type T a = T a` | `E02120` で止まる | I6 |
| `type A = B` と `type B = A` | `E02120` で止まる | I6 |
| `mk :: (forall a. a -> f a) -> f Int` に `dup :: b -> (b, b)` を渡す | `f := \a. (a, a)`、結果は `(Int, Int)` | I7 |
| `Functor f => (forall a. a -> f a) -> f Int` に `Just` を渡す | `f := Maybe`、`Functor Maybe` を引いて通る | I7 |
| `Functor (Either e)` を使う今のプログラム（`fmap inc (Right 1)`） | 結果の型は今と同じ `Either String Int` | I8 |
| `instance Functor Pair` | `E02118` | I9 |
| `(forall a. Show a => a -> String) -> Int` | `E02119` | I10 |
| `xs :: List (forall a. a -> a)` | `E02121` | I11 |
| `p :: (Int, forall a. a -> a)` | `E02121` | I11 |
| `data A f = A (B f)` を `data B g = B (g Int)` の前に書き、`A Maybe` を使う | 通る（順を逆にしても通る） | I12 |
| `type App f a = f a` のもとで `App Maybe Int` と `App Int Int` | 前者は通り、後者は `E02110` | I13 |
| 別のモジュールの `Box :: * -> *` を修飾して `Functor` の引数にする | カインドは `* -> *` | I14 |
| 今の `tests/` と `stdlib/` の `.emet` のうち、この ADR の前に型検査を通るもの | 通り、推論した型が変わらない | I15 |
| `forall e. e -> <|e> Int` | `E02110` | I16 |
| `forall . Int` | 構文エラー | I17 |
| `k :: (forall a. a -> f a a) -> Int` に `pair2 :: b -> c -> (b, c)` を渡す | `E02117` | I18 |
| GADT の存在型の変数 `x` について `?f x ~ (x, x)` が生じるプログラム | 今と同じ結果 | I19 |
| `pair :: (forall a. a -> a) -> (Int, Bool)` に、評価すると `<Console>` の作用を起こして `forall a. a -> a` の関数を返す式を渡す | `E02122` | I20 |
| `forall e. (Int -> <|e> Int)` の引数に部分適用 `add 1` を渡す | 通る | I20 |
| `where` の `w :: forall a. a -> a` で、`w` の右辺が `<State Int>` の作用を起こす | `E02122` | I20 |
| `pair :: (forall a. a -> a) -> (Int, Bool)` のもとで `pair (\x -> x)` | 通る | I21 |
| `pair` のもとで `pair (\x -> x + 1)` | `E02116`（多相性が足りない） | I21 |
| `use :: ((forall a. a -> a) -> (Int, Bool)) -> Int` のもとで `use (\g -> (g 1, g True))` | 通る（`g` が `forall a. a -> a` を受け取る） | I21 |
| シグネチャの無い `where` の束縛 `w = \g -> (g 1, g True)` | 今の型の不一致の診断 | I21 |

## 受けいれ条件

- A1: `cargo test` が、今あるテストと、この ADR のテストを含めて通る。
- A2: ランク 2 の引数と、`forall` を持つ構築子のフィールドを使うプログラムを、直接評価器と mCore から Wasm への経路の両方で動かし、同じ結果を返す。
- A3: `emet explain E02116` から `emet explain E02122` までが、それぞれの説明を返す。
- A4: 仕様書の型システムの節と予約語の一覧、README が、この ADR の構文と制限を書いている。
- A5: `docs/budgets.md` の LSP の予算を、`bin/budget-check` が超えない。`docs/budgets.md` に型検査の予算は無いので、型検査の時間は予算の対象にしない。

## テスト設計

テストは、I2 のほかを `tests/adr0076.rs` に置く。
I2 は推論変数の解を直接見るので、`src/typesys.rs` の単体テストに置く。
テストの名前は、不変条件を `adr0076_i<番号>_<内容>`、受けいれ条件を `adr0076_a<番号>_<内容>` とする。
それぞれのテストは、不変条件の表の行を Emet のソースとして型検査し、診断のコードか推論した型を比べる。

- `adr0076_i1_requires_polymorphic_argument`：表の I1 の 4 行。
- `adr0076_i2_metas_stay_monomorphic`：表の I1 から I7 までの行を型検査した後の推論変数の解を走査し、`Ty::Forall` が無いことを確かめる。
- `adr0076_i3_no_deep_subsumption`：表の I3 の行。
- `adr0076_i4_rejects_skolem_escape`：表の I4 の 2 行。
- `adr0076_i5_synonym_beta_eta_equality`：表の I5 の 2 行。
- `adr0076_i6_rejects_recursive_synonyms`：表の I6 の 2 行。テストの時間の上限を付け、止まることも確かめる。
- `adr0076_i7_solves_miller_patterns`：表の I7 の 2 行。
- `adr0076_i8_keeps_first_order_solutions`：表の I8 の行。
- `adr0076_i9_rejects_synonym_instance_heads`、`adr0076_i10_rejects_inner_constraints`、`adr0076_i11_rejects_impredicative_types`、`adr0076_i16_rejects_mixed_binder_sorts`、`adr0076_i17_rejects_empty_forall`、`adr0076_i18_reports_unsolved_applications`、`adr0076_i19_gadt_skolems_keep_first_order`、`adr0076_i20_rejects_effectful_generalization`、`adr0076_i21_checks_lambdas_against_polytypes`：それぞれ表の行。I21 のテストは、[ADR 0079](0079-lambda-expressions.md) を実装した後に書く。
- `adr0076_i12_kind_inference_ignores_declaration_order`：二つの順の両方。
- `adr0076_i13_infers_synonym_parameter_kinds`、`adr0076_i14_qualified_constructor_kinds`：それぞれ表の行。
- `adr0076_i15_programs_without_forall_are_unchanged`：`tests/` と `stdlib/` の `.emet` を型検査し、この ADR の前の版で通ったものについて、推論した型を前の版の結果と比べる。前の版の結果は、実装の最初のコミットで固定ファイルとして記録する。
- `adr0076_a2_rank2_programs_agree_across_backends`：A2 のプログラムを直接評価器と Wasm で動かし、結果を比べる。
- A3 は `emet explain` を呼ぶテスト `adr0076_a3_explains_new_codes` で確かめる。A4 は手で確かめ、A5 は `bin/budget-check` で確かめる。

テストは実装より先に書き、失敗することを確かめてから実装する。

## トレードオフ

### 得るもの

多相な関数を引数とフィールドに取れるようになり、自然変換、Church 符号化、ランク 2 の型による資源の閉じ込めを型で書ける。
型シノニムを型演算子として高階の型に渡せる。
宣言の順によるカインド推論の誤りと、型シノニムのパラメータを `*` に固定する制限も、同じ変更で直る。

### 失うもの、費用

型検査器の変更は大きい。
`Ty` に 3 つのバリアントを足し、`Skolem` と `Meta` の形を変えるので、`Ty` を網羅して照合する箇所をすべて直す。
`rg -c "Ty::Refined" src` は `src/typesys.rs` で 22 件を返したので、`src/typesys.rs` だけで 20 前後の照合を直すと見込む（推測）。
`TypeExpr` を照合するファイルは、`rg -c "TypeExpr::Refined" src` の結果では 13 ある。
`src/typesys.rs`、`src/scope.rs`、`src/eval.rs`、`src/fmt.rs`、`src/embed.rs`、`src/compiler/mcore.rs`、`src/compiler/mcore_ir.rs`、`src/compiler/mssa.rs`、`src/compiler/mssa/typeclassopedia.rs`、`src/peg_json.rs`、`src/pattern.rs`、`src/lsp.rs`、`src/cst.rs` である。
構文は、文法の `grammar/Emet.hpeg` と、変換の `src/cst.rs` と、`src/syntax.rs` の型の式と予約語の一覧を直す。
双方向の型検査は、今の推論の経路にスコーレム化と具体化の分岐を足すので、型検査の時間と LSP の応答時間の予算に影響しうる（未計測）。

注釈の負担が増える。
多相な引数を渡す位置では、推論が型を作れないことがあり、利用者は `where` の局所束縛にシグネチャを書く必要がある。
Emet には式の中の型の注釈と型の明示の構文が無いので、Haskell より注釈の逃げ道が少ない。
注釈の無いラムダ（[ADR 0079](0079-lambda-expressions.md)）は、期待する型が無い位置では引数を多相に使えない。

### 推論の完全性と決定可能性

この設計の型検査は止まるが、System Fω で型の付くプログラムをすべては受け付けない。
可述的にすること、Miller パターンでない高階の単一化を一階に分けるか拒否すること、深い包摂をしないことが、受け付けない原因になる。
どれも、決定可能性と、今あるプログラムの推論結果を保つために選んだ。
受け付けないプログラムは、注釈を足すと受け付けられる形に直せることが多いが、すべてで直せるとは確かめていない（未確認）。

Miller パターンの規則（実装すること 5 の 1）は、一階の解より Miller パターンの解を先に選ぶ。
`?f a ~ (a, a)` で、一階の解 `?f := __Tuple2 a` は `a` を外へ漏らすので、Haskell では型エラーになる。
この ADR では `?f := \x. (x, x)` に解くので、Haskell より広く受け付ける。
一方で、型検査器を読む人は、どちらの規則が働いたかを `forall` のスコーレムの有無で判断する必要がある。

### 既存の ADR との関わり

- [ADR 0003](0003-type-system-hkt-dependent-refinements.md) は、カインド体系を `*`、`* -> *`、値種別と書く。この ADR は、それに `forall` の束縛変数の種類（行）と、型シノニムのカインド推論を足す。[ADR 0003](0003-type-system-hkt-dependent-refinements.md) の I1（カインドの合わない適用は単一化の前に弾く）は保つ。採択するときは、[ADR 0003](0003-type-system-hkt-dependent-refinements.md) の「実装すること」2 を、この ADR が補う（supplement）と記録する。
- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) の行の記法と配置の規則は変えない。内側の `forall` が行の変数を束縛できるようにだけ広げる。
- [ADR 0044](0044-typeclassopedia-hierarchy.md) の `__Fun` と `__Tuple2` の橋渡しは、実装すること 9 のとおり今と同じく働く。
- [ADR 0079](0079-lambda-expressions.md)（式のラムダ、提案中）とは、実装すること 2 の「ラムダの検査」で関わる。どちらを先に実装してもよい。0079 を先に実装したときは、ラムダの引数は単相の型だけを受け取り、この ADR がそこに ABS-check を足す。
- [ADR 0054](0054-pass-standard-class-evidence.md) と mCore の単相化は、内側の制約を拒否することで前提を保つ。
- [ADR 0050](0050-disallow-compiler-pragmas.md) はコンパイラのプラグマを禁じているので、この機能は言語拡張のスイッチを持たず、常に有効になる。そのため、I15 で、今通るプログラムが変わらないことを保証する。

## 参考文献

- [Wells 1999] J. B. Wells. Typability and type checking in System F are equivalent and undecidable. Annals of Pure and Applied Logic 98(1–3), 111–156, 1999. https://doi.org/10.1016/S0168-0072(98)00047-5
- [Peyton Jones ほか 2007] S. Peyton Jones, D. Vytiniotis, S. Weirich, M. Shields. Practical type inference for arbitrary-rank types. Journal of Functional Programming 17(1), 1–82, 2007. https://www.microsoft.com/en-us/research/publication/practical-type-inference-for-arbitrary-rank-types/
- [Goldfarb 1981] W. D. Goldfarb. The undecidability of the second-order unification problem. Theoretical Computer Science 13, 225–230, 1981. 本文は取得できず、書誌と結果は二次情報（https://ftp.math.utah.edu/pub/tex/bib/idx/tcs1980/13/2/225_230.html）で確かめた。
- [Odersky と Läufer 1996] M. Odersky, K. Läufer. Putting Type Annotations to Work. POPL 1996, 54–67. https://doi.org/10.1145/237721.237729 。要旨と書誌を確かめた。本文の規則は確かめていない。
- [Miller 1991] D. Miller. A logic programming language with lambda-abstraction, function variables, and simple unification. Journal of Logic and Computation 1(4), 497–536, 1991. https://www.lix.polytechnique.fr/~dale/papers/jlc91.pdf
- [GHC #287] GHC Steering Committee. #287: Simplify subsumption. https://mailman.haskell.org/archives/list/ghc-steering-committee@haskell.org/thread/K2YB32L5GTPYCKDW3KCJUP6MSLVAWQBN 、実装のコミット https://gitlab.haskell.org/ghc/ghc/-/commit/3c7baffa9ebd2de0ec2e01cb4c6f5f8ff94ea5fc
- [Leijen 2014] D. Leijen. Koka: Programming with Row Polymorphic Effect Types. MSFP 2014. https://www.microsoft.com/en-us/research/publication/koka-programming-with-row-polymorphic-effect-types/ 。要旨だけを確かめ、本文の一般化の規則は確かめていない。
- [Haskell 2010 4.6] S. Marlow (ed.). Haskell 2010 Language Report, Section 4.6 Kind Inference. https://haskell.org/onlinereport/haskell2010/haskellch4.html 。4.6 の本文は取得していない。依存関係のまとまりごとの推論と `*` への既定は、GHC のメーリングリストの議論（二次情報）で確かめた。
