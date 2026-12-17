# ADR 0091: Haskell 標準ライブラリ互換の拡充と Emet 型システムへの最適化

Status: accepted-pending

## 文脈

`emet` の標準ライブラリは、[ADR 0007](0007-standard-library-and-independent-runtime.md)、[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md)、および [ADR 0043](0043-expand-prelude-from-haskell-and-std.md) によって `Prelude` を整えたうえで、[ADR 0044](0044-typeclassopedia-hierarchy.md) の Typeclassopedia 階層、[ADR 0045](0045-bytestring-and-text-types.md) の `ByteString` と `Text`、および [ADR 0085](0085-containers-arrays-and-effectful-mutable-collections.md) のコンテナ、不変配列、可変配列、`Vec`、および `Fin` を備えている。
しかし、Haskell の `base` パッケージと比べると、実務的なプログラムで頻出するリスト操作、非空リスト操作、文字判定、標準エフェクト、および高階組み合わせ関数がまだ不足している。

一方で、`emet` はすでに [ADR 0076](0076-add-rank-n-types-and-type-operators.md) のランク N 型、[ADR 0077](0077-row-kind-and-row-parameterized-types.md) と [ADR 0088](0088-evidence-passing-effects-and-perceus-reuse.md) の開放エフェクト行 `<|e>` による代数的エフェクト、[ADR 0086](0086-row-polymorphic-records-and-deriving-via.md) の行多相レコードと `DerivingVia`、および [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md) の数量型理論（QTT）および依存パターン照合を備えている。
そのため、Haskell `base` の API をそのまま移植するのではなく、モナド変換子や部分関数を排除し、`emet` の強力な型とエフェクトの仕組みへ最適化した設計で標準ライブラリを拡充する必要がある。

本 ADR は、`emet` の設計原則と反する機構を除いたうえで、標準代数的エフェクト群、エフェクト多相な組み合わせ関数、`List` と `NonEmpty` と `Vec` と `Fin` の欠落関数、基礎データ型モジュール群、および例外安全な資源ブラケット関数を標準ライブラリへ追加する仕様を定める。

## 調査した事項

現行 `proposal-adrs`（`3c3e048`）の `stdlib/` モジュール群、[src/stdlib.rs](../../src/stdlib.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/effects.rs](../../src/effects.rs)、[src/pattern.rs](../../src/pattern.rs)、[src/scope.rs](../../src/scope.rs)、および [grammar/Emet.hpeg](../../grammar/Emet.hpeg) を調査し、次の一次事実を確認した。

- **既存モジュールのエフェクト多相と欠落関数（[stdlib/](../../stdlib)、[src/stdlib.rs](../../src/stdlib.rs)）**：
  - [stdlib/List.emet](../../stdlib/List.emet) の `map`、[stdlib/Foldable.emet](../../stdlib/Foldable.emet) の `foldMap` と `mapM_`、[stdlib/Traversable.emet](../../stdlib/Traversable.emet) の `traverse`、および [stdlib/Applicative.emet](../../stdlib/Applicative.emet) の `liftA2` は開放エフェクト行 `<|e>` を持つ。
  - 対照的に、`Maybe.maybe`（[stdlib/Maybe.emet](../../stdlib/Maybe.emet) 3 行）、`Either.either`（[stdlib/Either.emet](../../stdlib/Either.emet) 3 行）、ならびに `Tuple.curry` と `Tuple.uncurry`（[stdlib/Tuple.emet](../../stdlib/Tuple.emet) 10-13 行）は `<|e>` を持たない純粋署名であり、`Functor`（`void`、`replace`）、`Applicative`（`when`、`unless`）、`Monad`（`join`、`bindFlip`、`kleisli`、`filterM`、`foldM`、`replicateM`、`forM`）、`Foldable`（`traverse_`、`for_`、`sequenceA_`）、および `Traversable`（`for`）の Haskell `base` 組み合わせ関数が未収録である。
  - [stdlib/List.emet](../../stdlib/List.emet)（1-198 行）には `partition`、`group`、`groupBy`、`inits`、`tails`、接頭辞と接尾辞と部分列の判定、`nubBy`、`delete` と `deleteBy`、`union` と `unionBy`、`intersect` と `intersectBy`、`insert` と `insertBy`、`sortOn`、添字探索群、`minimumBy`、`maximumBy`、`unfoldr`、`iterateN`、および `mapMaybe` が存在しない（[src/stdlib.rs](../../src/stdlib.rs) 1869-1874 行の `Traversable.mapMaybe` は `Maybe.map` の別名であり、`List.mapMaybe` は未実装である）。
  - [stdlib/NonEmpty.emet](../../stdlib/NonEmpty.emet)（1-14 行）には `fromList`、`toList`、`head`、および `tail` の 4 関数のみがあり、[stdlib/Vec.emet](../../stdlib/Vec.emet)（1-20 行）と [stdlib/Fin.emet](../../stdlib/Fin.emet)（1-8 行）には `map`、`reverse`、`init`、`last`、`zip`、`foldl`、`foldr`、`snoc`、`replicate`、および安全な整数添字引きが欠けている。
  - [stdlib/Char.emet](../../stdlib/Char.emet)（1-19 行）には 16 進および 8 進と制御文字と印字可能文字の判定ならびに数値相互変換が無く、[stdlib/Ord.emet](../../stdlib/Ord.emet)（1-13 行）には `comparing` と `Down` が無く、[stdlib/Read.emet](../../stdlib/Read.emet)（1-6 行）には `readMaybe` の明示名が無い。
- **エフェクト登録、0 コンストラクタ型、および QTT 検査の範囲（[src/typesys.rs](../../src/typesys.rs)、[src/effects.rs](../../src/effects.rs)、[src/pattern.rs](../../src/pattern.rs)、[src/scope.rs](../../src/scope.rs)、[grammar/Emet.hpeg](../../grammar/Emet.hpeg)）**：
  - [src/typesys.rs](../../src/typesys.rs)（2658-2718 行）の `BaseTypeEnv::register_builtin_host_effects` は `ST`、`Mut`、保護ホストエフェクト（`BUILTIN_HOST_OPS`）、および [src/effects.rs](../../src/effects.rs)（30-61 行）のテスト用組み込みエフェクト（`Fail`、`Rand`、`Trace`）のみをグローバル登録し、既存テストはユーザー側で局所 `effect State s` を定義している。
  - [src/typesys.rs](../../src/typesys.rs)（2510-2557 行）の `load_std_module_imports` と [src/scope.rs](../../src/scope.rs)（327 行）の `ExportedModuleSymbols::from_std_module` は `import std::*` の解決時に各標準モジュールの型と関数を取り込む構造になっており、`Effect`、`Bool`、および `Void` のモジュールは未登録である。
  - [grammar/Emet.hpeg](../../grammar/Emet.hpeg)（268 行、344-351 行、732-740 行）はコンストラクタを持たない `data Void` と空分岐の `case x of {}` を構文として受理する一方、関数定義の等式 `FunEq` には `=` または `with` の本体が必要である。
  - また、[src/typesys.rs](../../src/typesys.rs)（14452-14486 行）の `build_external_data_specs` はコンストラクタ一覧のみを走査し、[src/pattern.rs](../../src/pattern.rs)（86 行）は `ext.ctors.is_empty()` を飛ばすため、外部モジュールの 0 コンストラクタ型を `TypeDomain::Finite`（0 個）として渡すには双方の拡張が必要である。
  - [src/typesys.rs](../../src/typesys.rs)（970-975 行、15057-15113 行）の `Ty::Fun` は数量注釈を持たず、`check_qtt_group` はトップレベル `FunEq` の仮引数に対してのみ `0` と `1` と `ω` の使用回数を検査する。

## 実装すること

以下の新設モジュールと拡張関数はすべて `std::*` モジュールからの修飾または明示 `import` で公開し、[ADR 0043](0043-expand-prelude-from-haskell-and-std.md) と [ADR 0044](0044-typeclassopedia-hierarchy.md) の無修飾 `Prelude` `124` 関数および [ADR 0036](0036-golem-stdlib-list-and-string-functions.md) の非 `Prelude` 境界は維持する。

### 1. 標準代数的エフェクトモジュール `std::Effect`（`stdlib/Effect.emet`）

`mtl` に代わる標準の作用語彙として `stdlib/Effect.emet` を新設し、[src/stdlib.rs](../../src/stdlib.rs)（159-235 行）の `normalize_module_name` へ `"Control.Monad.Reader"`、`"Control.Monad.State"`、`"Control.Monad.Writer"`、および `"Control.Monad.Except"` から `"Effect"` への正規化を追加する。
また、既存テスト内の局所 `effect State s` 定義との重複診断 `E02104` を避けるため、これらは `BaseTypeEnv::register_builtin_host_effects` へ無条件登録せず、`import std::Effect`（または上記別名）時にのみ `load_std_module_imports` と `ExportedModuleSymbols::from_std_module` から取り込む。

- **`Reader r`**：`ask :: Unit -> r` を持つ `pub effect Reader r` と、ハンドラ `runReader :: r -> (Unit -> <Reader r | e> a) -> <|e> a`、`asks :: (r -> <|e> a) -> <Reader r | e> a`、および `local :: (r -> r) -> (Unit -> <Reader r | e> a) -> <Reader r | e> a` を提供する。
- **`State s`**：`get :: Unit -> s` と `put :: s -> Unit` を持つ `pub effect State s` と、ハンドラ `runState :: s -> (Unit -> <State s | e> a) -> <|e> (a, s)`、`evalState :: s -> (Unit -> <State s | e> a) -> <|e> a`、`execState :: s -> (Unit -> <State s | e> a) -> <|e> s`、`gets :: (s -> <|e> a) -> <State s | e> a`、および `modify :: (s -> s) -> <State s> Unit` を提供する。
- **`Writer w`**：`tell :: w -> Unit` を持つ `pub effect Writer w` と、ハンドラ `runWriter :: Monoid w => (Unit -> <Writer w | e> a) -> <|e> (a, w)`、`execWriter :: Monoid w => (Unit -> <Writer w | e> a) -> <|e> w`、および `listen :: Monoid w => (Unit -> <Writer w | e> a) -> <Writer w | e> (a, w)` を提供する。
- **`Except err`**：`throwError :: err -> a` を持つ `pub effect Except err` と、ハンドラ `runExcept :: (Unit -> <Except err | e> a) -> <|e> Either err a`、`catchError :: (Unit -> <Except err | e> a) -> (err -> <|e> a) -> <|e> a`、および `rethrowEither :: Either err a -> <Except err> a` を提供する。

### 2. エフェクト多相組み合わせ関数の拡充（`<|e>` 対応）

既存の基本データ型と型クラス組み合わせ関数を `<|e>` へ対応させ、効果を含む関数を純粋ラッパなしでそのまま組み合わせられるようにする。

- **`Maybe` と `Either` と `Tuple`**：
  - [stdlib/Maybe.emet](../../stdlib/Maybe.emet) の `maybe` を `b -> (a -> <|e> b) -> Maybe a -> <|e> b` へ拡張する。
  - [stdlib/Either.emet](../../stdlib/Either.emet) の `either` を `(a -> <|e> c) -> (b -> <|e> c) -> Either a b -> <|e> c` へ拡張する。
  - [stdlib/Tuple.emet](../../stdlib/Tuple.emet) の `curry` を `((a, b) -> <|e> c) -> a -> b -> <|e> c` に、`uncurry` を `(a -> b -> <|e> c) -> (a, b) -> <|e> c` に拡張する。
- **`Functor` と `Applicative` と `Monad`**：
  - [stdlib/Functor.emet](../../stdlib/Functor.emet) へ `void :: Functor f => f a -> f Unit` および `replace :: Functor f => a -> f b -> f a` を追加する（既存の `mapConst` も互換のため残す）。
  - [stdlib/Applicative.emet](../../stdlib/Applicative.emet) へ `when :: Applicative f => Bool -> f Unit -> f Unit` および `unless :: Applicative f => Bool -> f Unit -> f Unit` を追加し、既存の `liftA2` の `<|e>` 伝播を維持する。
  - [stdlib/Monad.emet](../../stdlib/Monad.emet) へ `join :: Monad m => m (m a) -> m a`、`bindFlip :: Monad m => (a -> <|e> m b) -> m a -> <|e> m b`、`kleisli :: Monad m => (a -> <|e> m b) -> (b -> <|e> m c) -> a -> <|e> m c`、`filterM :: Monad m => (a -> <|e> m Bool) -> List a -> <|e> m (List a)`、`foldM :: Monad m => (b -> a -> <|e> m b) -> b -> List a -> <|e> m b`、`replicateM :: Monad m => Int -> m a -> m (List a)`、および `forM :: (Traversable t, Monad m) => t a -> (a -> <|e> m b) -> <|e> m (t b)` を追加する（`Foldable.mapM_` の `<|e>` 伝播も維持する）。
- **`Foldable` と `Traversable`**：
  - [stdlib/Foldable.emet](../../stdlib/Foldable.emet) へ `traverse_ :: (Foldable t, Applicative f) => (a -> <|e> f b) -> t a -> <|e> f Unit`、`for_ :: (Foldable t, Applicative f) => t a -> (a -> <|e> f b) -> <|e> f Unit`、および `sequenceA_ :: (Foldable t, Applicative f) => t (f a) -> f Unit` を追加し、既存の `foldMap` の `<|e>` 伝播と整合させる。
  - [stdlib/Traversable.emet](../../stdlib/Traversable.emet) へ `for :: (Traversable t, Applicative f) => t a -> (a -> <|e> f b) -> <|e> f (t b)` を追加する。

### 3. `std::List` の全域関数拡充および `std::Ord` 補助

[stdlib/List.emet](../../stdlib/List.emet) へ次の `28` 個の全域関数を追加し、あわせて [stdlib/Ord.emet](../../stdlib/Ord.emet) へ比較補助を追加する。

- **分割とグループ化（`List`）**：`partition :: (a -> <|e> Bool) -> List a -> <|e> (List a, List a)`、`group :: Eq a => List a -> List (List a)`、および `groupBy :: (a -> a -> <|e> Bool) -> List a -> <|e> List (List a)` を追加する。
- **部分列と接頭辞判定（`List`）**：`inits :: List a -> List (List a)`、`tails :: List a -> List (List a)`、`isPrefixOf :: Eq a => List a -> List a -> Bool`、`isSuffixOf :: Eq a => List a -> List a -> Bool`、`isInfixOf :: Eq a => List a -> List a -> Bool`、および `stripPrefix :: Eq a => List a -> List a -> Maybe (List a)` を追加する。
- **集合的操作と整列挿入（`List`）**：`nubBy :: (a -> a -> <|e> Bool) -> List a -> <|e> List a`、`delete :: Eq a => a -> List a -> List a`、`deleteBy :: (a -> a -> <|e> Bool) -> a -> List a -> <|e> List a`、`union :: Eq a => List a -> List a -> List a`、`unionBy :: (a -> a -> <|e> Bool) -> List a -> List a -> <|e> List a`、`intersect :: Eq a => List a -> List a -> List a`、`intersectBy :: (a -> a -> <|e> Bool) -> List a -> List a -> <|e> List a`、`insert :: Ord a => a -> List a -> List a`、`insertBy :: (a -> a -> <|e> Ordering) -> a -> List a -> <|e> List a`、および `sortOn :: Ord b => (a -> <|e> b) -> List a -> <|e> List a` を追加する。
  なお、`sortOn` は Schwartzian 変換として各要素へ射影関数 `a -> <|e> b` をリスト先頭から順に 1 回ずつ適用してペア `(key, elem)` を作ったうえで比較ソートし、長さ `n` のリストに対する `<|e>` 作用の実行回数を `n` 回へ確定させる。
- **添字探索、極値、および有限展開（`List`）**：`findIndex :: (a -> <|e> Bool) -> List a -> <|e> Maybe Int`、`findIndices :: (a -> <|e> Bool) -> List a -> <|e> List Int`、`elemIndex :: Eq a => a -> List a -> Maybe Int`、`elemIndices :: Eq a => a -> List a -> List Int`、`minimumBy :: (a -> a -> <|e> Ordering) -> List a -> <|e> Maybe a`、`maximumBy :: (a -> a -> <|e> Ordering) -> List a -> <|e> Maybe a`、`unfoldr :: (b -> <|e> Maybe (a, b)) -> b -> <|e> List a`（評価器の `step_limit` 超過時は `E04100`）、`iterateN :: Int -> (a -> <|e> a) -> a -> <|e> List a`（`n <= 0` では `[]`）、および `mapMaybe :: (a -> <|e> Maybe b) -> List a -> <|e> List b` を追加する。
- **`Ord` 補助（[stdlib/Ord.emet](../../stdlib/Ord.emet)）**：`comparing :: Ord b => (a -> <|e> b) -> a -> a -> <|e> Ordering` および `Down a` ラッパ（`getDown :: Down a -> a`、逆順 `Ord` インスタンス、`Eq`、`Show`、`Functor` インスタンス付き）を追加する。

### 4. `std::NonEmpty` の全域関数拡充（[stdlib/NonEmpty.emet](../../stdlib/NonEmpty.emet)）

非空性を型で保証した全域操作として、`last :: NonEmpty a -> a`、`init :: NonEmpty a -> List a`、`length :: NonEmpty a -> Int`、`reverse :: NonEmpty a -> NonEmpty a`、`map :: (a -> <|e> b) -> NonEmpty a -> <|e> NonEmpty b`、`foldl1 :: (a -> a -> <|e> a) -> NonEmpty a -> <|e> a`、`foldr1 :: (a -> a -> <|e> a) -> NonEmpty a -> <|e> a`、`minimum :: Ord a => NonEmpty a -> a`、`maximum :: Ord a => NonEmpty a -> a`、`cons :: a -> NonEmpty a -> NonEmpty a`、`uncons :: NonEmpty a -> (a, Maybe (NonEmpty a))`、`append :: NonEmpty a -> NonEmpty a -> NonEmpty a`、`sort1 :: Ord a => NonEmpty a -> NonEmpty a`、および `group1 :: Eq a => NonEmpty a -> NonEmpty (NonEmpty a)` を追加する。

### 5. `std::Vec` および `std::Fin` の依存型関数拡充（[stdlib/Vec.emet](../../stdlib/Vec.emet)、[stdlib/Fin.emet](../../stdlib/Fin.emet)）

モジュール循環を避けるため依存自然数の単射表現 `SNat (n :: Int)` は依存元である [stdlib/Fin.emet](../../stdlib/Fin.emet) 側へ配置し、静的境界保証を備えた全域関数群を追加する。

- **`Fin` と `SNat` の拡充（[stdlib/Fin.emet](../../stdlib/Fin.emet)）**：`data SNat (n :: Int)`（`SZ :: SNat 0`、`SS :: SNat n -> SNat (n + 1)`）、`weaken :: Fin n -> Fin (n + 1)`、`absurd0 :: Fin 0 -> a`、および `fromIntBounded :: SNat n -> Int -> Maybe (Fin n)` を追加する。
- **`Vec` の依存長操作と安全添字（[stdlib/Vec.emet](../../stdlib/Vec.emet)）**：`map :: (a -> <|e> b) -> Vec n a -> <|e> Vec n b`、`reverse :: Vec n a -> Vec n a`、`init :: Vec (n + 1) a -> Vec n a`、`last :: Vec (n + 1) a -> a`、`zip :: Vec n a -> Vec n b -> Vec n (a, b)`、`foldl :: (b -> a -> <|e> b) -> b -> Vec n a -> <|e> b`、`foldr :: (a -> b -> <|e> b) -> b -> Vec n a -> <|e> b`、`snoc :: Vec n a -> a -> Vec (n + 1) a`、`replicate :: SNat n -> a -> Vec n a`、`withReplicate :: Int -> a -> (forall n. Vec n a -> <|e> r) -> <|e> Maybe r`、および既存の `Vec.index :: Vec n a -> Fin n -> a` に加えて動的 `Int` 添字向けの `safeIndex :: Vec n a -> Int -> Maybe a` を追加する。

### 6. 基礎モジュール拡充、例外安全資源ブラケット、およびコンパイラ基盤同期

残る `base` 基礎モジュール群の追加と、それらをスコープ解決、型検査、パターン網羅性検査、および実行基盤へ統合する変更を行う。

- **`std::Either`**：`partitionEithers :: List (Either a b) -> (List a, List b)`、`mapLeft :: (a -> <|e> c) -> Either a b -> <|e> Either c b`、ならびに既存の純粋 `fromLeft` と `fromRight` に加えて不一致側でのみ効果を発火させるエフェクト安全版 `fromLeftWith :: (b -> <|e> a) -> Either a b -> <|e> a` と `fromRightWith :: (a -> <|e> b) -> Either a b -> <|e> b` を追加する。
- **`std::Bool`（`stdlib/Bool.emet`）**：`bool :: a -> a -> Bool -> a` を定義して `not` とともに公開し、`normalize_module_name` へ `"Data.Bool"` から `"Bool"` への正規化を追加する。
- **`std::Char`（[stdlib/Char.emet](../../stdlib/Char.emet)）**：`isHexDigit :: Char -> Bool`、`isOctDigit :: Char -> Bool`、`isControl :: Char -> Bool`、`isPrint :: Char -> Bool`、`digitToInt :: Char -> Maybe Int`（範囲外文字で `Nothing`）、および `intToDigit :: Int -> Maybe Char`（`0` 以上 `15` 以下のみ `Just`、範囲外で `Nothing`）を追加する。
- **`std::Read`（[stdlib/Read.emet](../../stdlib/Read.emet)）**：既存の全域 `Read.read` の別名として `readMaybe :: Read a => String -> Maybe a` を追加する。
- **`std::Function`（[stdlib/Function.emet](../../stdlib/Function.emet)）**：`pipe :: a -> (a -> <|e> b) -> <|e> b`、`fix :: ((a -> b) -> a -> b) -> a -> b`（`step_limit` 超過時は `E04100`）、ならびに獲得と解放の対をエフェクト行と統合する `bracket :: (Unit -> <|e> r) -> (r -> <|e> Unit) -> (r -> <|e> a) -> <|e> a`、`bracketEither :: (Unit -> <|e> r) -> (r -> <|e> Unit) -> (r -> <|e> Either err a) -> <|e> Either err a`、および `<Except err>` 中断時も解放して再送出する `bracketExcept :: (Unit -> <|e> r) -> (r -> <|e> Unit) -> (r -> <Except err | e> a) -> <Except err | e> a` を追加する。
- **`std::Void`（`stdlib/Void.emet`）**：コンストラクタを持たない `pub data Void`、`absurd :: Void -> a`、および `vacuous :: Functor f => f Void -> f a` を定義し、`normalize_module_name` へ `"Data.Void"` から `"Void"` への正規化を追加する。
- **スコープ、型検査、およびパターン網羅性検査の基盤同期**：
  - [src/scope.rs](../../src/scope.rs) の `ExportedModuleSymbols::from_std_module` と [src/typesys.rs](../../src/typesys.rs) の `load_std_module_imports` へ、`Effect`、`Bool`、および `Void` の新設モジュール登録、新設型とコンストラクタ（`Down`、`SNat`、`SZ`、`SS`、`Void`）の登録、標準エフェクト（`Reader`、`State`、`Writer`、`Except`）の取り込み、および `Down` の `Eq`、`Ord`、`Show`、`Functor` インスタンス登録を追加する。
  - [src/typesys.rs](../../src/typesys.rs)（14452-14486 行）の `build_external_data_specs` と [src/pattern.rs](../../src/pattern.rs)（86 行、565-582 行）を更新し、外部モジュールの 0 コンストラクタ型 `Void` を `TypeDomain::Finite(Vec::new())` として `PatternEnv` へ渡して `case x of {}` および `absurd` パターン `()` を非網羅エラー無しで受理できるようにする。

## 実装しないこと

- **モナド変換子および `mtl` 階層（`Control.Monad.Trans.*`、`ReaderT`、`StateT`、`WriterT`、`ExceptT`、`ContT`、`MonadIO`、`MonadReader`、`MonadState`）**：`emet` では [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) と [ADR 0088](0088-evidence-passing-effects-and-perceus-reuse.md) に基づく代数的エフェクト（`Reader`、`State`、`Writer`、`Except`）と開放エフェクト行 `<|e>` で同じ表現力とより低い実行負荷を得られるため導入しない。
- **非安全機能、GHC 固有拡張、および実行時リフレクション（`System.IO.Unsafe`、`Unsafe.Coerce`、`Data.Coerce`、`GHC.Exts`、`GHC.Generics`、`Data.Typeable`、`Data.Dynamic`、`Type.Reflection`、`Foreign.*`）**：これらは純粋性とエフェクト安全性を壊し、プラグマ禁止方針（[ADR 0050](0050-disallow-compiler-pragmas.md)）および `emet` 独自の構造導出と `DerivingVia`（[ADR 0086](0086-row-polymorphic-records-and-deriving-via.md)）と重複または衝突するため導入しない。
- **部分関数および強制異常終了関数（`fromJust`、例外送出版の `Prelude.read`、境界外で落ちる `(!!)`、部分版の `head` と `tail` と `init` と `last` と `minimum` と `maximum`、`error`、`undefined`）**：代わりに `Maybe` または `Either` を返す全域関数、`NonEmpty`、`Vec (n + 1) a`、および `Fin n` による型レベル保証、または捕捉可能な `<Fail>` および `<Except err>` エフェクトを用いる。
- **高階関数型 `Ty::Fun` への QTT 多重度 `%1 ->` 拡張**：現行の `Ty::Fun` と `check_qtt_group` はトップレベル `FunEq` 引数のみを対象としているため、コールバック引数に `%1 ->` を要求する高階線形ブラケット（`withLinear` 等）の型検査器拡張は本 ADR に含めず別 ADR へ送る。

## 型とデータ構造

新設および拡張する中核のデータ型とシグネチャは次のとおりである。

```emet
-- stdlib/Effect.emet
pub effect Reader r {
  ask :: Unit -> r
}

pub effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

pub effect Writer w {
  tell :: w -> Unit
}

pub effect Except err {
  throwError :: err -> a
}

-- stdlib/Ord.emet
pub newtype Down a = Down a deriving (Eq, Show, Functor)
pub getDown :: Down a -> a
getDown (Down x) = x

instance Ord a => Ord (Down a) where {
  compare (Down x) (Down y) = compare y x
  ordering (Down x) (Down y) = ordering y x
  min (Down x) (Down y) = Down (max x y)
  max (Down x) (Down y) = Down (min x y)
}

-- stdlib/Fin.emet
pub data SNat (n :: Int) where {
  SZ :: SNat 0
  SS :: SNat n -> SNat (n + 1)
}
pub weaken :: Fin n -> Fin (n + 1)
pub absurd0 :: Fin 0 -> a
pub fromIntBounded :: SNat n -> Int -> Maybe (Fin n)

-- stdlib/Vec.emet
pub replicate :: SNat n -> a -> Vec n a
pub withReplicate :: Int -> a -> (forall n. Vec n a -> <|e> r) -> <|e> Maybe r
pub safeIndex :: Vec n a -> Int -> Maybe a

-- stdlib/Void.emet
pub data Void
pub absurd :: Void -> a
absurd x = case x of {}

-- stdlib/Function.emet (effect-safe resource brackets)
pub bracket :: (Unit -> <|e> r) -> (r -> <|e> Unit) -> (r -> <|e> a) -> <|e> a
pub bracketEither :: (Unit -> <|e> r) -> (r -> <|e> Unit) -> (r -> <|e> Either err a) -> <|e> Either err a
pub bracketExcept :: (Unit -> <|e> r) -> (r -> <|e> Unit) -> (r -> <Except err | e> a) -> <Except err | e> a
```

## 不変条件

- I1：`List`、`NonEmpty`、`Vec`、`Fin`、`Char`、`Read`、および `Void` の新設関数は空入力や境界外入力に対して例外や強制終了を起こさず、該当の全域結果（`Nothing`、`[]`、または静的に保証された型）を返す。
- I2：`Reader`、`State`、`Writer`、および `Except` のハンドラは捕捉したエフェクトを型行から除去しつつ外側の開放エフェクト行 `<|e>` を保存し、エフェクト多相化した組み合わせ関数群および Schwartzian 変換による `List.sortOn` はクロージャのエフェクト `<|e>` を計算順序どおりに伝播する。
- I3：`Vec` と `Fin` と `SNat` の長さや境界の不一致は型検査で拒否され、`bracket`、`bracketEither`、および `bracketExcept` は通常経路、失敗値 `Left` 経路、および `<Except err>` 中断経路のすべてで解放関数 `release` をちょうど 1 回実行する。
- I4：既存の無修飾 `Prelude` `124` 関数、[ADR 0036](0036-golem-stdlib-list-and-string-functions.md) の非 `Prelude` 契約、既存コード内の局所 `effect State` 定義、ならびに `wasm32-wasip1` ビルドと [docs/budgets.md](../budgets.md) の性能予算をすべて維持する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空リスト `[]` への `List.minimumBy`、`List.stripPrefix [1]`、`List.elemIndex 1`、`List.iterateN 0 inc 5`、`List.inits`、`List.tails` | 前者 3 つは `Nothing`、`iterateN 0` は `[]`、`inits []` と `tails []` は `[[]]` を返す | I1 |
| 単一要素 `NonEmpty 42 []` への `last`、`init`、`reverse`、`minimum`、`maximum`、`uncons`、`sort1`、`group1` と `Vec.Cons 42 Vec.Nil` への `init`、`last` | 例外なく各結果（`42`、`[]`、`(42, Nothing)`、`Vec.Nil` 等）を返す | I1, I3 |
| 範囲外入力 `Vec.safeIndex (Vec.Cons 10 Vec.Nil) 1`、`Vec.safeIndex Vec.Nil 0`、`Fin.fromIntBounded (Fin.SS Fin.SZ) (-1)`、`Fin.fromIntBounded (Fin.SS Fin.SZ) 1`、`Char.digitToInt 'g'`、`Char.intToDigit 16`、`Read.readMaybe "x" :: Maybe Int` | すべて `Nothing` を返し、`Char.digitToInt 'f'` は `Just 15` を返す | I1 |
| `Void.absurd` と `Fin.absurd0` による非居住値の消費（空 `case` 分岐および到達不能枝） | 非網羅エラー無しで型検査を通過し、単体では値構築不可の型安全性を保つ | I1, I3 |
| `<Reader Int, State Int>` 等を含む `Maybe.maybe`、`Either.either`、`Monad.foldM`、`Monad.filterM`、`Foldable.for_`、`List.sortOn`（長さ `3` で射影 `3` 回）、`Vec.map` | `<|e>` により内側エフェクトが伝播し、`runReader` と `runState` が捕捉して結果と最終状態を返す | I2 |
| `Vec.init Vec.Nil`、`Vec.zip (Vec.Cons 1 Vec.Nil) Vec.Nil`、および `Vec.index (Vec.Cons 1 Vec.Nil) (Fin.FS Fin.FZ)` の不整合添字 | すべて静的型エラーで拒否される | I3 |
| `bracket`、`bracketEither`（`Left` 返却）、および `bracketExcept`（`throwError` 中断）の資源獲得と解放 | 正常系と異常系いずれでも解放関数がちょうど 1 回だけ実行され、`bracketExcept` は解放後にエラーを再送出する | I3 |
| `tests/adr0043` と `tests/adr0036`、局所 `effect State` 定義、`wasm32-wasip1` staticlib ビルド、および `bin/budget-check` | 全テストとビルドが通過し、[docs/budgets.md](../budgets.md) の予算値を超過しない | I4 |

## 受けいれ条件

- A1：`stdlib/Effect.emet`、`stdlib/Bool.emet`、`stdlib/Void.emet`、ならびに既存 `stdlib/*.emet`、[src/stdlib.rs](../../src/stdlib.rs)、[src/scope.rs](../../src/scope.rs)、[src/typesys.rs](../../src/typesys.rs)（`load_std_module_imports` および `build_external_data_specs`）、[src/pattern.rs](../../src/pattern.rs)、[src/eval.rs](../../src/eval.rs)、および [src/compiler/mcore.rs](../../src/compiler/mcore.rs) の拡張が実装され、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、および `cargo build --target wasm32-wasip1 --lib --locked` が通過する。
- A2：先行作成する `tests/adr0091.rs`、既存の全単体および結合テスト、ならびに `bin/budget-check` がすべて通過する。
- A3：[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の標準ライブラリ節が同期し、`adr-guard`、リンク検査、および精読を通過する。

## テスト設計

- 実装前に `tests/adr0091.rs` を先行作成し、初期の未実装失敗を確かめてから各ファイルを実装する。
  - `adr0091_i1_total_list_nonempty_char_read_and_void_boundaries`（空リスト、単一要素 `NonEmpty`、範囲外 `Vec.safeIndex` と `Fin.fromIntBounded` と文字判定と `readMaybe`、および `Void.absurd` の空コンストラクタ網羅性を検証）
  - `adr0091_i2_standard_effects_and_effect_polymorphic_combinators`（`Reader`、`State`、`Writer`、`Except` の各ハンドラおよび `Maybe.maybe`、`Either.either`、`Tuple.curry`、`Monad.foldM`、`Foldable.for_`、`List.sortOn` の射影回数 `n`、および `Vec.map` の `<|e>` 伝播を検証）
  - `adr0091_i3_dependent_vec_fin_and_effectful_bracket_safety`（`Vec` と `Fin` と `SNat` の静的型拒否、および `bracket` と `bracketEither` と `bracketExcept` における 1 回解放保証を検証）
  - `adr0091_i4_a1_a3_compat_wasi_docs_and_budgets_preserved`（`Prelude` `124` 関数互換、局所 `effect State` 非干渉、`wasm32-wasip1` ビルド、`docs/specifications.md` と `README` 同期、および予算維持を検証）

## トレードオフ

- `std::Effect` のエフェクト群をグローバルな `BaseTypeEnv::effects` へ入れず `import std::Effect` 時にのみ公開するため利用箇所で `import` が必要になるが、既存テストやユーザーコードの局所 `effect State` 定義と衝突せずに標準エフェクトを提供できる。
- `List.sortBy` の既存比較子 `(a -> a -> Int)` を互換維持しつつ新規の `insertBy`、`minimumBy`、`maximumBy`、および `Ord.comparing` を `Ordering` ベースにしたため比較子形式が 2 通り並立するが、既存コードを壊さずに Haskell `base` 互換の型安全な比較子を拡充できる。
- 高階関数型の `%1 ->` 多重度検査を本 ADR から切り離して `bracket`、`bracketEither`、および `bracketExcept` を標準関数型として提供するため、コールバック内での資源再束縛までは静的禁止できない一方、既存の型検査器と代数的エフェクトだけで例外安全かつ後方互換な資源解放をただちに実現できる。

## 参考文献

- [ADR 0004: Koka 風 Algebraic Effect と開放行変数明示記法および未処理エフェクト検査](0004-algebraic-effects-and-open-row-syntax.md)
- [ADR 0007: Haskell 準拠の標準ライブラリと libc および OpenSSL 非依存のランタイム基盤](0007-standard-library-and-independent-runtime.md)
- [ADR 0031: 標準ライブラリの拡充および Golem 固有型の非予約化](0031-complete-stdlib-and-unreserve-golem-types.md)
- [ADR 0036: Golem 連携向け `List` および `String` 標準ライブラリ関数 11 種の完備](0036-golem-stdlib-list-and-string-functions.md)
- [ADR 0043: Haskell Prelude 準拠関数の追加および `std` からの無修飾再公開拡充](0043-expand-prelude-from-haskell-and-std.md)
- [ADR 0044: Typeclassopedia 準拠の標準型クラス階層および標準インスタンスの拡充](0044-typeclassopedia-hierarchy.md)
- [ADR 0045: 不変バイト列型 `ByteString` および packed Unicode テキスト型 `Text` の独立新規導入](0045-bytestring-and-text-types.md)
- [ADR 0050: コンパイラプラグマ構文の禁止と診断コード E01015 の定義](0050-disallow-compiler-pragmas.md)
- [ADR 0076: System Fω の型（ランク N の全称型と型演算子）を入れる](0076-add-rank-n-types-and-type-operators.md)
- [ADR 0077: 行のカインドと、行をパラメータに取る型](0077-row-kind-and-row-parameterized-types.md)
- [ADR 0085: `containers` 平衡木化、`Array` / `Ix`、エフェクトベース可変配列、依存型コレクションの拡充](0085-containers-arrays-and-effectful-mutable-collections.md)
- [ADR 0086: 行多相レコードと `DerivingVia` および構造的 `deriving` 機構の導入](0086-row-polymorphic-records-and-deriving-via.md)
- [ADR 0087: 数量型（QTT `0` / `1` / `ω`）と依存パターン照合拡張（`with` 抽象、`absurd`、`OrPatterns`）](0087-qtt-multiplicities-and-dependent-pattern-extensions.md)
- [ADR 0088: 代数的エフェクトの Evidence Passing 変換と Perceus 再利用最適化](0088-evidence-passing-effects-and-perceus-reuse.md)
- Haskell `base` Package Documentation (`Data.List`, `Data.List.NonEmpty`, `Data.Maybe`, `Data.Either`, `Data.Bool`, `Data.Char`, `Data.Ord`, `Data.Void`, `Control.Monad`, `Data.Foldable`, `Data.Traversable`)
