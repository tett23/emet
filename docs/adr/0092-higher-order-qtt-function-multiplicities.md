# ADR 0092: 高階関数型における QTT 多重度（%1 ->）の保持と検査

Status: accepted-pending

## 文脈

現行の `emet` は [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md) によりトップレベル関数の引数に対する QTT（Quantitative Type Theory）多重度 `0`、`1`、`ω` の検査と `0` 引数消去を備えている。
しかし、高階関数の引数や戻り値に現れる線形矢印 `%1 ->` は型検査の内部表現で保持されておらず、クロージャや高階引数を通じた線形性検査が行われない。
そのため、`std::Function` に線形リソースを安全に扱う高階コンビネータ `withLinear` および `withLinearEither` を追加しても、線形使用や二重解放の誤りを型検査で防げない。

本 ADR は、`Ty::Fun` と `lower_ty` における `Multiplicity` の保持、高階関数型とクロージャをまたぐ `%1 ->` 線形性検査の規則、および `std::Function` への `withLinear` と `withLinearEither` の追加仕様を定める。

## 調査した事項

[src/syntax.rs](../../src/syntax.rs#L360-L414) と [src/cst.rs](../../src/cst.rs#L2134-L2275) を調査し、構文と AST における多重度の扱いを確認した。
`Multiplicity` 列挙型（`Zero`, `One`, `Many`）と、`TypeExpr::Fun` および `TypeExpr::DepFun` の `multiplicity` フィールドはすでに実装されている。
また、CST 降下処理はトップレベルシグネチャだけでなく、括弧で囲まれた高階関数の引数位置（例：`(r %1 -> Unit)`）にある `%0 ->`、`%1 ->`、`%ω ->` も構文解析して `TypeExpr` へ格納している。

一方で、[src/typesys.rs](../../src/typesys.rs#L970-L975) の型チェッカ内部表現 `Ty::Fun` には `multiplicity` フィールドが存在しないことを確認した。
[src/typesys.rs](../../src/typesys.rs#L4834-L4864) の `lower_ty` は `TypeExpr::Fun` と `TypeExpr::DepFun` を `Ty::Fun` へ変換する際に `multiplicity` を読み捨てている。
そのため、[src/typesys.rs](../../src/typesys.rs#L7429-L7446) の `unify_sub` と [src/typesys.rs](../../src/typesys.rs#L7548-L7565) の `unify_exact` は関数型の矢印多重度を比較できない。

さらに、[src/typesys.rs](../../src/typesys.rs#L14615-L14635) と [src/typesys.rs](../../src/typesys.rs#L15057-L15113) の QTT 検査実装を調べ、検査範囲の制約を確認した。
`extract_param_multiplicities` は `TypeExpr` の最上位の矢印列のみを収集し、`check_qtt_group` はトップレベルの関数等式群だけを対象として、最上位の多重度がすべて `Multiplicity::Many` なら直ちに検査を打ち切っている。
[src/typesys.rs](../../src/typesys.rs#L14911-L14923) の `qtt_usage_expr` における `Expr::Lambda` 分岐は、ラムダ自身の仮引数の多重度を期待型から取得せず、外側の多重度 `1` の変数をラムダが捕捉した場合の呼び出し回数制約も検査していない。
また、[src/typesys.rs](../../src/typesys.rs#L14759) と [src/typesys.rs](../../src/typesys.rs#L15077-L15103) が現在送出している `E02117` と `E02118` は、[src/explain.rs](../../src/explain.rs#L421-L433) で別の意味（`forall` 下の型適用解決不能とインスタンス頭の型演算子）に登録済みであることも確認した。

加えて、[stdlib/Function.emet](../../stdlib/Function.emet#L1-L21) と [src/stdlib.rs](../../src/stdlib.rs#L2423-L2481) には `id`、`const`、`flip`、`compose`、`on`、`apply`、`until`、`asTypeOf` が登録されており、`withLinear` と `withLinearEither` は未実装である。

## 実装すること

### 1. `Ty::Fun` と `lower_ty` での `Multiplicity` 保持と単一化

`Ty::Fun` に `multiplicity: Multiplicity` フィールドを追加し、`lower_ty` で `TypeExpr::Fun` と `TypeExpr::DepFun` の `multiplicity` をそのまま転写する。
`app_ty`（`__Fun` の再構築）および既定の純粋矢印構築箇所（コンストラクタ型展開や `peel_lambda_arrows` でメタ型変数を関数型へ解く場合）では `Multiplicity::Many` を設定する。
一方で、`head_con_name` と `decompose_app`（[src/typesys.rs](../../src/typesys.rs#L1144), [L1157-L1173](../../src/typesys.rs#L1157-L1173)）は `effect.is_pure() && multiplicity == Multiplicity::Many` を満たす場合のみ `Ty::Fun` を `__Fun` として扱い、`%1 ->` や `%0 ->` が `decompose_app_for_unify` から `app_ty` を経由して `Many` へ失われるのを防ぐ。
同様に、`check_lambda`（[src/typesys.rs](../../src/typesys.rs#L9660-L9738)）は `peel_lambda_arrows` で `expected` から剥がした各矢印の `multiplicity` を構築する `Ty::Fun` に保持し、`expected` に関数型がない場合のみ `Multiplicity::Many` を既定値とする。
加えて、`resolve`、`subst_ty`、`subst_skolem`、`subst_ty_kinds`、`subst_evidence`、および `freshen_dep_effect_labels` などの全変換経路で `multiplicity` を保存する。

`unify_exact` および `unify_sub` で二つの `Ty::Fun` を比較する際は、引数型、効果行、戻り値型に加えて `multiplicity` の一致を検査する。
多重度が異なる関数型（例：`a -> b` と `a %1 -> b`）を単一化する場合は、既存の型不一致診断 `E02101` を返して拒否する。

### 2. 高階引数、ラムダ式、およびクロージャ捕捉に対する QTT 検査

高階関数型の `%1 ->` を検査するため、トップレベル等式だけでなく式全体の型情報（`Ty::Fun` の `multiplicity`）を参照する QTT 検査を行う。
期待型 `Ty::Fun { multiplicity, .. }` を受けるラムダ式（`check_lambda` および遅延検査対象 `Expr::Lambda`）では、各仮引数へ対応する矢印の `multiplicity` を束縛し、線形（`1`）仮引数が本体および分岐内でちょうど 1 回使用されることと、消去（`0`）仮引数が実行時に参照および照合されないことを検証する。
局所 `where` 定義については、`WhereItem::Sig` により `where_sig_exprs`（[src/typesys.rs](../../src/typesys.rs#L13868-L14072)）へ明示的な型注釈が登録された束縛群に対して `check_qtt_group` を実行して同じ規則を検証し、型注釈のない `where` 定義は本 ADR の検査対象外とする。

外側の線形変数（`1` 多重度）を自由変数として捕捉するラムダ式については、クロージャが 0 回または複数回呼ばれる文脈へ逃げることを防ぐ。
具体的には、外側の `1` 多重度変数を捕捉したラムダ式が非線形（`Many`）の引数位置、複数回呼ばれ得る束縛、またはデータ構造（タプルやリストなど）へ渡される場合を線形性違反として拒否する。
一方、捕捉した線形変数をそのまま 1 回だけ消費する線形引数位置（または直ちに 1 回適用される局所文脈）では、消費回数 `1` として追跡する。

新規に検査する高階多重度違反およびクロージャ捕捉違反の診断コードには、[src/explain.rs](../../src/explain.rs) で別用途に登録済みの `E02117` や `E02118` と衝突しない `02` 帯の未割当番号として `E02124`（高階多重度不一致および高階 `%1` / `%0` 使用違反）と `E02125`（線形変数の非線形クロージャ捕捉違反）を採用し、双方を `DiagnosticRegistry::builtin()`（`BUILTIN_ENTRIES`）へ登録する。

### 3. `std::Function` への `withLinear` と `withLinearEither` の追加

[stdlib/Function.emet](../../stdlib/Function.emet) と [src/stdlib.rs](../../src/stdlib.rs) の `Function` エントリに次の 2 関数を追加する。

```emet
pub withLinear :: (Unit -> <|e> r) -> (r %1 -> <|e> Unit) -> (r %1 -> <|e> (r, a)) -> <|e> a
pub withLinearEither :: (Unit -> <|e> r) -> (r %1 -> <|e> Unit) -> (r %1 -> <|e> Either (r, b) (r, a)) -> <|e> Either b a
```

`withLinear` は `acquire ()` で資源 `r` を取得し、`use` が返した `(r, a)` から `r` を `release` へちょうど 1 回渡して解放した後に `a` を返す。
`withLinearEither` は `use` の戻り値 `Either (r, b) (r, a)` の `Left` 分岐と `Right` 分岐の双方で `r` を `release` へちょうど 1 回渡して解放し、`Either b a` を返す。

## 実装しないこと

- 多重度多相（Idris 2 の `%m ->` のような多重度変数と線形制約ソルバ）の導入。
- `a %1 -> b` と `a -> b` の間の暗黙的な部分型変換（矢印の多重度は単一化で厳密一致を要求する）。
- 無名クロージャ内部の `0` 多重度引数に対する `mcore` 降下時の新規クロージャ ABI 消去最適化（[ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md) の既知関数呼び出し時消去を維持する）。
- `where_sig_exprs` に型注釈を持たない無注釈の局所 `where` 定義に対する多重度推論および QTT 検査（従来どおり `Many` として扱う）。
- 既存のトップレベル QTT 検査（[src/typesys.rs](../../src/typesys.rs#L14759), [L15077-L15103](../../src/typesys.rs#L15077-L15103)）が送出している `E02117` と `E02118` の重複コードの移行（[ADR 0093](0093-diagnostic-code-prefix-allocation.md) と整合させ、既存の [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md) 挙動と分離して別対応のクリーンアップへ先送りする）。

## 型とデータ構造

[src/typesys.rs](../../src/typesys.rs#L970-L975) の `Ty::Fun` を次の定義へ変更する。

```rust
pub enum Ty {
    // ...
    Fun {
        multiplicity: Multiplicity,
        param_name: Option<String>,
        param: Box<Ty>,
        effect: EffRow,
        ret: Box<Ty>,
    },
    // ...
}
```

`Display for Ty` および `format_ty_for_hover` の出力書式は、`param_name` の有無と `multiplicity` ごとに次の表のとおりとする。
ただし、純粋（`effect.is_pure()`）な場合は矢印の直後に戻り値型を置き、非純粋（`!effect.is_pure()`）な場合は矢印の直後に `{effect} ` を挟む（`format_ty_for_hover` では戻り値側を `ret_s = format_ty_for_hover(ret)` で再帰整形する）。

| `param_name` | `multiplicity` | `Display for Ty`（純粋 / 非純粋） | `format_ty_for_hover`（純粋 / 非純粋） |
| --- | --- | --- | --- |
| `None` | `Zero` | `({param} %0 -> {ret})` / `({param} %0 -> {effect} {ret})` | `{param} %0 -> {ret_s}` / `{param} %0 -> {effect} {ret_s}` |
| `None` | `One` | `({param} %1 -> {ret})` / `({param} %1 -> {effect} {ret})` | `{param} %1 -> {ret_s}` / `{param} %1 -> {effect} {ret_s}` |
| `None` | `Many` | `({param} -> {ret})` / `({param} -> {effect} {ret})` | `{param} -> {ret_s}` / `{param} -> {effect} {ret_s}` |
| `Some(name)` | `Zero` | `({0 {name} :: {param}} -> {ret})` / `({0 {name} :: {param}} -> {effect} {ret})` | `{0 {name} :: {param}} -> {ret_s}` / `{0 {name} :: {param}} -> {effect} {ret_s}` |
| `Some(name)` | `One` | `({1 {name} :: {param}} -> {ret})` / `({1 {name} :: {param}} -> {effect} {ret})` | `{1 {name} :: {param}} -> {ret_s}` / `{1 {name} :: {param}} -> {effect} {ret_s}` |
| `Some(name)` | `Many` | `(({name} :: {param}) -> {ret})` / `(({name} :: {param}) -> {effect} {ret})` | `({name} :: {param}) -> {ret_s}` / `({name} :: {param}) -> {effect} {ret_s}` |

## 不変条件

- I1: `TypeExpr::Fun` と `TypeExpr::DepFun` の `multiplicity` は `lower_ty` を通じて `Ty::Fun` に保持され、異なる `multiplicity` を持つ関数型同士の単一化は型エラーとして拒否される。
- I2: 期待型に `%1 ->` を持つ高階引数位置へ渡されたラムダ式または関数は、仮引数の使用回数が 0 回、2 回以上、または分岐間で不一致である場合に型検査で拒否され、全分岐でちょうど 1 回使用された場合のみ受理される。
- I3: 外側の `1` 多重度変数を捕捉するラムダ式を非線形（`Many`）な文脈へ渡すプログラムは型検査で拒否され、`std::Function` の `withLinear` と `withLinearEither` は資源の二重解放や解放漏れを型エラーで防ぎつつ正常系で正しい結果を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `(Int -> Int)` を `(Int %1 -> Int) -> Int` へ渡す式 | `Ty::Fun` の多重度不一致（`Many != One`、`E02101`）として型エラーになる | I1 |
| `withLinear acq rel (\r -> (r, r))` と `withLinear acq (\_ -> ()) (\r -> (r, 1))` | 高階 `%1 ->` 仮引数の二重使用または未使用（`E02124`）として型エラーになる | I2 |
| `f :: Int %1 -> Int` の仮引数 `r` を捕捉する `(\_ -> r)` を非線形引数 `(Unit -> Int)` へ渡す式（例：`useNonLinear (\_ -> r)`） | 非線形クロージャによる線形変数捕捉違反（`E02125`）として型エラーになる | I3 |
| 正常な `withLinear` と `withLinearEither`（`Left` と `Right` の両分岐） | 型検査を通過し `release` が 1 回だけ評価されて結果値を返す | I2, I3 |

## 受けいれ条件

- A1: `Ty::Fun` と `lower_ty` の `Multiplicity` 保持、単一化検査、高階ラムダ検査、およびクロージャ捕捉検査が [src/typesys.rs](../../src/typesys.rs) で動作し、既存の [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md) テストを含む全単体テストおよび結合テストが通過する。
- A2: `std::Function` に `withLinear` と `withLinearEither` が実装され、`tests/adr0092.rs` の正常系と違反系テストが通過し、[docs/specifications.md](../specifications.md)（および必要に応じた README）が更新される。

## テスト設計

- `tests/adr0092.rs` に次の結合テストを追加して先に失敗を確認してから実装する。
  - `adr0092_i1_ty_fun_preserves_and_checks_multiplicity`: `lower_ty` による多重度保持と `(a -> b)` 対 `(a %1 -> b)` 単一化拒否の検証。
  - `adr0092_i2_higher_order_linear_lambda_usage_checked`: 高階 `%1 ->` 位置のラムダでの 0 回使用、2 回使用、分岐不一致の拒否と正常使用の受理を検証。
  - `adr0092_i3_linear_closure_capture_and_with_linear_either`: 非線形クロージャによる `1` 変数捕捉の拒否と `withLinear` および `withLinearEither` の実行結果検証。
  - `adr0092_a1_a2_stdlib_function_and_regression`: `std::Function` の公開署名、`E02124` と `E02125` の診断コード登録、および既存 QTT テストとの非退行検証。

## トレードオフ

- `Ty::Fun` の多重度に部分型変換を入れず厳密一致を要求することで、型推論と双方向型検査の実装を単純かつ予測可能に保てる一方、`a %1 -> b` の関数値を既存の `a -> b` 期待位置へそのまま渡すには薄いラッパ `\x -> f x` が必要になる。
- 多重度多相を今回見送ることで `Ty` と `Scheme` の複雑化を抑えられるが、多相高階関数の線形版と非線形版（`apply` と線形版高階関数）は個別の関数として提供する形となる。

## 参考文献

- [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md)
- [src/typesys.rs](../../src/typesys.rs#L970-L975)
- [src/typesys.rs](../../src/typesys.rs#L4834-L4864)
- [src/typesys.rs](../../src/typesys.rs#L14615-L15113)
- [stdlib/Function.emet](../../stdlib/Function.emet)
