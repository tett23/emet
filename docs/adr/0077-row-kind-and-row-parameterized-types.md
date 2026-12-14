# ADR 0077: 行のカインドと、行をパラメータに取る型

Status: accepted-pending

## 文脈

Emet のエフェクト行は、関数の矢印に付く `a -> <E1, E2 | e> b` と、引数の無い値の作用の注釈 `x :: <E> T` の位置にだけ書く（[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)）。
行は型の体系とは別の仕組み（`EffRow` と `RowTail`）で表し、カインドの体系（[ADR 0003](0003-type-system-hkt-dependent-refinements.md)）には入っていない。
そのため、行をパラメータに取る型構築子を、カインドで検査しながら書く方法が無い。

行をパラメータに取る型は、作用を持つ計算を値として持ち回るときに要る。
たとえば、作用を持つ処理を後で動かすためにデータに入れる `data Task e a = Task (Unit -> <|e> a)` がそうである。
[ADR 0076](0076-add-rank-n-types-and-type-operators.md)（System Fω の型、提案中）は、内側の `forall` で行の変数を束縛できるようにしたが、行をパラメータに取る型構築子は別の ADR で決めると残した。
この ADR は、その残した部分を決める。

この ADR は [ADR 0076](0076-add-rank-n-types-and-type-operators.md) の後に実装する。
型シノニムのパラメータのカインドを本体から推論することと、宣言の依存関係のまとまりごとにカインドを推論することを、[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の実装すること 4 と 7 が入れるからである。
この ADR の `type Eff e a` の例と、宣言の順に左右されない行のカインドの推論は、それを前提にしている。

## 用語

- 行：`<>`、`<E1, E2>`、`<|e>`、`<E1 | e>` の形のエフェクト行。
- 行の要素：行の `|` より前に並べたエフェクト（`<State Int, Ask | e>` の `State Int` と `Ask`）。
- ラベル：行の要素の頭のエフェクト名（`State Int` の `State`）。
- 行の変数：行の末尾に `|` の後で書く変数（`<|e>` の `e`）。
- 行の推論変数：型検査が解を求める未知の行の末尾。今の `RowTail::Meta`。
- 行の引数：型の適用の引数の位置に置いた行。

[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の用語（推論変数、スコーレム、剛体など）は、同じ意味で使う。

## 調査した事項

この節のソースの行番号は、`origin/main` の [0f8c006](https://github.com/tett23/emet/commit/0f8c0068aa2d8bad9fb0e9ac04da314a2104ee61) のものである。

### 今の表現

カインドは `Kind::{Star, Value(String), Arrow, Var(usize)}` の 4 つで、行を表すものは無い（[src/typesys.rs:548-553](../../src/typesys.rs)）。
行は `EffRow { effects: Vec<Ty>, tail: RowTail }` で表し、`RowTail` は `Closed`、`Var`、`Skolem`、`Meta` を持つ（[src/typesys.rs:571-600](../../src/typesys.rs)）。
`Ty` には、行を型の引数として持つバリアントが無い（[src/typesys.rs:634 の `enum Ty`](../../src/typesys.rs)）。
`Ty` は `PartialEq`、`Eq`、`Hash` を derive しているので、構造の比較では要素の順が違う行は別の値になる（[src/typesys.rs:633](../../src/typesys.rs)）。

カインド検査器は、行の式を `check_effect_row_expr` で確かめる（[src/typesys.rs:2921](../../src/typesys.rs)）。
この関数は、行の要素のエフェクト名と引数のカインドを確かめるが、行の変数のカインドを記録しない。
カインドの注釈 `(n :: Int)` は、大文字で始まる名前ならどれでも値種別 `KindExpr::Value` として読み（[src/cst.rs:1410-1415](../../src/cst.rs)）、`Kind::Value` に直す（[src/typesys.rs:2648-2652](../../src/typesys.rs)）。

### 型の引数の比較

包摂の単一化 `unify_sub` は、型の適用の頭を `unify_exact` で、引数を `unify_sub` で比べる（[src/typesys.rs:4260-4268](../../src/typesys.rs)）。
つまり今は、型の引数を、型構築子の中での使われ方にかかわらず共変として比べる。

行の単一化 `unify_row_exact` は、ラベルが同じ要素のうち、最初に単一化できたものと組にし、単一化の副作用を巻き戻さない（[src/typesys.rs:4636-4648](../../src/typesys.rs)）。
同じ行に同じラベルの要素を二つ置くことは、要素が構造として等しいときだけ `E04003` で拒否する（[src/typesys.rs:2999-3006](../../src/typesys.rs)）。
したがって、`<State Int, State Bool>` は今も書ける。

インスタンスの頭の照合 `match_instance_arg` は、型の変数の名前だけを鍵にして代入を作り、行を扱う枝を持たない（[src/typesys.rs:7045-7080](../../src/typesys.rs)）。

### 文法

今の文法では、作用の注釈 `<E> T` は型の段の規則 `EffType` にだけ現れ、型の適用の引数になる `TAtom` には行が無い（[grammar/Emet.hpeg:354-360、383-388](../../grammar/Emet.hpeg)）。
括弧の型 `TParen` は `(Type_N / Err_N)` で、括弧の中を型として読めないと `E01009` になる（[grammar/Emet.hpeg:421-423](../../grammar/Emet.hpeg)）。

### 確かめた振る舞い

次のプログラムは、手元の `target/debug/emet`（`e053111` の版）で `emet build <file> --emit mcore-ir -o /dev/null` を動かして確かめた。
この版は `0f8c006` の祖先ではなく、構文の解析は peg-hs に移る前の手書きのパーサーで行う。
行の変数のカインドを記録しないという `check_effect_row_expr` の性質は、`0f8c006` のソースでも同じである。
`0f8c006` のビルドでは確かめ直していない（未確認）。

| 入力 | 結果 |
| --- | --- |
| `data Task e a = Task (Unit -> <\|e> a)` | 通る |
| 同じ `Task` のもとで `bad :: Task Int Int -> Int` | 通る |
| `effect Ask { ask :: Unit -> Int }` と同じ `Task` のもとで、`mk :: Task e Int` を `mk = Task asker`（`asker :: Unit -> <Ask> Int`）と書く | `E04001 unhandled algebraic effect: expected '<\|e>', found '<Ask>'` |
| `type Eff e a = Unit -> <\|e> a` のもとで `f :: Eff e Int -> Unit -> <\|e> Int` | 通る |

この結果から、次の二つが分かる。
一つは、行の変数として使った `data` のパラメータが、カインドを `*` に倒されたまま受け付けられることである。
そのため、`Task Int Int` のように、行の位置に `Int` を渡す誤った型を弾かない。
もう一つは、`Task` の行の引数に具体の行（`<Ask>`）を書く構文が無いことである。
`mk` の型には `Task` を `<Ask>` に適用した型を書きたいが、書けないので、`e` のまま型エラーになる。

`git grep -n -E "^(pub )?(data|type) .*<\|" origin/main -- '*.emet'` は 0 行を返した。
宣言の行に行の変数を含む `data` と `type` は、`.emet` のソースに無い。
複数行にまたがる宣言のフィールドは、この検索では数えていない（未確認）。
`git grep -n -E "data Row\b|type Row\b" origin/main -- '*.emet' src` も 0 行を返し、`Row` という名前の型は無い。

## 実装すること

### 1. 行のカインド

カインドに `Row` を足す。
カインドの注釈では、`Row` を行のカインドとして読み、値種別にはしない。
したがって、`Row` という名前の型を値種別として使うことはできなくなる。

行のカインドを持てるのは、`data` のパラメータ、`type` のパラメータ、`forall` の束縛変数である。
`class` と `effect` のパラメータは、行のカインドを持てない。

### 2. カインド推論

`data` と `type` のパラメータ、`forall` の束縛変数が行の末尾に現れるとき、その変数のカインドを `Row` と単一化する。
そのため、`data Task e a = Task (Unit -> <|e> a)` の `e` は、注釈が無くても `Row` になる。
これらの変数を型の位置と行の位置の両方で使うと、カインドが合わないので `E02110` になる。

シグネチャで暗黙に量化する変数は、今と同じく、型の位置の変数と行の変数を別に扱う。
そのため、今通る `f :: e -> Unit -> <|e> Int` は、この ADR の後も通る。

行の引数を渡す位置のカインドが `Row` でないとき、また `Row` の位置に行でない型を渡したときも `E02110` になる。

### 3. 行の引数の構文

型の式の原子に、括弧で囲んだ行 `(<E1, E2 | e>)` を足す。
空の行は `(<>)` と書く。
カインドが `Row` の変数は、括弧と山括弧を付けずに `e` と書いてもよい。

文法では、この規則を `TAtom` と `TAtom_N` の中で `TParen` より前に置く。
`(<Ask>)` は、`>` の後に `)` が続くので、この規則で読まれる。
`(<Ask> Int)` は、`>` の後に `)` が無いのでこの規則に失敗し、後戻りして `TParen` で今と同じく作用の注釈を付けた型として読まれる。
行の要素の引数（`EffParen`）の中では、この規則を使わない。

括弧で囲む形にしたのは、型の適用と作用の注釈を構文の上で区別するためである。
[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) の I1 は、型構築子の適用とエフェクト行の注釈が構文の上で互いに独立であることを求める。
括弧で囲んだ行だけを型の適用の引数に認めれば、`<E> T` を見たときに、それが作用の注釈であることは今と変わらない。

文法の原子として読むので、`x :: (<Ask>)` のように行の引数を単独で書いても構文エラーにはならない。
その場合は、カインドが `*` でないので `E02110` になる。

構文は、正本の文法 `grammar/Emet.hpeg` と、その変換 `src/cst.rs` に足す（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
整形器と LSP の表示も合わせて直す。

### 4. 型の表現

`Ty` に、行の引数を表す `Ty::Row(EffRow)` を足す。
型の式を `Ty` に直すとき、カインドが `Row` の位置にある引数は `Ty::Row` にする。
カインドが `Row` の変数 `e` は、`Ty::Row(EffRow { effects: [], tail: RowTail::Var("e") })` にし、`Ty::Var` にはしない。
そのため、型の式を `Ty` に直す処理は、`data` と `type` のパラメータのカインドと、カインド検査が推論した型の変数のカインドを受け取る。

`Ty::Row` の要素は、作るときと解決した後に、ラベルの名前の順に並べ替える。
ラベルが同じ要素どうしは、書いた順を保つ。
これで、`Ty` の構造の比較（重複の除去、`E04003` の検査）でも、並べ替えただけの同じ行を同じ値として扱える。

行の変数は、行の末尾の `RowTail::Var` と、`Ty::Row` の中の `RowTail::Var` で、同じ名前の空間を共有する。
型のスキームを具体化するときは、行の変数を一つの行の推論変数に置き換え、両方の位置に同じものを入れる。
`resolve`、`collect_metas`、`generalize`、代入、スコーレムの置き換えは、`Ty::Row` の中の行を、ほかの行と同じく走査する。

カインドが `Row` の未知のものは、`Ty::Row` の末尾の行の推論変数で表す。
推論変数 `?x`（`Ty::Meta`）が `Ty::Row` と単一化されたときは、`?x` をその `Ty::Row` に解く。
この解が循環しないことを、型の推論変数と行の推論変数の両方をたどる occurs check で確かめる。
`Ty::Row` と、`Ty::Row` でない剛体（`Ty::Con`、`Ty::Var`、`Ty::Skolem`）の単一化は、不一致にする。

### 5. 単一化

`Ty::Row` どうしは、`unify_exact` でも `unify_sub` でも、行の引数の単一化で比べる。
行の引数の単一化は、`unify_row_exact` と同じく要素の並べ替えを許すが、ラベルが同じ要素どうしは書いた順に組にする。
この組み方は、推論変数の解を、ラベルが同じ要素の並びの順だけで決めるためのものである。
今の `unify_row_exact` の、最初に単一化できたものと組にする規則を行の引数に使うと、`<State ?a, State Int>` と `<State Int, State Bool>` のように、解があるのに順によって失敗する場合がある。

行の引数は不変とし、行の包摂（行の大きさの違いを許す比較）は使わない。
今の `unify_sub` は型の引数を共変として比べるが、行の引数はその例外になる。
型構築子は行のパラメータを、フィールドの関数の作用（共変の位置）にも、引数に取る関数の作用（反変の位置）にも使えるので、共変として比べると型の安全性を保てないからである。

型構築子の適用は今と同じく生成的なので、`Task r1 a ~ Task r2 b` は `r1 ~ r2` と `a ~ b` に分ける。
頭が推論変数の適用 `?f r ~ Task r'` も、今と同じく一階に分けて `?f := Task`、`r ~ r'` とする。

### 6. インスタンスの頭

インスタンスの頭に行の引数を置く（例：`instance Functor (Task e)`）と、`E02123` で拒否する。
インスタンスの頭の照合は、型の変数の名前で代入を作り、要素の並べ替えを許す行を扱わないからである。

### 7. [ADR 0076](0076-add-rank-n-types-and-type-operators.md) との関わり

[ADR 0076](0076-add-rank-n-types-and-type-operators.md) は、`forall` の束縛変数の種類を `BinderSort::{Type(Kind), Row}` で表し、行の変数のために新しいカインドの構文は足さないと決めている。
この ADR は、その決定を次のように補う。

- `BinderSort` を作らず、束縛変数の種類を `Kind` で表し、行の変数のカインドを `Kind::Row` にする。
- `forall (e :: Row).` の注釈を書けるようにする。注釈が無い束縛変数は、今の [ADR 0076](0076-add-rank-n-types-and-type-operators.md) のとおり、行の末尾に現れればカインドを `Row` にする。
- [ADR 0076](0076-add-rank-n-types-and-type-operators.md) の Miller パターンの解 `Ty::Lam` のパラメータに、カインドを持たせる。行のスコーレムについて抽象するときは、本体の `RowTail::Skolem` を、パラメータの名前の `RowTail::Var` に置き換える。

### 8. 診断と文書

新しい診断のコードは `E02123`（インスタンスの頭に行の引数がある）だけとし、`emet explain` の項目を足す（[ADR 0005](0005-diagnostic-principles-and-explain.md)）。
カインドの不一致は `E02110` で報告し、メッセージで `Row` を `*` などと同じく表示する。
仕様書の型システムと Algebraic Effect の節、README を、この ADR と同じ変更で直す。

## 実装しないこと

- `class` のパラメータの行のカインドと、インスタンスの頭の行の引数。
- `effect` のパラメータの行のカインド（`effect Lift (e :: Row)` の形）。
- 本体が行である型シノニム（`type R = <Ask>` の形）。今の文法はこれを `<Ask> Unit` として読む。
- 行の和や差を計算する型レベルの演算。
- 行の引数の包摂（行の大きさの違いを許す比較）と、行の引数の変位の注釈。
- カインド多相。

## 型とデータ構造

```rust
// src/syntax.rs
pub enum KindExpr {
    Star,
    Value(String),
    Arrow(Box<Spanned<KindExpr>>, Box<Spanned<KindExpr>>),
    Row,                                  // 新しく足す
}

pub enum TypeExpr {
    // 今のバリアントはそのまま
    RowArg(EffectRowExpr),                // `(<E1, E2 | e>)`、`(<>)`
}

// src/typesys.rs
pub enum Kind {
    Star,
    Value(String),
    Arrow(Box<Kind>, Box<Kind>),
    Var(usize),
    Row,                                  // 新しく足す
}

pub enum Ty {
    // 今のバリアントはそのまま
    /// 行の引数。effects はラベルの名前の順に並べ、同じラベルは書いた順を保つ。
    Row(EffRow),
}
```

## 不変条件

- I1: `data` と `type` のパラメータを行の末尾に使うと、そのパラメータのカインドは `Row` になる。
- I2: カインドが `Row` のパラメータに行でない型を渡すと `E02110` になる。
- I3: 行の引数をカインドが `Row` でない位置に渡すと `E02110` になる。
- I4: `data` と `type` のパラメータを型の位置と行の位置の両方で使うと `E02110` になり、シグネチャで暗黙に量化する変数を両方の位置で使っても、この規則では拒否されない。
- I5: `(<E1, E2 | e>)` と `(<>)` は行の引数として読まれ、`(<E> T)` は今と同じく作用の注釈を付けた型として読まれる。
- I6: 推論変数を含まない二つの行の引数は、要素を並べ替えて等しいときだけ単一化でき、`Ty::Row` の値は要素の順によらず構造として等しい。
- I7: ラベルが同じ要素を持つ行の引数の単一化の結果は、ラベルが同じ要素の並びの順だけで決まり、ラベルが違う要素の順によらない。
- I8: 行の引数は不変であり、`Task (<Ask>) Int` の値を `Task (<Ask, Console>) Int` の位置に置くと型エラーになる。
- I9: 一つの型のスキームの中で、同じ名前の行の変数を行の末尾と行の引数に置くと、具体化した後も両方が同じ行の推論変数を指す。
- I10: カインドの注釈 `Row` は行のカインドになり、値種別 `Kind::Value("Row")` にはならない。
- I11: インスタンスの頭に行の引数を置くと `E02123` になる。
- I12: 型の推論変数と行の推論変数をまたぐ循環する解は、occurs check で拒否される。
- I13: 行の変数を `data` と `type` のパラメータに使わず、行の引数を書かないプログラムの型検査の結果は、この ADR の前と同じである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `data Task e a = Task (Unit -> <\|e> a)` | `e :: Row`、`Task :: Row -> * -> *` | I1 |
| `type Eff e a = Unit -> <\|e> a` | `e :: Row` | I1 |
| `bad :: Task Int Int -> Int` | `E02110` | I2 |
| `x :: Maybe (<Ask>)` | `E02110` | I3 |
| `x :: (<Ask>)` | `E02110` | I3 |
| `data Bad e = Bad e (Unit -> <\|e> Int)` | `E02110` | I4 |
| `f :: e -> Unit -> <\|e> Int` | 今と同じく通る | I4 |
| `mk :: Task (<Ask>) Int` と `mk = Task asker` | 通る | I5 |
| `t :: Task (<>) Int` に純粋な関数を包んだ値を渡す | 通る | I5 |
| `g :: (<Ask> Int)` | 今と同じく、作用の注釈を付けた `Int` | I5 |
| `Task (<Ask, Console>) Int` と `Task (<Console, Ask>) Int` | 同じ型 | I6 |
| `Task (<State ?a, Ask, State Int>) Int` と `Task (<Ask, State Bool, State Int>) Int` | `?a := Bool` | I7 |
| `Task (<Ask>) Int` を `Task (<Ask, Console>) Int` の位置へ | 型エラー | I8 |
| `run :: Task e Int -> <\|e> Int` を `Task (<Ask>) Int` に適用する | 戻り値の行が `<Ask>` になる | I9 |
| `data D (e :: Row) = D` のもとで `D Int` | `E02110` | I10 |
| `instance Functor (Task e)` | `E02123` | I11 |
| `?x := Task (<\|?r>) Int` と `?r := <State ?x>` が生じる単一化 | 型エラー（循環） | I12 |
| 今の `tests/` と `stdlib/` の `.emet` のうち、I13 の条件に当たるもの | 型検査の結果が変わらない | I13 |

## 受けいれ条件

- A1: `cargo test` が、今あるテストと、この ADR のテストを含めて通る。
- A2: 行をパラメータに取る型の値を作って動かすプログラム（表の I5 と I9 の行）を、直接評価器と mCore から Wasm への経路の両方で動かし、同じ結果を返す。
- A3: `emet explain E02123` が説明を返す。
- A4: 仕様書の型システムと Algebraic Effect の節、README が、行のカインドと行の引数の構文を書いている。
- A5: `docs/budgets.md` の LSP の予算を、`bin/budget-check` が超えない。`docs/budgets.md` に型検査の予算は無いので、型検査の時間は予算の対象にしない。

## テスト設計

テストは、I6、I7、I12 のほかを `tests/adr0077.rs` に置く。
I6、I7、I12 は単一化の結果を直接見るので、`src/typesys.rs` の単体テストに置く。
テストの名前は、不変条件を `adr0077_i<番号>_<内容>`、受けいれ条件を `adr0077_a<番号>_<内容>` とする。
推論したカインドは、型検査の成果物の `DataInfo` と型シノニムの表から読む。

- `adr0077_i1_infers_row_kind_from_tail_use`：表の I1 の 2 行。
- `adr0077_i2_rejects_non_row_arguments`、`adr0077_i3_rejects_row_arguments_in_type_positions`：それぞれ表の行。
- `adr0077_i4_rejects_mixed_uses_of_parameters`：表の I4 の 2 行。
- `adr0077_i5_parses_row_arguments`：表の I5 の 3 行。構文木の形も確かめる。
- `adr0077_i6_row_arguments_ignore_order`、`adr0077_i7_same_labels_pair_in_order`、`adr0077_i12_occurs_check_crosses_rows`：それぞれ表の行（単体テスト）。
- `adr0077_i8_row_arguments_are_invariant`、`adr0077_i9_shares_row_variables`、`adr0077_i10_row_kind_annotation`、`adr0077_i11_rejects_row_instance_heads`：それぞれ表の行。
- `adr0077_i13_programs_without_row_parameters_are_unchanged`：`tests/` と `stdlib/` の `.emet` を型検査し、この ADR の前の版の結果と比べる。前の版の結果は、実装の最初のコミットで固定ファイルとして記録する。
- `adr0077_a2_row_parameterized_values_agree_across_backends`：A2 のプログラムを直接評価器と Wasm で動かし、結果を比べる。
- `adr0077_a3_explains_e02123`：A3。A4 は手で確かめ、A5 は `bin/budget-check` で確かめる。

テストは実装より先に書き、失敗することを確かめてから実装する。

## トレードオフ

### 得るもの

作用を持つ計算をデータに入れて持ち回る型を、カインドで検査しながら書ける。
今は誤って受け付けている `Task Int Int` のような型を弾ける。
行の引数に具体の行を書けるので、`Task (<Ask>) Int` のような型を注釈に書ける。

### 失うもの、費用

型の式を `Ty` に直す処理が、カインドを受け取るように変わる。
今の `lower_type_expr` はカインドを見ずに型を作るので、`data` と `type` のパラメータのカインドと、シグネチャの型の変数のカインドを渡す経路を足す必要がある。
`Ty` にバリアントを一つ足すので、`Ty` を網羅して照合する箇所をすべて直す（[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の見積もりと同じ範囲）。
行の引数の単一化（ラベルが同じ要素を順に組にするもの）と、二つの推論変数をまたぐ occurs check は、新しく書く。

行の引数の構文は括弧を求めるので、見た目が重い。
括弧を省く構文（カインドで読み分ける構文）は、構文解析の段でカインドが分からないので採らなかった。

今の振る舞いを変える。
行の変数として使った `data` のパラメータに、行でない型を渡しているプログラムは、`E02110` になる。
そのようなプログラムが `.emet` のソースにあるかは、宣言の行の検索では 0 件だったが、複数行の宣言と利用者のコードは確かめていない（未確認）。
`Row` という名前の型を値種別に使うプログラムも書けなくなるが、今のソースに `Row` という型は無い。

行の引数を不変にしたので、行の小さい値を、行の大きい型の位置に置けない。
利用者は、行の変数で多相にした型（`Task e Int`）を書く必要がある。

mCore の降下が、具体化した型を鍵にして関数を複製するとき、`Ty::Row` を含む鍵をどう作るかは調べていない（未確認）。
要素の順を正規化するので、並べ替えただけの行が別の鍵になることは無いと見込むが、A2 で確かめる。

### 既存の ADR との関わり

- [ADR 0003](0003-type-system-hkt-dependent-refinements.md) のカインド体系（`*`、`* -> *`、値種別）に、`Row` を足す。[ADR 0003](0003-type-system-hkt-dependent-refinements.md) の I1（カインドの合わない適用は単一化の前に弾く）は、行の引数にも当てはまるように広がる。採択するときは、[ADR 0003](0003-type-system-hkt-dependent-refinements.md) の「実装すること」2 を、この ADR が補う（supplement）と記録する。
- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) の行の記法と、`<E> T` の作用の注釈の読み方は変えない。[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) の I1（型構築子の適用とエフェクト行の注釈は構文の上で互いに独立）は、行の引数を括弧で囲むことで保つ。採択するときは、行を型の適用の引数に置けるようにしたことを、[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) の「実装すること」2 を補う（supplement）と記録する。
- [ADR 0076](0076-add-rank-n-types-and-type-operators.md) の決定のうち、束縛変数の種類の表し方と、行の変数のカインドの構文を、実装すること 7 のとおり補う。[ADR 0076](0076-add-rank-n-types-and-type-operators.md) が採択されたら、採択するときに、その部分をこの ADR が補う（supplement）と記録する。

## 参考文献

なし（この ADR の判断は、上の調査とソースだけに基づく）。
