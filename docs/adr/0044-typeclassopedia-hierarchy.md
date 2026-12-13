# ADR 0044: Typeclassopedia 準拠の標準型クラス階層および標準インスタンスの拡充

Status: superseded-pending [{"part":"Contravariant と Profunctor の効果行、および Comonad の境界入力の期待値","by":["docs/adr/0052-pure-typeclass-adapter-callbacks.md"]},{"part":"多相関数を経由する標準型クラスの解決と評価","by":["docs/adr/0054-pass-standard-class-evidence.md"],"kind":"supplement"}]

## 文脈

[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md) および [ADR 0043](0043-expand-prelude-from-haskell-and-std.md) により、`emet` の標準ライブラリは 19 の標準型クラスと 124 個の無修飾 `Prelude` 関数を備える段階に達した。
このうちモナドおよび圏論系に連なる型クラスは `Semigroup`、`Monoid`、`Functor`、`Applicative`、`Monad`、`MonadFail`、`Foldable`、および `Traversable` の 8 種に限られている。

一方、Haskell で実務的かつ宣言的なプログラムを書く際には、[HaskellWiki Typeclassopedia](https://wiki.haskell.org/Typeclassopedia) の全体図が示す `Alternative`、`MonadPlus`、`MonadFix`、`Contravariant`、`Bifunctor`、`Profunctor`、`Comonad`、`Semigroupoid`、`Category`、および `Arrow` 階層（`Arrow`、`ArrowZero`、`ArrowPlus`、`ArrowChoice`、`ArrowApply`、`ArrowLoop`）が標準的な語彙となる。
本 ADR は、現行言語の正格評価モデルと `lazy` 明示遅延、代数的エフェクト行（[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)）、および既定の識別子構文と整合する形で、Typeclassopedia の欠落型クラス階層と標準インスタンスを標準ライブラリおよび型検査評価基盤へ組み込む仕様を定める。

## 調査した事項

現行 `main`（`617b74a`）を調査し、次の設計上の制約と土台を確認した。

- **既定の 19 型クラスと高階カインド推論（[src/typesys.rs](../../src/typesys.rs)、[src/syntax.rs](../../src/syntax.rs)）**：
  - `BaseTypeEnv::build`（[src/typesys.rs](../../src/typesys.rs) 1734-1925, 2202-2239 行）は `Functor`、`Applicative`、`Monad`、`MonadFail`、`Foldable`、および `Traversable` の `* -> *` 型クラスおよび標準インスタンスを保持している。
  - ユーザー `class` 宣言および `data` 宣言のカインド推論（[src/typesys.rs](../../src/typesys.rs) 2488-2540, 7180-7235, 7462-7570 行）は `* -> * -> *` を含む高階カインドとネストした型適用（例：`a (a b c, b) c`）をすでに推論できる。
- **`(,)` および `(->)` に対する型と実行時の橋渡し欠如（[src/syntax.rs](../../src/syntax.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/eval.rs](../../src/eval.rs)、[src/compiler/mcore.rs](../../src/compiler/mcore.rs)）**：
  - `try_parse_type_atom`（[src/syntax.rs](../../src/syntax.rs) 3727-3758 行）は演算子アトム `(->)` と `(,)` を構文として持たず、`decompose_app`（[src/typesys.rs](../../src/typesys.rs) 713-720 行）は `Ty::App`、`Ty::List`、および `Ty::Maybe` のみを分解する。
  - 一方で [src/typesys.rs](../../src/typesys.rs) 706 行、[src/pattern.rs](../../src/pattern.rs) 668 行、および [src/compiler/mcore.rs](../../src/compiler/mcore.rs) 1199 行はすでに 2 要素タプルを内部名 `__Tuple2` として統一しており、`BaseTypeEnv::types` へ `* -> * -> *` の内部コンストラクタを補えば一貫する。
  - 評価器の `runtime_val_type_name`（[src/eval.rs](../../src/eval.rs) 11661 行）は `RuntimeVal::Tuple` と関数系値（`PartialFn` 等）に対して `None` を返し、`type_expr_head_name`（[src/eval.rs](../../src/eval.rs) 2424 行）もタプルを一括 `"Tuple"` として関数型を扱っていない。
- **名前空間、スコープ解決、および遅延結節（[src/scope.rs](../../src/scope.rs)、[src/lsp.rs](../../src/lsp.rs)、[src/eval.rs](../../src/eval.rs)、[src/stdlib.rs](../../src/stdlib.rs)）**：
  - Emet は任意の記号列メソッド名を採らず、`TokKind::Lower`（[src/syntax.rs](../../src/syntax.rs) 939 行）をメソッド名とする。`Function.id` および `Function.compose` との衝突を避けるため、`Category` と `Semigroupoid` は明示名（`cid`, `comp`）を必要とする。
  - 組み込みクラス集合は [src/scope.rs](../../src/scope.rs)（336-348, 800-824 行）および [src/lsp.rs](../../src/lsp.rs)（4207-4224, 5820-5843 行）に列挙されており、新設クラスも同じ箇所で可視化する必要がある。
  - 評価器の `Thunk` セルおよび循環検出 `E04102`（[src/eval.rs](../../src/eval.rs) 3819-3865 行）により、`ThunkState::Busy` セルを先行作成して結果の確定値またはクロージャを書き戻す手法で正格計算内の非正格再帰結節（`mfix`, `loopA`）を表現できる。
- **Golem 境界との独立性（[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md)、[tests/adr0036.rs](../../tests/adr0036.rs)）**：
  - 新設クラス名と補助データ型名（`Identity`, `Predicate`, `Comparison`, `Equivalence`, `Op`, `Kleisli`）は `src/`、`stdlib/`、および `Golem` 固有語（`Inline`, `Block` 等）のいずれとも衝突しない。

## 実装すること

### 1. `(,)` と `(->)` の高階型構築子橋渡し（`src/typesys.rs`, `src/eval.rs`, `src/compiler/mcore.rs`）

ユーザー向けの構文変更（`(->)` や `(,)` 単独アトムの追加）を行わずに、`Bifunctor`、`Comonad`、`Profunctor`、`Semigroupoid`、`Category`、`Arrow`、および `MonadFix` の組込インスタンスを型推論と実行で統一的に扱えるようにする。

- **型構築子登録と分解（[src/typesys.rs](../../src/typesys.rs)）**：
  - `BaseTypeEnv::types` に `* -> * -> *` の内部型名 `__Tuple2` および `__Fun` を登録する（既存の `__` 接頭辞によりユーザー定義型名と衝突しない）。
  - `decompose_app`（713-720 行）を拡張し、長さ 2 の `Ty::Tuple([a, b])` を `(App(__Tuple2, a), b)` に、純粋な関数型 `Ty::Fun { param, effect, ret, .. }`（`effect.is_pure()`）を `(App(__Fun, param), ret)` に分解する。
  - `unify_sub`（3869 行）および `unify_exact`（3966 行）で関数型と `Ty::App` 側が突合された場合、まず `effects` が空で末尾が未解決メタ変数である効果行を純粋行 `EffRow::pure()` へ束縛し、効果を持つ関数（例：`<File>`）は `effect_mismatch` として拒否する。
  - 型解決および `infer_app`（4789-4860 行）を拡張し、飽和した `App(App(__Fun, a), b)` と `App(App(__Tuple2, a), b)` をそれぞれ通常の `Ty::Fun` と `Ty::Tuple` に正規化し、`App` の先頭がメタ変数である値（例：解決前の `cid`）への関数適用も型推論できるようにする。
- **実行時型名と `mCore` 降下整合（[src/eval.rs](../../src/eval.rs), [src/compiler/mcore.rs](../../src/compiler/mcore.rs)）**：
  - `runtime_val_type_name`（[src/eval.rs](../../src/eval.rs) 11661 行）が 2 要素の `RuntimeVal::Tuple` に `Some("__Tuple2")` を、関数値（`PartialFn`、`BuiltinFn`、`PartialCtor`、`PartialClassMethod`、`Continuation`）に `Some("__Fun")` を返すようにする。
  - `type_expr_head_name`（[src/eval.rs](../../src/eval.rs) 2415 行および [src/compiler/mcore.rs](../../src/compiler/mcore.rs) 1193 行）が 2 要素タプルに `__Tuple2`、関数型に `__Fun` を返すように揃える。

### 2. Typeclassopedia 型クラス群の定義と標準インスタンス（`src/typesys.rs`, `src/eval.rs`, `src/stdlib.rs`, `stdlib/*.emet`）

Typeclassopedia の階層に基づき、次の 15 型クラスを `BaseTypeEnv::build`（[src/typesys.rs](../../src/typesys.rs)）、評価器ディスパッチ（[src/eval.rs](../../src/eval.rs) 793-805, 6051 行以降）、および埋め込み `.emet` モジュールへ追加する。既存 19 クラスとの合算で標準型クラスは計 34 となる。

| 型クラス | スーパークラス | カインドとメソッド | 標準インスタンス | 既定モジュール |
| --- | --- | --- | --- | --- |
| `Alternative` | `Applicative f` | `empty :: f a`, `alt :: f a -> f a -> f a` | `Maybe`, `List` | `Alternative`, `Control.Applicative` |
| `MonadPlus` | `Alternative m, Monad m` | `mzero :: m a`, `mplus :: m a -> m a -> m a` | `Maybe`, `List` | `MonadPlus`, `Control.Monad` |
| `MonadFix` | `Monad m` | `mfix :: (a -> m a) -> m a` | `Maybe`, `Either e`, `List`, `__Fun r`, `Identity` | `MonadFix`, `Control.Monad.Fix` |
| `Contravariant` | なし | `* -> *`, `contramap` | `Predicate`, `Comparison`, `Equivalence`, `Op r` | `Contravariant`, `Data.Functor.Contravariant` |
| `Bifunctor` | なし | `* -> * -> *`, `bimap`, `first`, `second` | `Either`, `__Tuple2` | `Bifunctor`, `Data.Bifunctor` |
| `Profunctor` | なし | `* -> * -> *`, `dimap`, `lmap`, `rmap` | `__Fun` | `Profunctor`, `Data.Profunctor` |
| `Comonad` | `Functor w` | `* -> *`, `extract`, `duplicate`, `extend` | `NonEmpty`, `__Tuple2 e`, `Identity` | `Comonad`, `Control.Comonad` |
| `Semigroupoid` | なし | `comp :: k b c -> k a b -> k a c` | `__Fun`, `Op`, `Monad m => Kleisli m` | `Semigroupoid`, `Data.Semigroupoid` |
| `Category` | `Semigroupoid k` | `cid :: k a a` | `__Fun`, `Op`, `Monad m => Kleisli m` | `Category`, `Control.Category` |
| `Arrow` | `Category a` | `arr`, `firstA`, `secondA`, `splitA`, `fanout` | `__Fun`, `Monad m => Kleisli m` | `Arrow`, `Control.Arrow` |
| `ArrowZero` | `Arrow a` | `zeroArrow :: a b c` | `MonadPlus m => Kleisli m` | `Arrow`, `Control.Arrow` |
| `ArrowPlus` | `ArrowZero a` | `plusArrow :: a b c -> a b c -> a b c` | `MonadPlus m => Kleisli m` | `Arrow`, `Control.Arrow` |
| `ArrowChoice` | `Arrow a` | `leftA`, `rightA`, `splitChoice`, `fanin` | `__Fun`, `Monad m => Kleisli m` | `Arrow`, `Control.Arrow` |
| `ArrowApply` | `Arrow a` | `appA :: a (a b c, b) c` | `__Fun`, `Monad m => Kleisli m` | `Arrow`, `Control.Arrow` |
| `ArrowLoop` | `Arrow a` | `loopA :: a (b, d) (c, d) -> a b c` | `__Fun`, `MonadFix m => Kleisli m` | `Arrow`, `Control.Arrow` |

- **効果多相メソッド型シグネチャ**：
  - `Contravariant`: `contramap :: (a -> <|e> b) -> f b -> <|e> f a`
  - `Bifunctor`: `bimap :: (a -> <|e> b) -> (c -> <|e> d) -> p a c -> <|e> p b d`、`first :: (a -> <|e> b) -> p a c -> <|e> p b c`、`second :: (b -> <|e> c) -> p a b -> <|e> p a c`
  - `Profunctor`: `dimap :: (a -> <|e> b) -> (c -> <|e> d) -> p b c -> <|e> p a d`、`lmap :: (a -> <|e> b) -> p b c -> <|e> p a c`、`rmap :: (b -> <|e> c) -> p a b -> <|e> p a c`
  - `Comonad`: `extract :: w a -> a`、`duplicate :: w a -> w (w a)`、`extend :: (w a -> <|e> b) -> w a -> <|e> w b`

- **組み合わせ関数および具体ラッパ型**：
  - `Alternative`（および `Control.Applicative` 別名）へ `guard :: Alternative f => Bool -> f Unit`、`optional :: Alternative f => f a -> f (Maybe a)`、および `asum :: (Foldable t, Alternative f) => t (f a) -> f a` を追加する。
  - `MonadPlus` へ `msum :: (Foldable t, MonadPlus m) => t (m a) -> m a` を追加し、`Contravariant` へ `phantom :: (Functor f, Contravariant f) => f a -> f b` ならびに `Predicate a`、`Comparison a`、`Equivalence a`、`Op r a` の定義とアクセサ（`getPredicate` 等）を追加する。
  - `stdlib/Identity.emet`（`Data.Functor.Identity`）に `data Identity a = Identity a` と `runIdentity` を定義し、`Eq`、`Ord`、`Show`、`Functor`、`Applicative`、`Monad`、`Foldable`、`Traversable`、`Comonad`、および `MonadFix` の組込インスタンスを登録する。
  - `Arrow` モジュール（`Control.Arrow`）に `data Kleisli m a b = Kleisli (a -> m b)` と `runKleisli` を定義し、`Monad` / `MonadPlus` / `MonadFix` 制約付きのアローインスタンス一式（`Semigroupoid` から `ArrowLoop` まで）を提供する。
- **遅延結節評価（`mfix` と `loopA`）**：
  - `MonadFix.mfix` および `ArrowLoop.loopA` は `ThunkState::Busy` の共有セルを引数側（またはフィードバック要素）として渡し、外側の結果から取り出した確定値またはクロージャでセルを `ThunkState::Done` へ書き戻す。
  - 計算結果の構築前にセル自身が正格強制された場合は [src/eval.rs](../../src/eval.rs) 3829-3834 行と同じ `E04102` 循環評価エラーを返し、無限ループを防ぎつつ自己再帰関数生成を評価できる。
- **Prelude 非汚染方針および環境同期**：
  - 本 ADR で新設するメソッドと補助型はすべて対応する `std` モジュールおよび Haskell 階層別名モジュールからのみ公開し、`Prelude` の無修飾公開セットは [ADR 0043](0043-expand-prelude-from-haskell-and-std.md) の 124 関数を維持する。
  - [src/scope.rs](../../src/scope.rs)（336-355, 800-824 行）、[src/lsp.rs](../../src/lsp.rs)（4207-4224, 5820-5843 行）、[src/stdlib.rs](../../src/stdlib.rs)（`ALL_STD_MODULES`, `normalize_module_name`, `EMBEDDED_STD_MODULES`）、および [src/compiler/mcore.rs](../../src/compiler/mcore.rs) の組み込み型クラス降下を同期する。

## 実装しないこと

- 任意のユーザー定義記号列演算子（`<$>`、`<*>`、`>>=`、`<|>`、`<<<`、`>>>`、`***`、`&&&`、`+++`、`|||`）の中置構文追加。
- 正格評価下で無条件に無限リストを構築して発散する組み合わせ関数（`Alternative` の標準 `some` および `many`）の `Prelude` または無保護組み込み関数としての提供（遅延データが必要な場合は利用者が明示的 `lazy` を用いて記述する）。
- 型シノニムや任意多パラメータ型クラス全般の一般化拡張（既存単一/高階カインド制約機構の範囲内で 15 クラスと `__Fun`/`__Tuple2` 橋渡しを実装する）。

## 不変条件

- I1: 新設 15 型クラス（`Alternative`, `MonadPlus`, `MonadFix`, `Contravariant`, `Bifunctor`, `Profunctor`, `Comonad`, `Semigroupoid`, `Category`, `Arrow`, `ArrowZero`, `ArrowPlus`, `ArrowChoice`, `ArrowApply`, `ArrowLoop`）およびスーパークラス制約が `TypeEnv` で解決でき、既存の型推論とユーザー型クラス定義を壊さない。
- I2: `(,)` と純粋関数 `(->)` は構文を変えずにそれぞれ `__Tuple2` と `__Fun` として `Bifunctor`、`Comonad`、`Profunctor`、`Semigroupoid`、`Category`、`Arrow`、`ArrowChoice`、`ArrowApply`、`ArrowLoop`、および `MonadFix` 上で型検査および実行できる一方、効果付き関数を純粋アローへ渡す式は型検査で拒否される。
- I3: `Kleisli m`、`Identity a`、`NonEmpty a`、`Predicate a`、`Comparison a`、`Equivalence a`、および `Op r a` に対する多相型クラスメソッド呼び出しと `mfix` / `loopA` の遅延結節が評価器および `mCore` 降下で一致した結果を返し、正格自己循環は `E04102` として検出される。
- I4: [tests/adr0031.rs](../../tests/adr0031.rs) と [tests/adr0036.rs](../../tests/adr0036.rs) および [ADR 0043](0043-expand-prelude-from-haskell-and-std.md) で定めた既存の 124 無修飾 `Prelude` エクスポートと 19 既存型クラス挙動が維持される。
- I5: 組み込み標準ライブラリ拡張後も `wasm32-wasip1` 静的ライブラリビルドと [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算上限（LSP `<= 16` ms、PR CI `<= 300` s）を満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `alt Nothing (Just 7)`、`mplus [1] [2]`、`guard False :: Maybe Unit`、`optional Nothing :: Maybe (Maybe Int)` | `Just 7`、`[1, 2]`、`Nothing`、`Just Nothing` を返す | I1 |
| `bimap inc show (1, 2)`、`extract (duplicate (NonEmpty 10 [20]))`、`dimap String.length show inc "ab"` | `(2, "2")`、`10`、`"3"` を返す | I2 |
| `comp negate length` と `cid 42`、および `<File>` 効果を持つ関数を `comp` へ渡す入力 | 純粋関数合成と `42` は成功し、効果付き関数は `effect_mismatch` で型エラーとなる | I2 |
| `arr inc`、`splitA inc dec (1, 5)`、`fanin show (const "ok") (Left 3)`、`loopA` による再帰結節、`Kleisli Just` の `leftA` | `(2, 4)`、`"3"`、`Just (Left ...)`、正当な固定点値を返す | I3 |
| `where` 定義の遅延自己再帰 `mfix factStep` へ `5` を適用、および正格自己参照 `mfix strictCycle` | 前者は `Just 120` を返し、後者は循環評価 `E04102` を返す | I3 |
| `Prelude` のみを取り込むファイルで `first = 1` や `loop = 2` をローカル定義、および `tests/adr0043` 全実行 | 局所変数名と衝突せず、`Prelude` 無修飾集合と既存テストがすべて通る | I4 |
| 全モジュール追加後の `wasm32-wasip1` staticlib ビルドと `scripts/ci/validate-budgets.sh` | 警告 0 でビルド成功し全予算値以下を維持する | I5 |

## 受けいれ条件

- A1: 15 の Typeclassopedia 型クラスと補助データ型（`Identity`, `Predicate`, `Comparison`, `Equivalence`, `Op`, `Kleisli`）が `BaseTypeEnv`、`src/stdlib.rs`、`stdlib/*.emet`、`src/scope.rs`、`src/lsp.rs`、および `src/eval.rs` に実装され、単体および結合テストで動作する。
- A2: `(,)` と `(->)` の `__Tuple2` / `__Fun` 高階橋渡し、効果行の純粋検証、および `mfix` / `loopA` 遅延結節が評価器と `mCore` 降下の双方で整合し、新設テストと既存全テストが通過する。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が最新化され、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`wasm32-wasip1` staticlib ビルド、および予算検査が通過する。

## テスト設計

- TDD 手順に従い、`tests/adr0044.rs` へ次の 5 本のテストを先行追加し、実装前の失敗を確認したうえで実装する。
  - `ADR 0044 I1: Alternative と MonadPlus と Contravariant の標準インスタンスと組み合わせ関数が解決および評価できる`
  - `ADR 0044 I2: タプルと純粋関数の高階橋渡しが Bifunctor と Profunctor と Comonad と Category と Arrow で動作し効果付き関数を拒否する`
  - `ADR 0044 I3: Kleisli アロー階層と mfix および loopA の遅延結節が成功し正格循環で E04102 を返す`
  - `ADR 0044 I4: 新設型クラスメソッドが Prelude 124 関数と既存 stdlib テストおよび LSP 解決を壊さない`
  - `ADR 0044 A1: 埋め込み stdlib 階層別名モジュール群の解析と定義参照がすべて通過する`

## トレードオフ

- 記号中置演算子を導入せず小文字識別子名（`alt`, `comp`, `cid`, `firstA`, `loopA` 等）を採用するため Haskell 原典の見た目の演算子表記とは異なるが、既存の字句および構文解析器とフォーマッタを一切複雑化させずにすべての型クラスを表現できる。
- `(->)` は純粋関数行（`EffRow::pure()`）に対してのみ `Category` / `Arrow` / `Profunctor` インスタンスへ写像するため効果多相アローをそのまま汎化はできないが、`Kleisli` モナドまたは将来の明示効果インデックス型への拡張余地を安全に保てる。

## 参考文献

- [HaskellWiki Typeclassopedia](https://wiki.haskell.org/Typeclassopedia)
- [ADR 0003: 型システム、高階カインド、および依存精製型](0003-type-system-hkt-dependent-refinements.md)
- [ADR 0031: 標準ライブラリの拡充および Golem 固有型の非予約化](0031-complete-stdlib-and-unreserve-golem-types.md)
- [ADR 0043: Haskell Prelude 準拠関数の追加および `std` からの無修飾再公開拡充](0043-expand-prelude-from-haskell-and-std.md)
