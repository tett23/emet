# ADR 0043: Haskell Prelude 準拠関数の追加および `std` からの無修飾再公開拡充

Status: superseded [{"part":"結合テストの hover の応答時間の上限の確かめ","by":["docs/adr/0073-report-lsp-budget-overruns-without-failing-ci.md"],"kind":"replace"},{"part":"実装しないこと","by":["docs/adr/0146-add-float-and-double-types.md"],"kind":"replace","note":"exp などの数学関数を導入しない部分を置き換える。関数は Prelude には加えない"}]

## 文脈

`emet` の暗黙 `Prelude` は、[ADR 0007](0007-standard-library-and-independent-runtime.md) と [ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md) によって基本型、`19` 種の標準型クラス、および `87` 個の無修飾関数を備えている。
しかし Haskell の標準 `Prelude` と対比すると、次の二つの拡充余地が残っている。

第一に、`std::List`（`last`、`init`、`takeWhile`、`dropWhile`、`unzip`、`replicate`）、`std::String`（`lines`、`unlines`、`words`、`unwords`）、および `std::Function`（`apply`）には Haskell `Prelude` と同じ役割の基礎関数がすでに実装されているにもかかわらず、`prelude_unqualified: false` のままで無修飾では参照できない。
第二に、Haskell `Prelude` の基礎関数のうち、`emet` 固有の設計方針（浮動小数点数と `Floating` および `RealFloat` の非採用、`IO` モナドの非採用と代数的エフェクトへの分離、正格評価基調に伴う無限遅延リストの非採用、言語例外と部分関数の非採用、ならびに既存の `Monad.seq` と `select` 命名の維持）と衝突しない関数群がまだカタログに収録されていない。

本 ADR は、`std` 配下の該当 `11` 関数を `Prelude` へ移して無修飾利用可能にし、あわせて `emet` 固有の制約に抵触しない Haskell `Prelude` 準拠の `26` 関数を新規追加する仕様を定める。
なお、[ADR 0036](0036-golem-stdlib-list-and-string-functions.md) が Golem 互換として追加し `Prelude` 非混入を定めた `List.at`、`List.isEmpty`、`List.range`、および `String` の `7` 関数は、そのまま各モジュールに留める。

## 調査した事項

現行 `emet`（`b65b407`）の標準ライブラリカタログ、`.emet` ファイル群、型検査器、評価器、コンパイラ降下、および統合テストを調べ、次の一次事実を確かめた。

- **現行 `STD_EXPORTS` と `prelude_exports()` の仕組み（[src/stdlib.rs](../../src/stdlib.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/scope.rs](../../src/scope.rs)、[src/eval.rs](../../src/eval.rs)、[src/compiler/mcore.rs](../../src/compiler/mcore.rs)、[src/lsp.rs](../../src/lsp.rs)）**：
  - [src/stdlib.rs](../../src/stdlib.rs)（`278` 行以降）の `STD_EXPORTS` には `prelude_unqualified: true` のエントリが `87` 件存在し、[stdlib/Prelude.emet](../../stdlib/Prelude.emet) とともに暗黙の `Prelude` を構成している。
  - [src/typesys.rs](../../src/typesys.rs)（`1295-1305` 行）、[src/scope.rs](../../src/scope.rs)（`734` 行）、[src/eval.rs](../../src/eval.rs)（`1023, 1051` 行）、[src/compiler/mcore.rs](../../src/compiler/mcore.rs)（`673` 行）、および [src/lsp.rs](../../src/lsp.rs)（`2748, 4168, 5786` 行）はいずれも `crate::stdlib::prelude_exports()` を動的に走査するため、`STD_EXPORTS` への `prelude_unqualified: true` 追加が全サブシステムへ一貫して波及する。
- **すでに `std::*` 側で実装済みの `11` 関数（[src/stdlib.rs](../../src/stdlib.rs)、[stdlib/List.emet](../../stdlib/List.emet)、[stdlib/String.emet](../../stdlib/String.emet)、[stdlib/Function.emet](../../stdlib/Function.emet)、[src/eval.rs](../../src/eval.rs)）**：
  - `List.last`、`List.init`、`List.takeWhile`、`List.dropWhile`、`List.unzip`、`List.replicate`（[src/stdlib.rs](../../src/stdlib.rs) `1262-1425` 行、[stdlib/List.emet](../../stdlib/List.emet) `43-54, 81-88, 107-111, 157-159` 行）、`String.lines`、`String.unlines`、`String.words`、`String.unwords`（[src/stdlib.rs](../../src/stdlib.rs) `1730-1758` 行、[stdlib/String.emet](../../stdlib/String.emet) `11-18` 行）、および `Function.apply`（[src/stdlib.rs](../../src/stdlib.rs) `1650-1654` 行、[stdlib/Function.emet](../../stdlib/Function.emet) `16-17` 行）はすべて `prelude_unqualified: false` として定義され、評価器実装も存在する。
  - [tests/adr0036.rs](../../tests/adr0036.rs)（`460-516` 行）は、Golem 互換の `List.at`、`List.isEmpty`、`List.range`、および `String` 側 `7` 関数（`fromChar`, `fromInt`, `fromNat`, `fromRat`, `join`, `map`, `toNat`）が `prelude_exports()` に含まれないことを検証している。上記 `11` 関数はこれらと一切重複しない。
- **未収録候補と既存名前空間、評価器基盤（[src/eval.rs](../../src/eval.rs)、[stdlib/](../../stdlib)、[tests/](../../tests)）**：
  - 今回追加対象とする `26` 個の識別子名について `stdlib/` と `tests/` を検索したところ、既存テストとの名前衝突はなく、`lookup` についても [stdlib/Map.emet](../../stdlib/Map.emet)（`7` 行）が修飾呼び出し用の `Map.lookup` として持つだけで `Prelude` やトップレベルテストとは衝突しない。
  - [src/eval.rs](../../src/eval.rs) にはすでに `Integral.quot`/`rem`/`div`/`mod`（`9333-9364` 行）、`Real.toRational` と `Fractional.fromRational`（`9170-9180` 行）、`Enum.toEnum`/`fromEnum` と `enum_to_int`/`enum_from_int`（`9116-9122, 10314-10359` 行）、`Traversable.traverse`/`sequenceA` と `combine_traversable`（`7050-7132, 9881-9960` 行）、および `Monad.bind`/`seq`（`6920-6987` 行）の実行基盤が揃っている。

## 実装すること

### 1. 既存 `std::*` モジュールから `Prelude` への無修飾再公開（`11` 関数）

[src/stdlib.rs](../../src/stdlib.rs) の `STD_EXPORTS` へ、既存の正準関数を再公開する次の `11` 件の `Prelude` エントリ（`prelude_unqualified: true`）を追加し、あわせて [stdlib/Prelude.emet](../../stdlib/Prelude.emet) に `import std::String` を追加する（元の `std::List`、`std::String`、`std::Function` エントリの修飾参照も引き続き維持する）。

| 追加名 | 正準名 | シグネチャ | 引数数 |
| --- | --- | --- | --- |
| `last` | `List.last` | `List a -> Maybe a` | `1` |
| `init` | `List.init` | `List a -> Maybe (List a)` | `1` |
| `takeWhile` | `List.takeWhile` | `(a -> <|e> Bool) -> List a -> <|e> List a` | `2` |
| `dropWhile` | `List.dropWhile` | `(a -> <|e> Bool) -> List a -> <|e> List a` | `2` |
| `unzip` | `List.unzip` | `List (a, b) -> (List a, List b)` | `1` |
| `replicate` | `List.replicate` | `Int -> a -> List a` | `2` |
| `lines` | `String.lines` | `String -> List String` | `1` |
| `unlines` | `String.unlines` | `List String -> String` | `1` |
| `words` | `String.words` | `String -> List String` | `1` |
| `unwords` | `String.unwords` | `List String -> String` | `1` |
| `apply` | `Function.apply` | `(a -> <|e> b) -> a -> <|e> b` | `2` |

### 2. Emet の設計原則に反しない Haskell `Prelude` 関数の新設（`26` 関数）

各関数について、対応モジュールの宣言（[stdlib/Function.emet](../../stdlib/Function.emet)、[stdlib/Num.emet](../../stdlib/Num.emet)、[stdlib/Integral.emet](../../stdlib/Integral.emet)、[stdlib/Fractional.emet](../../stdlib/Fractional.emet)、[stdlib/Enum.emet](../../stdlib/Enum.emet)、[stdlib/List.emet](../../stdlib/List.emet)、[stdlib/Foldable.emet](../../stdlib/Foldable.emet)、[stdlib/Traversable.emet](../../stdlib/Traversable.emet)）、`STD_EXPORTS` のモジュール登録（`prelude_unqualified: false`）と `Prelude` 再公開（`prelude_unqualified: true`）、および [src/eval.rs](../../src/eval.rs) の評価器実装を追加する。

- **関数コンビネータ（`Function`、`2` 関数）**：
  - `until :: (a -> <|e> Bool) -> (a -> <|e> a) -> a -> <|e> a`（正準名 `"Function.until"`、`p x` が `True` になるまで `f` を末尾反復、`step_limit` 超過時は `E04100`）
  - `asTypeOf :: a -> a -> a`（正準名 `"Function.asTypeOf"`、`x` を返す型補助関数）
- **数値および変換（`Num`、`Integral`、`Fractional`、`4` 関数）**：
  - `subtract :: Num a => a -> a -> a`（正準名 `"Num.subtract"`、`y - x` を返し演算子セクションの代替となる）
  - `quotRem :: Integral a => a -> a -> (a, a)`（正準名 `"Integral.quotRem"`、`Integral` のクラス必須メソッドを増やさず `(quot a b, rem a b)` を返す、0 除算時は `E04103`）
  - `divMod :: Integral a => a -> a -> (a, a)`（正準名 `"Integral.divMod"`、`(div a b, mod a b)` を返す、0 除算時は `E04103`）
  - `realToFrac :: (Real a, Fractional b) => a -> b`（正準名 `"Fractional.realToFrac"`、有理数変換 `fromRational (toRational x)` として動作）
- **`Enum` の有限範囲生成（`Enum`、`2` 関数）**：
  - `enumFromTo :: Enum a => a -> a -> List a`（正準名 `"Enum.enumFromTo"`、`enum_to_int` の数値順で閉区間 `[start..end]` を生成、`start > end` なら `[]`、`step_limit` 超過時は `E04100`）
  - `enumFromThenTo :: Enum a => a -> a -> a -> List a`（正準名 `"Enum.enumFromThenTo"`、開始と第 2 要素の差分刻みで終了値までの有限リストを生成し、逆方向は `[]`、ゼロ刻みで終了側に達する見込みや要素数が `step_limit` を超える場合は `E04100`）
- **リスト走査、分割、検索、3 つ組、および全域極値（`List`、`14` 関数）**：
  - `scanl :: (b -> a -> <|e> b) -> b -> List a -> <|e> List b`（正準名 `"List.scanl"`）
  - `scanl1 :: (a -> a -> <|e> a) -> List a -> <|e> List a`（正準名 `"List.scanl1"`、空リストで `[]` の全域関数）
  - `scanr :: (a -> b -> <|e> b) -> b -> List a -> <|e> List b`（正準名 `"List.scanr"`）
  - `scanr1 :: (a -> a -> <|e> a) -> List a -> <|e> List a`（正準名 `"List.scanr1"`、空リストで `[]` の全域関数）
  - `splitAt :: Int -> List a -> (List a, List a)`（正準名 `"List.splitAt"`、`n <= 0` で `([], xs)`）
  - `span :: (a -> <|e> Bool) -> List a -> <|e> (List a, List a)`（正準名 `"List.span"`）
  - `break :: (a -> <|e> Bool) -> List a -> <|e> (List a, List a)`（正準名 `"List.break"`、`span` の反転述語版）
  - `notElem :: Eq a => a -> List a -> Bool`（正準名 `"List.notElem"`、`not (elem x xs)`）
  - `lookup :: Eq a => a -> List (a, b) -> Maybe b`（正準名 `"List.lookup"`、連想リスト検索。`Map.lookup` は修飾で区別して維持）
  - `zip3 :: List a -> List b -> List c -> List (a, b, c)`（正準名 `"List.zip3"`）
  - `zipWith3 :: (a -> b -> c -> <|e> d) -> List a -> List b -> List c -> <|e> List d`（正準名 `"List.zipWith3"`）
  - `unzip3 :: List (a, b, c) -> (List a, List b, List c)`（正準名 `"List.unzip3"`）
  - `minimum :: Ord a => List a -> Maybe a`（正準名 `"List.minimum"`、言語設計の全域原則に合わせ空リストで `Nothing`）
  - `maximum :: Ord a => List a -> Maybe a`（正準名 `"List.maximum"`、空リストで `Nothing`）
- **モナド反復（`Traversable` および `Foldable`、`4` 関数）**：
  - `mapM :: (Traversable t, Monad m) => (a -> <|e> m b) -> t a -> <|e> m (t b)`（正準名 `"Traversable.mapM"`、既存の `traverse` と同一の評価基盤で各コンテナおよび開放エフェクト行を処理）
  - `sequence :: (Traversable t, Monad m) => t (m a) -> m (t a)`（正準名 `"Traversable.sequence"`、`sequenceA` と同一基盤で結合）
  - `mapM_ :: (Foldable t, Monad m) => (a -> <|e> m b) -> t a -> <|e> m Unit`（正準名 `"Foldable.mapM_"`、左から順にモナド作用を実行して単位値 `Unit` を返し、空コンテナ時は型ヒントに応じて `Just ()`、`Right ()`、`[()]` を返す）
  - `sequence_ :: (Foldable t, Monad m) => t (m a) -> m Unit`（正準名 `"Foldable.sequence_"`）

### 3. 文書同期

採択および実装完了後、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の標準ライブラリおよび `Prelude` 節を更新する。

## 実装しないこと

- `Float`、`Double`、`Floating`、`RealFloat` 系の関数（`exp`、`log`、`sqrt`、`sin` 等）の導入（[ADR 0001](0001-language-core-syntax-and-evaluation.md)）。
- `IO` モナド関連関数（`putStrLn`、`print`、`getLine`、`readFile`、`writeFile` 等）の無修飾 `Prelude` 導入（代数的エフェクト `Console` と `File` に留める）。
- 無限リストを前提とする `repeat`、`cycle`、`iterate`、`enumFrom`、`enumFromThen` の導入（有限リスト原則）。
- 例外や部分関数となる `error`、`undefined`、`foldr1`、`foldl1`、および既存 `Monad.seq` と競合する強制 `seq :: a -> b -> b` の導入（`select` はそのまま維持し `filter` も導入しない）。
- `ShowS` および `ReadS` 文字列構築関数（`showsPrec`、`readsPrec` 等）および記号名の中置演算子メソッド導入。
- [ADR 0036](0036-golem-stdlib-list-and-string-functions.md) の非 `Prelude` 契約に属する `List.at`、`List.isEmpty`、`List.range`、`String` 7 関数、ならびに `Data.List` および `Data.Function` 由来関数（`List.sort`、`List.find`、`List.nub`、`Function.on` 等）の `Prelude` 移動。
- 既存 `length`、`null`、`sum`、`product` 等 `List` 固定型関数の `Foldable` 多相への破壊的書き換え。

## 不変条件

- I1（`std` から移した `11` 関数の無修飾および修飾等価性）：`last`、`init`、`takeWhile`、`dropWhile`、`unzip`、`replicate`、`lines`、`unlines`、`words`、`unwords`、および `apply` は `import std::...` なしの無修飾呼び出しと修飾呼び出し（`List.last` 等）の双方で型検査、`eval`、および `mcore`/`mcore_ir` 降下を通過し、同一結果を返す。
- I2（新設 `26` 関数の仕様およびエフェクト伝播と予算境界）：新設の `26` 関数はすべて無修飾 `Prelude` と対応 `std::*` 修飾の両方で型検査と評価を通過し、高階関数（`until`, `scanl`, `scanl1`, `scanr`, `scanr1`, `span`, `break`, `zipWith3`, `mapM`, `mapM_`）は開放エフェクト行 `<|e>` を正しく伝播し、無限や過剰な生成入力（`enumFromThenTo` のゼロ刻みや巨大 `enumFromTo`）および 0 除算（`quotRem`, `divMod`）はそれぞれ `E04100` および `E04103` で停止する。
- I3（全域性、`Maybe` 境界、および既存名前空間の非侵害）：`minimum` と `maximum` は空リストで `Nothing`、`scanl1` と `scanr1` は空リストで `[]`、`lookup` は一致なしで `Nothing` をそれぞれ返し、既存の `Map.lookup`、`Monad.seq`、および [ADR 0036](0036-golem-stdlib-list-and-string-functions.md) 非 `Prelude` 契約（`List.at`, `List.isEmpty`, `List.range`, `String.*` 7 関数）を一切壊さない。
- I4（全ターゲットと性能予算の維持）：`STD_EXPORTS` と `OnceLock` 埋込キャッシュ拡充後も [Cargo.toml](../../Cargo.toml) 単一外部依存、`wasm32-wasip1` `staticlib`、静的 `x86_64-unknown-linux-musl`、および [docs/budgets.md](../budgets.md) の LSP `16` ms 予算と CI `300` s 予算を満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| インポートなしでの `last [1, 2]`、`init [1]`、`takeWhile`, `dropWhile`, `unzip`, `replicate`, `lines`, `unlines`, `words`, `unwords`, `apply` | すべて型検査、評価、および `mcore` 降下に成功し、`init [1] == Just []` や `last [] == Nothing` を返す | I1 |
| `until`, `asTypeOf`, `subtract 3 10`, `quotRem (-7) 3`, `divMod (-7) 3`, `realToFrac 3 :: Rat` | それぞれ目的値、`7`、`(-2, -1)`、`(-3, 2)`、`3` を返し、`quotRem 1 0` は `E04103` | I2 |
| `enumFromTo 1 3`, `enumFromTo 3 1`, `enumFromThenTo 0 2 6`, `enumFromThenTo 5 5 10` | `[1, 2, 3]`, `[]`, `[0, 2, 4, 6]`, および `E04100` を返す | I2 |
| `scanl`, `scanl1 _ []`, `scanr`, `scanr1 _ []`, `splitAt (-1) [1]`, `span`, `break`, `notElem`, `lookup`, `zip3`, `zipWith3`, `unzip3`, `minimum []`, `maximum [3, 1]` | 空入力で `[]` / `Nothing` / `([], [1])` の全域値を返し、非空入力で期待値となる | I2, I3 |
| `mapM`, `sequence`, `mapM_`, `sequence_`（`Maybe` / `List` / `Either`、空コンテナおよび `<|e>` 効果付きクロージャ） | 副作用と計算順序を保って型推論および評価され、既存の `Map.lookup` と `ADR 0036` テストに影響しない | I2, I3 |

## 受けいれ条件

- A1：`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings`、および `cargo build --target wasm32-wasip1 --lib --locked` がすべて通過する。
- A2：先行作成する `tests/adr0043.rs` と `adr0001` から `adr0042` までの全ユニットおよび結合テスト（[tests/adr0031.rs](../../tests/adr0031.rs) の純粋 `STD_EXPORTS` 1 対 1 評価実装検査および [tests/adr0036.rs](../../tests/adr0036.rs) を含む）、ならびに `validate-budgets.sh` がすべて通過する。
- A3：[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が同期し、`adr-guard`、リンク検査、および精読を通過する。

## テスト設計

- 実装前に `tests/adr0043.rs` を先行作成し、初期の失敗（新 `Prelude` 未登録による未解決および未実装の失敗）を確かめてから各ファイルを実装する。
  - `adr0043_i1_promoted_std_eleven_functions_work_unqualified_and_qualified`（`std` から移した `11` 関数の無修飾および修飾の同値と `mcore` 降下を検証）
  - `adr0043_i2_new_twentysix_prelude_functions_and_effect_propagation`（`26` 関数の基本値、開放エフェクト行伝播、0 除算 `E04103`、および `enumFromThenTo`/`until` のステップ制限 `E04100` を検証）
  - `adr0043_i3_totality_empty_boundaries_map_lookup_and_adr0036_isolated`（`minimum`/`maximum`/`scanl1`/`scanr1`/`lookup` の境界値、`Map.lookup` 非干渉、および `ADR 0036` 10 関数非混入を検証）
  - `adr0043_i4_a1_a3_wasi_lsp_budget_and_docs_synced`（`Cargo.toml` 単一依存、`validate-budgets.sh` 予算維持、および `docs/specifications.md`、`README.md`、`README.ja.md` の同期を検証）

## トレードオフ

- `STD_EXPORTS` の `StdExportSig` と既存の型クラスや効果行表現をそのまま使うため、`quotRem`/`divMod` を `Integral` の必須クラスメソッドにせず外部多相関数として定義し、既存ユーザー型クラスインスタンスの破壊を避ける（将来 `Integral` 既定メソッド化が必要になった場合も後方互換のまま移行できる）。
- `minimum`、`maximum`、`head`、`tail`、`last`、および `init` をすべて `Maybe` 返却の全域関数に統一することで言語例外を排除する一方、Haskell のコードをそのまま移植する際に呼び出し側で `Maybe` を外す明示処理（`fromMaybe` や `case`）が必要になる。

## 参考文献

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0007: Haskell 準拠の標準ライブラリと libc および OpenSSL 非依存のランタイム基盤](0007-standard-library-and-independent-runtime.md)
- [ADR 0031: 標準ライブラリの拡充および Golem 固有型の非予約化](0031-complete-stdlib-and-unreserve-golem-types.md)
- [ADR 0036: Golem 連携向け `List` および `String` 標準ライブラリ関数 11 種の完備](0036-golem-stdlib-list-and-string-functions.md)
- [標準ライブラリの仕様調査](../research/standard-library-specification.md)
