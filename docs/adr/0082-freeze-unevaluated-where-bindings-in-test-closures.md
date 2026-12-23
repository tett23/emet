# ADR 0082: テストの関数に捕捉された where の未評価の束縛と局所関数を凍結で失わない

Status: superseded [{"part":"「型とデータ構造」の `captured_layers`","by":["docs/adr/0166-keep-captured-environments-shared-when-freezing.md"],"kind":"replace"},{"part":"「実装しないこと」のうち、モジュールの `where` の層の凍結を変えない点","by":["docs/adr/0166-keep-captured-environments-shared-when-freezing.md"],"kind":"replace"}]

## 文脈

`emet test` は、モジュールが返した `TestTree` を `FrozenVal` に凍結し、各テストを別のスレッドで復元して実行する。
凍結は、関数値が捕捉した環境を層ごとに写し、復元はその層から環境を作り直す。
[ADR 0049](0049-break-local-where-reference-cycles.md) は、局所 `where` の層で、局所関数を `FrozenVal::SelfWhereRef` に、未評価と評価中のサンクを `FrozenVal::Unit` に凍結すると決めた（同 ADR の「サンクの評価と凍結」）。

しかし、この凍結では、テストの関数が同じ `where` の束縛を参照すると、復元した関数がその束縛の値を得られない。
`SelfWhereRef` の束縛は復元で捨てられ、未評価のサンクは `Unit` の値として復元される。
そのため、テストは型の合わない値や未束縛の名前で失敗する。

## 調査した事項

次の二つのテストは、凍結を経ずに評価すれば通るが、`emet test` では失敗した。

```text
tests :: TestTree
tests = describe "frozen" [it "where-thunk" check]
  where {
    expected :: Nat
    expected = 4
    check :: Unit -> <Fail> Unit
    check () = assertEqual "four" 4 expected
  }
```

```text
$ emet test FrozenT.emet --seed 7 --no-history
[FAIL] frozen/where-thunk (670 us)
  values are not comparable
```

```text
tests :: TestTree
tests = describe "frozen" [it "where-fn" check]
  where {
    double :: Nat -> Nat
    double n = n + n
    check :: Unit -> <Fail> Unit
    check () = assertEqual "four" 4 (double 2)
  }
```

```text
$ emet test FrozenFn.emet --seed 7 --no-history
[FAIL] frozen/where-fn (598 us)
  unbound identifier `double`
```

出力は、main のコミット `8952746` を `cargo build --bin emet` でビルドし、`LIBPEGHS` に libpeghs 0.1.0-rc10 を指定して得た（2026-12-14）。

一つ目のテストで、凍結の前に `describe (expected == 4 ? "frozen" : "other")` として `expected` を評価しておくと、テストは通った。
したがって、一つ目のテストの失敗の原因は、凍結の時点で `expected` が未評価だったことにある。
二つ目のテストの失敗の原因は、次の段落に書く、復元が `SelfWhereRef` を飛ばすことにある。

[評価器](../../src/eval.rs)の `freeze_env` は、`EnvNode::LocalFrame` の `LocalBinding::Function` を `SelfWhereRef` に、`Pending` と `Busy` のセルを `FrozenVal::Unit` に凍結する。
`thaw_frozen_val` の `FrozenVal::PartialFn` の処理は、層の `SelfWhereRef` を環境に入れずに飛ばす。
`lower_where_template` は、`EvalWhereThunkSpec` に低下した後の式 `expr` と型の注釈から作った `TypeHint` だけを入れ、元の構文の式と型を残さない。
局所関数のテンプレートの `FnDef` は、元の等式を `raw_equations` に持つ。

## 実装すること

局所 `where` の層を凍結するとき、各束縛を復元できる形で写す。
局所関数は、元の等式、引数の数、`lazy` の引数の位置を写す。
`Done` のサンクは値を写し、`Pending` のサンクと、見張りが解放された `Busy` のサンク（[ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md)）は元の式と型の注釈を写す。
見張りが生きている `Busy` のサンクは、評価が中断されているので、今と同じく `FrozenVal::Unit` とする。
この扱いは `Busy` が式の仕様を保つことを前提にするので、この ADR は [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) の後に実装する。

復元は、一つの層を一つの `EnvNode::LocalFrame` として作り直す。
局所関数と未評価のサンクは、同じ層とそれより外の層の名前を局所の名前として低下し、新しい `LocalBinding` にする。
未評価のサンクは、復元した先で初めて要求されたときに一度だけ評価する。

この変更は、[ADR 0049](0049-break-local-where-reference-cycles.md) の「サンクの評価と凍結」のうち、局所関数を `SelfWhereRef` に、未評価と評価中のサンクを `Unit` に凍結する決定を置き換える。
凍結のときに式を評価しない決定は保つ。

## 実装しないこと

モジュールの `where` の層 (`EnvNode::ModuleWhereFrame`) の凍結、継続の凍結（`Unit` のまま）、`TestTree` の形、テストの並列実行の方式は変えない。
復元はテストごとに行うので、同じ未評価のサンクを参照する二つのテストは、それぞれの復元でサンクを一度ずつ評価する。
テストをまたいでサンクの評価を一度にまとめる扱いは入れない。

## 型とデータ構造

```text
FrozenLayer = Bindings(BTreeMap<String, FrozenVal>)          -- 今の層
            | Local(Vec<(String, FrozenLocal)>)               -- 局所 where の層
FrozenVal::PartialFn.captured_layers: Vec<FrozenLayer>
FrozenLocal = Value(FrozenVal)
            | Function { arity: usize, lazy_params: Vec<bool>, equations: Vec<FunEq> }
            | Deferred { expr: Expr, type_hint: Option<TypeExpr> }
EvalWhereThunkSpec += raw_expr: Rc<Expr>, raw_type: Option<TypeExpr>
```

`FrozenVal::PartialFn` の `captured_layers` の要素は、局所 `where` の層を `FrozenLayer::Local` で、ほかの層を今と同じ写像の `FrozenLayer::Bindings` で表す。
復元は `Deferred` の `type_hint` を `type_expr_hint_from` で `TypeHint` に変える。
局所 `where` の層では `SelfWhereRef` を使わなくなる。

## 不変条件

- I1: テストの関数が捕捉した `where` の束縛を、凍結と復元の後に引くと、凍結しない評価と同じ値になる。
- I2: 凍結は式を評価せず、効果を起こさない。
- I3: 復元した層の未評価のサンクは、一つの復元の中で高々一度だけ評価する。
- I4: 復元した局所関数の自由変数は、凍結の前に定義した環境の束縛に一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 層に束縛なし | 復元した環境は外の層と同じ | I1 |
| 未評価のサンク一つを参照するテスト | 通る | I1, I2 |
| 評価済みのサンク一つを参照するテスト | 通る（再評価しない） | I1, I3 |
| 同じサンクを二度参照するテスト | 評価は一度 | I3 |
| 兄弟の局所関数を呼ぶテスト | 通る | I1, I4 |
| 局所関数と同じ名前の変数が外の層にある | 局所関数を呼ぶ | I4 |
| 効果を行うサンクを参照しないテスト | 効果なし | I2 |

## 受けいれ条件

- A1: 調査した事項の二つのテストが `emet test` で通る。

## テスト設計

最初に `adr0082_a1_frozen_where_thunk` と `adr0082_a1_frozen_where_fn` を `src/eval/where_lifetime_tests.rs` に加え、変更前にそれぞれ `values are not comparable` と `unbound identifier` で失敗することを確かめる。
`adr0082_i2_i3_deferred_once` は、`Trace` を行うサンクを二度参照するテストで、凍結の時点でトレースが空であり、復元後に一度だけ記録されることを確かめる。
`adr0082_i4_shadowed_sibling` は、外の層に同じ名前の束縛を置き、局所関数が呼ばれることを確かめる。
`src/eval/where_lifetime_tests.rs` の [ADR 0049](0049-break-local-where-reference-cycles.md) の試験 `adr0049_i4_observations` は `SelfWhereRef` を確かめているので、`FrozenLayer::Local` を確かめる形に直し、名前を `adr0049_i4_adr0082_i1_observations` に付け直す。

## トレードオフ

凍結した値は、未評価の式と局所関数の等式を持つ分だけ大きくなる。
一方、凍結の前にサンクを評価する方法と違い、テストが参照しない束縛の効果を起こさない。

## 参考文献

- [ADR 0049](0049-break-local-where-reference-cycles.md)
- [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md)
- [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)
