# ADR 0085: `containers` 平衡木化、`Array` / `Ix`、エフェクトベース可変配列、依存型コレクションの拡充

Status: accepted-pending

## 文脈

現在の `emet` の標準コンテナライブラリは [stdlib/Map.emet](../../stdlib/Map.emet)（14 関数）および [stdlib/Set.emet](../../stdlib/Set.emet)（14 関数）の 2 モジュールにとどまり、評価器内部表現も `RuntimeVal::Data` 内のソート済み `List` として毎回の挿入と削除で全要素をコピーしている（[src/eval.rs](../../src/eval.rs) `pack_map_entries` / `pack_set_items`）。
また、`containers` パッケージの残る中核モジュール（`IntMap`, `IntSet`, `Sequence`, `Tree`, `Graph`）、添字付き不変配列 `Array`（`Ix`）、および状態付き可変配列 `STArray` / `MutArray` が存在しない。

一方、[ADR 0076](0076-add-rank-n-types-and-type-operators.md)（ランク N `forall`）、[ADR 0077](0077-row-kind-and-row-parameterized-types.md)（行カインド `Row`）、および [ADR 0078](0078-prenex-kind-polymorphism.md)（カインド多相）の実装完了により、Haskell 標準には無い依存精製型（`Vec (n :: Int) a`, `Fin (n :: Int)`）、型パラメータ付きエフェクト `ST s` に対するランク N 局所状態実行 `runST`、およびカインド多相 `Proxy (t :: k)` と型等値証拠を標準ライブラリとして記述できる基盤が整った。
本 ADR は `IO` モナドを持たない Emet の設計原則（[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)、[ADR 0007](0007-standard-library-and-independent-runtime.md)）に沿って、汎用コンテナ、不変配列、代数的エフェクトによる可変配列、および依存型コレクションを標準ライブラリへ拡充する仕様を定める。

## 調査した事項

現行 `main`（`29f0789`）を調査し、次の現状を確認した。

- **現行 `Map` / `Set` と欠落モジュール（[stdlib/Map.emet](../../stdlib/Map.emet)、[stdlib/Set.emet](../../stdlib/Set.emet)、[src/eval.rs](../../src/eval.rs)）**：
  - `Map` と `Set` は各 14 関数しかなく、`unionWith`, `intersection`/`difference`（`Map`）, `foldlWithKey`, `filter`, `adjust`, `alter`, `findWithDefault` 等が欠けている。
  - `IntMap`, `IntSet`, `Sequence`（`Seq`）, `Tree`, `Graph`, `Ix`, `Array`, `STArray`, `MutArray`, `Vec`, `Fin`, `Proxy`, `EqType` は未実装である。
- **中間表現と型システムの準備状況（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、[src/typesys.rs](../../src/typesys.rs)）**：
  - [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) 123-133 行にはすでに `RefNew`, `RefGet`, `RefSet`, `ArrayNew`, `ArrayLen`, `ArrayGet`, `ArraySet` プリミティブが定義されている。
  - [src/typesys.rs](../../src/typesys.rs) 7393-7455 行の `EffectInfo` は型パラメータ付きエフェクト（例：`effect ST s`）に対応しており、[ADR 0076](0076-add-rank-n-types-and-type-operators.md) の `forall s.` と組み合わせることで純粋局所可変計算 `runST` を型安全に表現できる。

## 実装すること

### 1. `Map` / `Set` の O(log n) 化と `containers` 拡充（`stdlib/`, `src/eval.rs`, `src/stdlib.rs`）

- **`Map` と `Set` の永続平衡木置換と API 完備**：
  - `Map` と `Set` の内部表現を永続平衡二分木（または評価器専用不変木ハンドル）へ置き換え、`lookup` / `insert` / `delete` / `member` を O(log n) 化する。
  - `Map` へ `unionWith`, `intersection`, `intersectionWith`, `difference`, `filter`, `filterWithKey`, `mapWithKey`, `foldlWithKey`, `foldrWithKey`, `adjust`, `update`, `alter`, `findWithDefault`, `lookupMin`, `lookupMax`, `mapMaybe` を追加し、`Set` へ `filter`, `map`, `foldl'`, `foldr`, `disjoint`, `isProperSubsetOf`, `unions`, `lookupMin`, `lookupMax` を追加する。
- **新規 `containers` モジュール群**：
  - `IntMap`（`Data.IntMap` / `Data.IntMap.Strict`）：`Int` 鍵向けの永続マップ（`empty`, `singleton`, `insert`, `lookup`, `delete`, `member`, `union`, `unionWith`, `intersection`, `difference`, `foldlWithKey`, `toList`, `fromList`）。
  - `IntSet`（`Data.IntSet`）：`Int` 集合向けの永続集合（`empty`, `singleton`, `insert`, `delete`, `member`, `union`, `intersection`, `difference`, `isSubsetOf`, `toList`, `fromList`）。
  - `Sequence`（`Data.Sequence`, `Seq a`）：2-3 フィンガーツリー相当の永続両端列（`empty`, `singleton`, `cons`, `snoc`, `append`, `length`, `null`, `viewl`, `viewr`, `index`（`Maybe` 全域）, `update`, `adjust`, `take`, `drop`, `splitAt`, `reverse`, `Functor` / `Applicative` / `Monad` / `Foldable` / `Traversable` / `Alternative` / `Semigroup` / `Monoid`）。
  - `Tree`（`Data.Tree`, `data Tree a = Node a (List (Tree a))`, `type Forest a = List (Tree a)`）：`rootLabel`, `subForest`, `flatten`, `levels`, `unfoldTree`, `unfoldForest`, `Functor` / `Applicative` / `Monad` / `Foldable` / `Traversable`。
  - `Graph`（`Data.Graph`）：隣接配列および `buildG`, `vertices`, `edges`, `topSort`, `scc`, `reachable`, `path`（全域計算）。

### 2. `Ix` と不変配列 `Array`（`stdlib/Ix.emet`, `stdlib/Array.emet`, `src/typesys.rs`, `src/eval.rs`）

- **`Ix` 型クラス（`Data.Ix`）**：
  - `class Ord a => Ix a where { range :: (a, a) -> List a; index :: (a, a) -> a -> Int; inRange :: (a, a) -> a -> Bool; rangeSize :: (a, a) -> Int }` を定義し、`Int`, `Nat`, `Char`, `Bool`, `Unit`, `(a, b)` の標準インスタンスを備える。
- **不変配列 `Array i e`（`Data.Array`）と密配列（`Data.Array.Dense`）**：
  - `Array i e` は連続 `Rc<[RuntimeVal]>` バックエンドと `(lo, hi)` 境界を保持し、`array :: Ix i => (i, i) -> List (i, e) -> Maybe (Array i e)`、`listArray :: Ix i => (i, i) -> List e -> Maybe (Array i e)`、`bounds :: Array i e -> (i, i)`、`at :: Ix i => Array i e -> i -> Maybe e`、`elems`、`indices`、`assocs`、`accumArray`、`ixmap` を全域提供し、`Eq`, `Ord`, `Show`, `Functor (Array i)`, `Foldable (Array i)`, `Traversable (Array i)` インスタンスを持つ。
  - 添字変換不要な 0 始まり O(1) 連続配列として `DenseArray a`（`fromList`, `toList`, `length`, `at :: DenseArray a -> Int -> Maybe a`, `slice`）も併設する。

### 3. 代数的エフェクトによる可変配列 `STArray` / `MutArray`（`IO` モナドなし）

Emet は `IO` モナドを持たないため、Haskell の `STArray` と `IOArray` を代数的エフェクトとして設計する。

- **局所状態エフェクト `ST s` と `STArray s i e`（`Control.Monad.ST`, `Data.Array.ST`）**：
  - `effect ST s`（型引数 `s` で領域を分離）と `STRef s a`、`STArray s i e` を定義し、`newSTArray :: Ix i => (i, i) -> e -> <ST s> (STArray s i e)`、`readSTArray :: Ix i => STArray s i e -> i -> <ST s> (Maybe e)`、`writeSTArray :: Ix i => STArray s i e -> i -> e -> <ST s> Bool`、`boundsSTArray`、`freeze`、`thaw` を提供する。
  - ランク N 型（[ADR 0076](0076-add-rank-n-types-and-type-operators.md)）と行カインド（[ADR 0077](0077-row-kind-and-row-parameterized-types.md)）を用いた `runST :: forall a (e :: Row). (forall s. Unit -> <ST s | e> a) -> <|e> a` を導入し、異なる `s` や外部への `STArray` 漏洩を型検査で静的に拒否する。
- **開いた可変領域エフェクト `Mut` と `MutArray`（`Data.Array.Mut`）**：
  - `IOArray` 相当の開いた可変配列と参照として `effect Mut`、`MutRef a`、`MutArray i e`（`newMutArray`, `readMutArray`, `writeMutArray`, `freezeMutArray`）とハンドラ補助 `runMut` を提供し、利用者がテストやホスト連携で任意にハンドルやモックを行えるようにする。
- **既存プリミティブとの接続**：
  - `mcore-ir` の `RefNew`/`RefGet`/`RefSet`/`ArrayNew`/`ArrayLen`/`ArrayGet`/`ArraySet` との降下接続を整備する。

### 4. 依存型とカインド多相向け標準データ型（`stdlib/Vec.emet`, `stdlib/Fin.emet`, `stdlib/Proxy.emet`, `stdlib/Type/Equality.emet`）

- **長さ指標付き配列 `Vec (n :: Int) a` と有限添字 `Fin (n :: Int)`**：
  - 精製と依存インデックスにより長さが型に表れる `Vec`（`Nil`, `Cons`, `head :: Vec (n + 1) a -> a`, `tail :: Vec (n + 1) a -> Vec n a`, `append`, `zipWith`, `index :: Vec n a -> Fin n -> a`, `toList`）と、`Fin`（`FZ`, `FS`, `toInt`, `fromInt`）を提供する。
- **カインド多相 `Proxy (t :: k)` と型等値証拠 `EqType`**：
  - [ADR 0078](0078-prenex-kind-polymorphism.md) のカインド多相を活用した `data Proxy (t :: k) = Proxy`（`Data.Proxy`）および `data EqType (a :: k) (b :: k) where { Refl :: EqType a a }`（`Data.Type.Equality`, `sym`, `trans`, `castWith`）を標準ライブラリへ収録する。

## 実装しないこと

- `IO` モナド型、`unsafePerformIO`、および `unsafeFreeze` / `unsafeThaw` のような無検査エイリアス操作の導入。
- 非全域添字アクセスでのプロセス強制異常終了（`Array.at`、`STArray`、`Sequence.index` 等はすべて `Maybe` または依存型 `Fin n` によって境界安全性を保つ）。

## 不変条件

- I1: `Map`、`Set`、`IntMap`、`IntSet`、`Sequence`、`Tree`、および `Graph` の標準操作が永続データ構造として破壊的干渉を起こさず、既存の `Map`/`Set` 14 関数と完全互換を保つ。
- I2: `Ix` と `Array i e` が境界 `(lo, hi)` 内外を正しく判定し、範囲外アクセスでは例外で落ちずに `Nothing` を返す。
- I3: `runST` により局所 `ST s` エフェクトが放電されて純粋結果または外側行 `<|e>` へ戻せる一方、`STRef`/`STArray` の `s` を `runST` の外へ漏らすプログラムはランク N 型検査で拒否される。
- I4: `Vec`、`Fin`、`Proxy`、`EqType` が [ADR 0076](0076-add-rank-n-types-and-type-operators.md)、[ADR 0078](0078-prenex-kind-polymorphism.md)、および [ADR 0084](0084-tasty-falsify-dependent-pbt-and-test-framework.md) の PBT と整合して型検査および評価できる。
- I5: 全モジュール追加後も `wasm32-wasip1` ビルドと [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算上限（LSP `<= 16` ms、PR CI `<= 300` s）を満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Map.insert` / `delete` 後の元 `Map` 参照と `Sequence.cons`/`snoc`/`splitAt` | 元の `Map` は不変のまま、`Sequence` の両端追加と分割が正しく動作する | I1 |
| `Array.array (1, 3) [(1, "a"), (2, "b"), (3, "c")]` への `at _ 2` と `at _ 4` | それぞれ `Just "b"` と `Nothing` を返す | I2 |
| `runST` 内で `STArray` へ書き込み後に `freeze` して取り出す式、および `STArray s` 自体を外へ返す式 | 前者は不変 `Array` を返し、後者は `s` のスコーレム脱出により型エラーとなる | I3 |
| `Vec.head (Cons 1 Nil)`、`Vec.index` への `Fin` 適用、`Proxy Maybe`、`EqType.castWith Refl` | すべて型検査を通り、`Vec.head Nil` は型エラーとなる | I4 |
| 全モジュール追加後の `wasm32-wasip1` staticlib ビルドと `scripts/ci/validate-budgets.sh` | 警告 0 で通過し全予算以下を維持する | I5 |

## 受けいれ条件

- A1: `Map`/`Set` の平衡木置換と新設 `containers` 5 モジュール、`Ix`/`Array`/`DenseArray`、`ST`/`STArray`/`MutArray`、`Vec`/`Fin`/`Proxy`/`EqType` が `stdlib/`、`src/stdlib.rs`、`src/typesys.rs`、`src/eval.rs`、`src/scope.rs`、`src/lsp.rs` に実装され、テストが通過する。
- A2: `runST` のスコーレム漏洩防止（`s` 脱出の静的拒否）と `mcore-ir` 降下整合がテストで確認されている。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が更新され、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`wasm32-wasip1` ビルド、および予算検査が通過する。

## テスト設計

- `tests/adr0085.rs` に次のテストを先行追加して実装する。
  - `adr0085_i1_persistent_containers_and_map_set_operations`
  - `adr0085_i2_ix_and_array_bounds_totality`
  - `adr0085_i3_st_array_runst_executes_and_rejects_escaped_region`
  - `adr0085_i4_vec_fin_proxy_and_eq_type_typecheck_and_eval`
  - `adr0085_a1_a3_mcore_wasi_docs_and_lsp_budget_preserved`

## トレードオフ

- `Array`、`STArray`、`MutArray` で範囲外アクセスを例外ではなく `Maybe` 返却および `Fin` 型による静的証明に分けたため、既存の Haskell `(!)` とは関数名が異なるが、純粋評価器とテストランナー双方で実行時クラッシュを起こさない全域性を保てる。
- `STArray` に `forall s.` と `Row` 行多相を同時に要求するため型署名はやや長くなるが、`IO` モナドを言語へ戻さずに局所可変配列を完全に安全化できる。

## 参考文献

- [調査報告: `tasty` と `falsify` および依存型前提テスト基盤の比較調査](../research/2026-12-16-tasty-falsify-dependent-pbt-and-test-libraries.md)
- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)、[ADR 0007](0007-standard-library-and-independent-runtime.md)、[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md)
- [ADR 0076](0076-add-rank-n-types-and-type-operators.md)、[ADR 0077](0077-row-kind-and-row-parameterized-types.md)、[ADR 0078](0078-prenex-kind-polymorphism.md)、[ADR 0084](0084-tasty-falsify-dependent-pbt-and-test-framework.md)
