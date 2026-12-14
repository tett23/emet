# ADR 0078: 宣言の先頭で量化するカインド多相

Status: accepted-pending

## 文脈

Emet のカインドの推論は、決まらないカインドを `*` に倒す（`0f8c006` の [src/typesys.rs:8022-8031](../../src/typesys.rs) の `default_star`）。
[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の実装すること 7 も、この既定を強連結成分の単位で保つ。
そのため、どのカインドの型でも引数に取れる型構築子を書けない。
たとえば `data Proxy t = Proxy` の `t` は `*` に倒されるので、`Proxy Maybe` はカインドの不一致になる。

[ADR 0076](0076-add-rank-n-types-and-type-operators.md)（System Fω の型、提案中）は、カインド多相を足さないと決め、別の ADR に残した。
この ADR は、その残した部分のうち、宣言の先頭で暗黙に量化するカインド多相（prenex なカインド多相）を決める。
カインドの変数を型の内側で量化すること（ランク N のカインド多相）と、カインドを型として扱うこと（`Type :: Type`）は決めない。

この ADR は [ADR 0076](0076-add-rank-n-types-and-type-operators.md) の後に実装する。
宣言の依存関係のまとまり（強連結成分）ごとにカインドを推論することと、型シノニムのパラメータのカインドを本体から推論することを、[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の実装すること 7 と 4 が入れるからである。
カインドを `*` に倒す代わりに一般化する処理は、そのまとまりの単位で行う。

## 用語

- カインドの推論変数：推論の途中の未知のカインド。今の `Kind::Var`。単一化で解かれる。
- カインドの変数：注釈に小文字の名前で書くカインド。書いた宣言の中では剛体であり、自分のほかのカインドと単一化しない。宣言の外からは、量化した変数として見える。
- カインドのスキーム：変数を先頭で量化したカインド（`forall k. k -> *`）。
- カインドの一般化：宣言の推論の後に残ったカインドの推論変数と、宣言に書いたカインドの変数を、カインドのスキームの量化した変数にすること。
- カインドの具体化：カインドのスキームの量化した変数を、新しいカインドの推論変数に置き換えること。
- 強連結成分：宣言の依存グラフで、互いに参照しあう宣言のまとまり。

[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の用語（推論変数、スコーレムなど）は、同じ意味で使う。

## 調査した事項

この節のソースの行番号は、`origin/main` の [0f8c006](https://github.com/tett23/emet/commit/0f8c0068aa2d8bad9fb0e9ac04da314a2104ee61) のものである。

### 今のカインドの表現と既定

カインドは `Kind::{Star, Value(String), Arrow, Var(usize)}` で表す（[src/typesys.rs:548-553](../../src/typesys.rs)）。
`Kind::Var` は推論の途中の未知のものとしてだけ使い、量化したカインドの変数を表すものは無い。
`DataInfo` と `ClassInfo` は、カインドを一つの `Kind` として持つ（[src/typesys.rs:884-889、903-908](../../src/typesys.rs)）。

`data` のパラメータのカインドは、構築子を検査した後に `default_star` で決まらない変数を `*` に倒して確定させる（[src/typesys.rs:8022-8031](../../src/typesys.rs)）。
`class` のパラメータも同じく `default_star` で確定させる（[src/typesys.rs:8134 からの `class` の収集](../../src/typesys.rs)）。
カインドの注釈は、`*`、大文字の名前（値種別）、矢印だけを読む（[src/cst.rs:1410-1415](../../src/cst.rs)）。

### 確かめた振る舞い

`data Proxy t = Proxy` のもとで `p2 :: Proxy Maybe` と書くと、`E02110 kind mismatch in type argument: expected '*', found '* -> *'` になる。
これは手元の `target/debug/emet`（`e053111` の版、`0f8c006` の祖先でない版）で `emet build <file> --emit mcore-ir -o /dev/null` を動かして確かめた。
`default_star` を宣言ごとに呼ぶ箇所は `0f8c006` でも同じだが、`0f8c006` のビルドでは確かめ直していない（未確認）。

### 推論変数とカインド

推論で使う型 `Ty` と推論変数 `Ty::Meta(usize)` は、カインドを持たない（[src/typesys.rs:634 の `enum Ty`](../../src/typesys.rs)）。
今は、型構築子のカインドが一つに決まり、シグネチャの型の変数のカインドもシグネチャごとに一つに決まる。
そのため、推論変数を、カインドの違う型に解くことは起きないと見込める（推測）。
カインド多相を入れると、一つの型構築子を、使う場所ごとに違うカインドで使える。
そうすると、推論変数のカインドを確かめずに解くと、カインドの違う型に解いてしまう場合が生じる。
たとえば、`q :: Proxy a -> a -> Int` の `a` は値の型の位置に現れるので、カインドは `*` に決まる。
`p :: Proxy Maybe` のもとで `q p` と書くと、`Proxy ?a` と `Proxy Maybe` の単一化で `?a := Maybe` に解けてしまう。
この例は、実装の前の机上の検討であり、動かして確かめてはいない。

### 文献

- GHC は、カインド多相を [Yorgey ほか 2012] の設計で入れた。この論文は、カインドが少なく多相を持たないことで、`Typeable` のような型クラスをカインドごとに分けて書く必要があったことを、動機に挙げている。
- GHC の利用者向けの手引きは、カインドの注釈の無い宣言の再帰的な使用は単相として扱い、多相な再帰には宣言の完全なカインドの注釈（今は standalone kind signature）が要ると書く（[GHC PolyKinds]）。

## 実装すること

### 1. カインドの変数の構文

カインドの注釈に、小文字の名前のカインドの変数を足す。
例は `data Proxy (t :: k) = Proxy` と `data App (f :: k -> *) (a :: k) = App (f a)` である。
カインドの変数は、それを書いた宣言（`data`、`type`、`class`、シグネチャ）の先頭で暗黙に量化する。
宣言の中では、カインドの変数は剛体である。
たとえば `data T (a :: k) where { TI :: T Int }` は、`k` を `*` に単一化しようとするので `E02110` になる。
注釈を書いた利用者は、その宣言がどのカインドにも使えることを意図しているので、黙って `*` に決めない。
カインドの変数を明示して量化する構文（`forall k.`）は足さない。

構文は、正本の文法 `grammar/Emet.hpeg` と、その変換 `src/cst.rs` に足す（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。

### 2. カインドの一般化

`data`、`type`、`class` の宣言のカインドは、強連結成分ごとに推論する（[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の実装すること 7）。
成分の中の宣言をすべて検査した後、決まらないカインドの推論変数を `*` に倒さず、一般化する。
そのため、`data Proxy t = Proxy` のカインドは `forall k. k -> *` になる。

成分の中では、宣言どうしの使用は単相とする。
カインドの多相な再帰は扱わない。
パラメータにカインドの変数を注釈しても、成分の中の使用は単相のままとし、宣言全体のカインドの注釈（standalone kind signature）の構文も足さない。
これは、[GHC PolyKinds] の、注釈の無い宣言の再帰的な使用の扱いと同じである。

`effect` のパラメータのカインドは、今と同じく、注釈が無ければ `*` にする（[src/typesys.rs:8066-8072](../../src/typesys.rs)）。
操作の型にパラメータが現れないときも、一般化しない。

### 3. カインドの具体化

カインドが多相な型構築子とクラスを型の式で使うたびに、カインドのスキームを具体化する。
そのため、`f :: Proxy Int -> Proxy Maybe -> Int` は、二つの `Proxy` を別のカインドで使えるので通る。

シグネチャの型の変数のうち、カインドが決まらないものは、そのシグネチャで一般化する。
たとえば `g :: Proxy t -> Int` の `t` のカインドは、`g` を参照するたびに具体化する。

シグネチャの無い局所束縛を汎化するときは、汎化する推論変数のカインドに残ったカインドの推論変数も、あわせて一般化する。
たとえば `h x = Proxy` の結果の型 `Proxy ?t` は、`?t` のカインドの推論変数ごと汎化する。
最上位の宣言の検査を終えたときに残ったカインドの推論変数は、`*` に倒す。
そのような推論変数は、汎化されない式の中にだけ残り、宣言の型に現れないからである。

### 4. 推論変数のカインド

推論変数に、カインドを持たせる。
推論変数のカインドは、型のスキームを具体化するときに、量化した型の変数のカインドから決める。
そのため、型のスキーム `Scheme` に、量化した型の変数のカインドを持たせる（今の `Scheme` は制約と型だけを持つ。[src/typesys.rs:878-881](../../src/typesys.rs)）。
カインドが多相な型の変数は、新しいカインドの推論変数をカインドに持つ推論変数にする。
スキームを経ずに作る推論変数（今の `fresh_meta()` の呼び出し）は、新しいカインドの推論変数をカインドに持つ。

スコーレムと、[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の Miller パターンの解 `Ty::Lam` のパラメータにも、カインドを持たせる。
スコーレムのカインドは、スコーレムに置き換えた型の変数のカインドである。
`Ty::Lam` のパラメータのカインドは、抽象したスコーレムのカインドである。

推論変数を型に解くときは、推論変数のカインドと型のカインドを単一化する。
単一化できないときは `E02110` にする。
これで、調査した事項の `q` の例は、`?a`（カインド `*`）を `Maybe`（カインド `* -> *`）に解こうとした時点で `E02110` になる。

型のカインドは、型構築子のカインドのスキームを具体化し、型の適用の規則で求める。
型検査器は、型の推論とカインドの推論で同じ `KindChecker` を共有し、推論変数を解くたびにカインドを求める。

### 5. 型クラス

クラスのパラメータのカインドも、`data` と同じく一般化できる。
インスタンスの頭は、クラスのカインドのスキームを具体化したカインドで検査する。
そのため、カインドが多相なクラスに、`instance C Int` と `instance C Maybe` のように、違うカインドの型のインスタンスを置ける。

制約を解くときは、4 のとおり推論変数のカインドを確かめるので、カインドの違うインスタンスの頭に誤って合わせることは無い。

Typeclassopedia のクラスと型（`Functor`、`Category` など）のカインドは変わらない。
これらは、推論を経ずに、Rust のコードで固定したカインドで登録しているからである（[src/typesys/typeclassopedia.rs:48-49、66-69、104-107](../../src/typesys/typeclassopedia.rs)）。
たとえば `Category` は `* -> * -> *` で登録しており、`stdlib/Category.emet` の `cid :: k a a` から推論すれば決まらない `a` のカインドも、一般化されない。
ほかの標準ライブラリの宣言は、利用者の宣言と同じく推論し、一般化する。

### 6. GADT とカインド

GADT の構築子が、カインドが多相なパラメータのカインドを構築子ごとに違うものに決めることは、扱わない。
たとえば `data T (a :: k) where { TI :: T Int; TM :: T Maybe }` は、剛体の `k` を `*` に単一化しようとするので、`E02110` になる（実装すること 1）。
注釈の無い `data T a where { TI :: T Int; TM :: T Maybe }` では、`a` のカインドは推論変数なので、`TI` が `*` に決め、`TM` が `* -> *` に決めようとした時点で `E02110` になる。
GADT のパターン照合で、分岐の中のカインドを精製することもしない。
これを扱うには、カインドの等式を証拠として持つ体系が要り、この ADR の範囲を超える。

### 7. [ADR 0076](0076-add-rank-n-types-and-type-operators.md) と [ADR 0077](0077-row-kind-and-row-parameterized-types.md) との関わり

[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の `forall` の束縛変数の注釈にも、カインドの変数を書ける（`forall (f :: k -> *). …`）。
そのカインドの変数は、`forall` を含むシグネチャの先頭で暗黙に量化する。
[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の Miller パターンの解 `Ty::Lam` のパラメータのカインドには、カインドの推論変数とカインドの変数が入りうる（実装すること 4）。

[ADR 0077](0077-row-kind-and-row-parameterized-types.md)（行のカインド、提案中）を実装したときは、カインドの推論変数は `Row` にも解け、量化した変数は `Row` にも具体化できる。
[ADR 0077](0077-row-kind-and-row-parameterized-types.md) は、カインドが `Row` の位置の引数を `Ty::Row` に直すと決めている。
カインドが推論変数かカインドの変数の位置では、型の式の段では引数が行かどうかを決められないので、引数そのものの形（括弧で囲んだ行か、カインドが `Row` の変数か）で決める。

### 8. 診断と表示

新しい診断のコードは足さない。
カインドの不一致は `E02110` で報告する。
一般化したカインドの変数は、診断と LSP のホバーで `k`、`k1`、`k2` … と表示する。
仕様書の型システムの節と README を、この ADR と同じ変更で直す。

## 実装しないこと

- カインドの変数を明示して量化する構文（`forall k.`）と、型の内側でカインドを量化すること。
- カインドを型として扱うこと（`Type :: Type`）と、データ型をカインドに持ち上げること（GHC の DataKinds）。
- 宣言のカインドの注釈（standalone kind signature）と、カインドの多相な再帰。
- GADT によるカインドの精製（実装すること 6）。
- Typeclassopedia のクラスと型のカインドの一般化（実装すること 5）。

## 型とデータ構造

```rust
// src/syntax.rs
pub enum KindExpr {
    Star,
    Value(String),
    Arrow(Box<Spanned<KindExpr>>, Box<Spanned<KindExpr>>),
    Var(String),                          // 新しく足す
}

// src/typesys.rs
/// 型のスキーム。量化した型の変数のカインドを足す。
pub struct Scheme {
    pub constraints: Vec<ClassConstraint>,
    pub var_kinds: BTreeMap<String, Kind>, // 新しく足す。ty の自由な型の変数のカインド
    pub kind_vars: Vec<usize>,             // 新しく足す。汎化したカインドの推論変数（実装すること 3）
    pub ty: Ty,
}

/// カインドのスキーム。vars は量化したカインドの変数。
pub struct KindScheme {
    vars: Vec<usize>,
    kind: Kind,
}

struct DataInfo {
    kind: KindScheme,                     // Kind から変える
    params: Vec<(String, Kind)>,          // Kind の中に量化した変数が現れる
    nonneg_indices: BTreeSet<usize>,
}

struct ClassInfo {
    supers: Vec<ClassConstraint>,
    params: Vec<(String, Kind)>,
    kind_vars: Vec<usize>,                // 新しく足す
    methods: BTreeMap<String, Ty>,
    defaults: BTreeSet<String>,
}

pub enum Ty {
    // 推論変数とスコーレムにカインドを持たせる（ADR 0076 のレベルと合わせる）
    Meta { id: usize, level: usize, kind: Kind },
    Skolem { id: usize, name: String, level: usize, origin: SkolemOrigin, kind: Kind },
    // ADR 0076 の Lam のパラメータにカインドを持たせる
    Lam { params: Vec<(String, Kind)>, body: Box<Ty> },
}
```

## 不変条件

- I1: 強連結成分の推論の後に残ったカインドの変数は、`*` に倒されず一般化される。
- I2: カインドが多相な型構築子は、一つのシグネチャの中で、違うカインドの引数に使える。
- I3: カインドの変数の注釈 `(t :: k)` は、宣言の中では剛体であり、宣言の外からは量化したカインドの変数として見える。
- I4: 推論変数を、カインドの単一化できない型に解く単一化は `E02110` になる。
- I5: カインドが多相なクラスのインスタンスの頭は、クラスのカインドを具体化したカインドで検査され、違うカインドの頭を並べて置ける。
- I6: 強連結成分の中の宣言どうしの使用は単相であり、成分の中で一つの宣言を二つのカインドで使うと `E02110` になる。
- I7: GADT の構築子が、カインドが多相なパラメータを違うカインドに決めると `E02110` になる。
- I8: `effect` のパラメータのカインドは、注釈が無ければ今と同じく `*` になる。
- I9: この ADR の前に型検査を通ったプログラムは、この ADR の後も型検査を通り、最上位の束縛の型も変わらない。比べるのは型の式であり、宣言のカインドは比べない。
- I10: シグネチャの無い局所束縛の汎化は、型に残ったカインドの推論変数もあわせて一般化する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `data Proxy t = Proxy` | `Proxy :: forall k. k -> *` | I1 |
| `data Unit2 = Unit2`（パラメータが 0 個） | `Unit2 :: *` | I1 |
| `f :: Proxy Int -> Proxy Maybe -> Int` | 通る | I2 |
| `data Proxy (t :: k) = Proxy` のもとで `Proxy (Either Int)` | 通る | I3 |
| `data App (f :: k -> *) (a :: k) = App (f a)` のもとで `App Proxy Maybe` | 通る | I3 |
| `data App (f :: k -> *) (a :: k) = App (f a)` のもとで `App Maybe Maybe` | `E02110` | I3 |
| `data T (a :: k) where { TI :: T Int }` | `E02110` | I3 |
| `q :: Proxy a -> a -> Int` と `p :: Proxy Maybe` のもとで `q p` | `E02110` | I4 |
| `class C t` に `instance C Int` と `instance C Maybe` | 両方通る | I5 |
| `data R f = R (f Int) (R Maybe)`（成分の中で `f` を `* -> *` に使い、再帰でも `* -> *`） | 通る | I6 |
| `data S a = S (S Int) (S Maybe)` | `E02110` | I6 |
| `data T a where { TI :: T Int; TM :: T Maybe }` | `E02110` | I7 |
| `effect E a { op :: Unit -> Unit }`（操作の型に `a` が現れない） | `a :: *` | I8 |
| 今の `tests/` と `stdlib/` の `.emet` のうち、この ADR の前に型検査を通るもの | 通り、最上位の束縛の型が変わらない | I9 |
| `data Proxy t = Proxy` のもとで、`where` の `h x = Proxy` を `Proxy Int` と `Proxy Maybe` の両方に使う | 通る | I10 |

## 受けいれ条件

- A1: `cargo test` が、今あるテストと、この ADR のテストを含めて通る。
- A2: カインドが多相な型（表の I2 と I5 の行）を使うプログラムを、直接評価器と mCore から Wasm への経路の両方で動かし、同じ結果を返す。
- A3: 仕様書の型システムの節と README が、カインドの変数の構文とカインドの一般化を書いている。
- A4: `docs/budgets.md` の LSP の予算を、`bin/budget-check` が超えない。`docs/budgets.md` に型検査の予算は無いので、型検査の時間は予算の対象にしない。

## テスト設計

テストは、I4 のほかを `tests/adr0078.rs` に置く。
I4 は推論変数の解き方を直接見るので、`src/typesys.rs` の単体テストにも置く。
テストの名前は、不変条件を `adr0078_i<番号>_<内容>`、受けいれ条件を `adr0078_a<番号>_<内容>` とする。
推論したカインドは、型検査の成果物の `DataInfo` と `ClassInfo` から読む。

- `adr0078_i1_generalizes_unsolved_kinds`：表の I1 の 2 行。
- `adr0078_i2_instantiates_kind_schemes_per_use`：表の I2 の行。
- `adr0078_i3_kind_variable_annotations`：表の I3 の 4 行。
- `adr0078_i4_checks_meta_kinds`：表の I4 の行と、単体テストで `?a`（カインド `*`）を `Maybe` に解こうとして失敗すること。
- `adr0078_i5_instances_at_different_kinds`、`adr0078_i7_gadt_kinds_stay_monomorphic`、`adr0078_i8_effect_parameters_default_to_star`：それぞれ表の行。
- `adr0078_i6_monomorphic_within_components`：表の I6 の 2 行。
- `adr0078_i9_accepted_programs_are_unchanged`：`tests/` と `stdlib/` の `.emet` を型検査し、この ADR の前の版で通ったものについて、最上位の束縛の型を前の版の結果と比べる。前の版の結果は、実装の最初のコミットで固定ファイルとして記録する。[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の I15 のテストと同じ比べ方にし、0076 を先に実装した後の版を前の版とする。
- `adr0078_i10_generalizes_local_kinds`：表の I10 の行。
- `adr0078_a2_kind_polymorphic_programs_agree_across_backends`：A2 のプログラムを直接評価器と Wasm で動かし、結果を比べる。
- A3 は手で確かめ、A4 は `bin/budget-check` で確かめる。

テストは実装より先に書き、失敗することを確かめてから実装する。

## トレードオフ

### 得るもの

`Proxy` のような、どのカインドの型でも引数に取れる型構築子を書ける。
型クラスを、カインドごとに分けずに一つで書ける。
今は `*` に倒していたパラメータが多相になるので、受け付けるプログラムが増える。
受け付けていたプログラムは変わらないと見込むが、次の小節のとおり確かめてはいない。

### 失うもの、費用

推論変数にカインドを持たせ、推論変数を解くたびにカインドを求める。
型の推論とカインドの推論が一つの `KindChecker` を共有するように変わり、型検査器の二つの段が今より結びつく。
推論変数を解くたびにカインドを求めるので、型検査の時間が延びうる（未計測）。
`DataInfo` と `ClassInfo` のカインドをスキームに変えるので、カインドを読む箇所をすべて直す。

カインドの多相な再帰は扱わない。
成分の中で一つの宣言を二つのカインドで使う型（表の `S`）は、今と同じく書けない。
これを書けるようにするには、宣言のカインドの注釈が要るが、この ADR では足さない。

推論変数のカインドの検査は、今通るプログラムを拒否しうる。
今は推論変数をカインドの違う型に解くことは起きないと見込んでいるが（調査した事項）、確かめてはいない。
そのようなプログラムがあれば、I9 のテストで見つかる。
見つかったときは実装を止め、拒否を受け入れるか、検査を弱めるかを、この ADR を直す後続の ADR で決める。

推論変数にカインドを持たせる代わりに、型構築子の出現ごとにカインドの引数を記録する案（GHC の内部言語の形）もある。
この案では `q p` の例を、`Proxy` に記録したカインドの引数の違いで拒否できる。
ただし、型構築子の出現をすべて変えるので、推論変数だけを変えるこの ADR の案より、直す箇所が広いと見込む（見積もりであり、数えていない）。

診断の文面が変わる。
今 `*` と表示していたカインドが、一般化した後は `k` と表示される場合がある。

### 推論の決定可能性

宣言の先頭で量化するカインド多相は、カインドの段の Hindley-Milner 型推論であり、カインドどうしのカインドを持たないので、推論は止まり、最も一般的なカインドを持つと見込む。
この見込みを、この ADR では証明していない（未確認）。
型の内側のカインドの量化や `Type :: Type` を入れると、この性質は保てなくなるので、実装しないことに入れた。

### 既存の ADR との関わり

- [ADR 0003](0003-type-system-hkt-dependent-refinements.md) の実装すること 2 は、カインド体系を `*`、矢印、値種別で決めた。この ADR は、そこにカインドの変数とカインドのスキームを足す。採択するときは、[ADR 0003](0003-type-system-hkt-dependent-refinements.md) の「実装すること」2 を、この ADR が補う（supplement）と記録する。
- [ADR 0076](0076-add-rank-n-types-and-type-operators.md) は、カインド多相を実装しないことに入れ、実装すること 7 で決まらないカインドを `*` に倒すと決めている。この ADR は、カインド多相のうち宣言の先頭で量化するものだけを決め、`*` に倒す既定を一般化に変える。[ADR 0076](0076-add-rank-n-types-and-type-operators.md) が採択されたら、採択するときに、[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の実装すること 7 と、「実装しないこと」のカインド多相の項目を、この ADR が補う（supplement）と記録する。
- この ADR は、[ADR 0076](0076-add-rank-n-types-and-type-operators.md) で双方向の型検査をどう実装するかに依存しない。カインドの推論は宣言とシグネチャの単位で行い、式の検査の方向を使わないからである。
- [ADR 0077](0077-row-kind-and-row-parameterized-types.md) との関わりは、実装すること 7 のとおりである。

## 参考文献

- [Yorgey ほか 2012] B. A. Yorgey, S. Weirich, J. Cretin, S. Peyton Jones, D. Vytiniotis, J. P. Magalhães. Giving Haskell a Promotion. TLDI 2012, 53–66. https://www.microsoft.com/en-us/research/publication/giving-haskell-a-promotion 。要旨と書誌を確かめた。本文の推論の規則は確かめていない。
- [GHC PolyKinds] GHC User's Guide, Kind polymorphism. https://haskell.org/ghc/docs/latest/html/users_guide/exts/poly_kinds.html 。注釈の無い宣言の再帰が単相になることと、CUSK と standalone kind signature の扱いは、検索の結果の抜粋で確かめた。
