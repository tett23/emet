# ADR 0036: Golem 連携向け `List` および `String` 標準ライブラリ関数 11 種の完備

Status: superseded [{"part":"結合テストの hover の応答時間の上限の確かめ","by":["docs/adr/0073-report-lsp-budget-overruns-without-failing-ci.md"],"kind":"replace"}]

## 文脈

`tett23/golem` が従来の自前 Emet 実装を `tett23/emet` へ移行するにあたり、既存の `.emet` 資産が標準として呼び出す `List` と `String` の基礎関数 11 個（`List.at`、`List.foldl`、`List.isEmpty`、`List.range`、`String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、および `String.toNat`）がすべて `tett23/emet` 側で型検査と評価を通る必要がある（`tett23/golem` ADR 0659 P5）。

先行の [ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md) により 55 モジュールの `.emet` 標準ライブラリ骨格が整い、そのうち `List.foldl` はすでに実装されたが、残る 10 関数がまだ存在しない。
また、`List.at` の引数順（0 始まり添字 `Nat` が先、`List a` が後、戻り値が `Maybe a`）や `String.fromRat` の有理数フォーマットおよび `String.toNat` の厳格 ASCII 数字判定には `tett23/golem` 側の既存仕様との互換性が求められる。

## 調査した事項

現行 `emet`（`bd2498b`）および `tett23/golem` の仕様と実装を調査し、次の一次事実を確かめた。

- **`emet` 側の実装状況（[stdlib/List.emet](../../stdlib/List.emet)、[stdlib/String.emet](../../stdlib/String.emet)、[src/stdlib.rs](../../src/stdlib.rs)、[src/eval.rs](../../src/eval.rs)、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)）**：
  - `List.foldl :: (b -> a -> <|e> b) -> b -> List a -> <|e> b` は [stdlib/List.emet](../../stdlib/List.emet)（9–10 行）、[src/stdlib.rs](../../src/stdlib.rs)（1211–1218 行、Prelude 版 388–395 行、正規名 `"List.foldl'"`）、および [src/eval.rs](../../src/eval.rs)（5388–5403 行）に実装済みである。
  - 残る 10 関数（`List.at`、`List.isEmpty`、`List.range`、`String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、および `String.toNat`）は `stdlib/`、`src/stdlib.rs`、および `src/eval.rs` のいずれにも存在しない。
  - 類似機能として `List.null`（[stdlib/List.emet](../../stdlib/List.emet) 31–33 行）、`String.fromChars`（[stdlib/String.emet](../../stdlib/String.emet) 35 行）、および `String.intercalate`（[stdlib/String.emet](../../stdlib/String.emet) 7 行）がすでに存在する。
  - [src/stdlib.rs](../../src/stdlib.rs)（15–24 行）のエクスポート定義型は `StdExportSig`（`module`、`name`、`canonical`、`signature`、`is_effectful`、`effect_row`、`arity`、`prelude_unqualified` の 8 フィールド）である。[src/compiler/mcore.rs](../../src/compiler/mcore.rs)（643–669、1937、1953 行）および [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)（1750–1770 行）は `STD_EXPORTS` を動的に参照して `BuiltinKind::Stub` として降下するため、正準名の追加時に `STD_EXPORTS` へ登録すれば自動的にコンパイル降下経路からも解決される。
  - 評価器（[src/eval.rs](../../src/eval.rs)）では高階組み込み関数を `StdHoState`（1754 行）、`apply_saturated_ctrl`（4253 行）、および `eval_builtin_fn_control`（5370–5403 行）で実行し、残り評価ステップ予算を `self.effective_config.step_limit.saturating_sub(self.stats.steps)`（2087–2096 行）で監視している。なお [src/explain.rs](../../src/explain.rs) の `E04100` から `E04107` が評価資源制限コードに使われており、`E04108` が次の未使用コードである。
- **`tett23/golem` 側の互換仕様（`modules/golem-emet/src/Golem/Emet/{Builtins,Prim}.hs`、`modules/golem-numerals/src/Golem/Numerals/Number.hs`、`docs/golem-emet/specifications.md`）**：
  - `List.at :: Nat -> List a -> Maybe a`（`Builtins.hs` 427 行）：0 始まりの `Nat` 添字が第 1 引数、`List a` が第 2 引数であり、空または範囲外（OOB: Out of Bounds）は `Nothing` を返す。
  - `List.isEmpty :: List a -> Bool`（`Builtins.hs` 429 行）：空リストで `True`、非空で `False`。
  - `List.range :: Int -> Int -> List Int`（`Builtins.hs` 425 行）：両端含む `[start..end]`（`start > end` で `[]`、`start == end` で `[start]`、長さ `end - start + 1` が残りステップ予算を超える場合は巨大配列確保前に `E04100` で拒否）。
  - `String.fromChar :: Char -> String`（`Builtins.hs` 483 行）：1 文字からなる長さ 1 の文字列。
  - `String.fromInt :: Int -> String`（`Builtins.hs` 495 行）と `String.fromNat :: Nat -> String`（`Builtins.hs` 494 行）：任意精度整数の十進表現（負数は ASCII `-` 付き、`0` は `"0"`）。
  - `String.fromRat :: Rat -> String`（`Builtins.hs` 496 行、`Number.hs` 70–85、142–182 行）：値が整数の場合は小数点なしの整数十進表記、分母の素因数が `2` と `5` のみかつ小数部桁数 `k <= 1000` の有限小数は末尾 `0` を除いた正確小数表現とし、`2` と `5` 以外の素因数を持つ非有限有理数は `Number.hs` の `round17` 規則（`10^p <= |q| < 10^(p+1)` に対し小数点以下 `k = max(0, 16 - p)` 桁へ最近接丸め。非有限有理数は中間値にならないためタイ規則不要）で有効数字 17 桁（かつ小数部末尾 `0` 除去）に丸める。なお、`k > 1000` となる有限小数（または丸め後の小数桁が `1000` を超える微小非有限小数）は過大桁数として診断エラー `E04108` を返す。
  - `String.join :: String -> List String -> String`（`Builtins.hs` 484 行）：区切り文字列と文字列リストの結合（`[]` で `""`）。
  - `String.map :: (Char -> <|e> Char) -> String -> <|e> String`（`Builtins.hs` 506 行）：文字列の各文字へ高階関数を適用してエフェクト行 `<|e>` を伝播する（`""` で `""`）。なお `String` モジュールへ属するため `import std::String`（修飾呼び出し `String.map`）または `import std::String::{map}`（非修飾時は既存の自動 `Prelude.map` がないため衝突なし。`List` モジュールではなく `String` 側関数として解決）で利用できる。
  - `String.toNat :: String -> Maybe Nat`（`Builtins.hs` 497 行）：非空かつ全文字が ASCII 数字 `'0'..'9'` のみ `Just`（`"0"` や先頭零 `"007"` を許容）、空文字列、`+`、`-`、空白、小数点、および非 ASCII 数字は `Nothing` とする。

## 実装すること

### 1. `.emet` 標準ライブラリと `STD_EXPORTS` カタログの拡充（`stdlib/List.emet`, `stdlib/String.emet`, `src/stdlib.rs`, `src/explain.rs`）

- [stdlib/List.emet](../../stdlib/List.emet) に `List.at`、`List.isEmpty`、および `List.range` の公開型シグネチャ（必要に応じて補助または組込実装）を追加し、既存の `List.foldl` と合わせて 4 関数すべてを公開する。
- [stdlib/String.emet](../../stdlib/String.emet) に `String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、および `String.toNat` の公開型シグネチャを追加する。
- [src/stdlib.rs](../../src/stdlib.rs) の `STD_EXPORTS` へ上記 10 関数の `StdExportSig`（いずれも `prelude_unqualified: false` とし、`Prelude` との予期せぬ非修飾衝突を起こさず `List.*` や `String.*` および明示取り込みで解決）を追加し、`String.map` は `is_effectful: true`、エフェクト多相シグネチャ `(Char -> <|e> Char) -> String -> <|e> String` で登録する。
- [src/explain.rs](../../src/explain.rs) へ `String.fromRat` 小数部 1000 桁超過診断 `E04108` を登録する。

### 2. 評価器プリミティブの実装（`src/eval.rs`）

- [src/eval.rs](../../src/eval.rs) に次の 10 関数（`List.at`、`List.isEmpty`、`List.range`、`String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、および `String.toNat`）の評価器プリミティブを実装する。
  - `"List.at"`：`BigNat` が `usize` 範囲外（OOB: Out of Bounds、範囲外）であれば比較不要で即 `Nothing` を返し、配列境界内なら `Just` を返す。
  - `"List.range"`：要素数 `(end - start + 1)` を `Vector` 確保前に計算し、`self.effective_config.step_limit.saturating_sub(self.stats.steps)` を超える場合は `E04100` を返し、範囲内であれば逐次構築する。
  - `"String.fromRat"`：任意精度の `BigInt` / `BigNat` 整数演算のみ（浮動小数点 `f64` 不使用）で `Number.hs` 準拠の整数判定、有限小数展開、17 桁最近接丸め、`k > 1000` 時の `E04108` エラー、および末尾 `0` 除去を実装する。
  - `"String.map"`：`StdHoState`（1754 行）および `apply_saturated_ctrl`（4253 行）を経由して各 `Char` 要素へクロージャを適用し、高階呼び出し由来のエフェクト行 `<|e>` を伝播および完了させる。
  - `"String.toNat"`：`s.is_empty()` や非 `'0'..='9'` 文字を含む場合に `Nothing` を返し、有効時は先頭零を含む任意桁十進文字列を `BigNat` として `Just` で返す。
- [src/compiler/mcore.rs](../../src/compiler/mcore.rs) および [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) は `STD_EXPORTS` の動的解決によって新 10 関数が `BuiltinKind::Stub` としてそのまま降下できることを統合テストで確かめる。

## 実装しないこと

- 浮動小数点型（`Float`、`Double`）の導入や `f64` 演算による `String.fromRat` の実装（[ADR 0001](0001-language-core-syntax-and-evaluation.md) の無浮動小数契約を維持する）。
- `List.at` における `Int -> List a -> a` のような別引数順や範囲外実行時エラー（Golem 仕様の `Nat -> List a -> Maybe a` に合わせる）。

## 不変条件

- I1: `import std::List` および `import std::String`（修飾アクセス `List.*` と `String.*`）のもとで、対象 11 関数（`List.at`、`List.foldl`、`List.isEmpty`、`List.range`、`String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、`String.toNat`）を呼び出す式はすべて型検査を通過し、`String.map` と `List.foldl` は高階関数のエフェクト行 `<|e>` を正しく伝播する。
- I2: 各関数は境界入力（空リスト、範囲外および `usize` 超大整数添字の `List.at`、`start > end` と `start == end` の `List.range`、`0` と負数と任意精度値の `String.fromInt`/`fromNat`、整数値と有限小数と循環小数 `1/3` と過大桁の `String.fromRat`、`""` と `"-1"` と `"007"` と非 ASCII 数字の `String.toNat`、空リストおよび空セパレータの `String.join`）に対して設計どおりの `Maybe`、`List`、および `String` 値を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `List.at 1 ["a", "b"]`、`List.at 5 ["a"]`、`List.isEmpty []`、`List.range 3 1`、`List.range 2 4` | `Just "b"`、`Nothing`、`True`、`[]`、`[2, 3, 4]` | I1, I2 |
| `String.fromChar 'あ'`、`String.fromInt (-42)`、`String.fromNat 0`、`String.fromRat (4 / 2)`、`String.fromRat (1 / 4)`、`String.fromRat (1 / 3)` | `"あ"`、`"-42"`、`"0"`、`"2"`、`"0.25"`、`"0.33333333333333333"`（有効数字 17 桁） | I1, I2 |
| `String.join ", " ["x", "y"]`、`String.join "," []`、`bump c = c` での `String.map bump "ab"`、`String.toNat "007"`、`String.toNat "-1"` | `"x, y"`、`""`、`"ab"`、`Just 7`、`Nothing` | I1, I2 |

## 受けいれ条件

- A1: 対象 11 関数すべてが [stdlib/List.emet](../../stdlib/List.emet)、[stdlib/String.emet](../../stdlib/String.emet)、[src/stdlib.rs](../../src/stdlib.rs)、[src/eval.rs](../../src/eval.rs)、および [src/explain.rs](../../src/explain.rs) に揃い、それぞれを呼び出す式が型検査、評価、および `mcore`/`mcore_ir` 降下を通過する（判定 P5 達成）。
- A2: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) を更新し、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、静的 `musl` ビルド、および [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の LSP 予算（`<= 16` ms）をすべて維持する。

## テスト設計

- 統合テスト `tests/adr0036.rs` で次のテストを実装する。
  - `adr0036_i1_all_eleven_list_and_string_functions_typecheck_and_propagate_effects`（11 関数すべての型検査通過と `List.foldl`/`String.map` の効果行伝播および `stdlib/*.emet` パース整合を検証）
  - `adr0036_i2_boundary_inputs_and_golem_semantics_exact_results`（`List.at` の OOB と超大添字境界、`List.isEmpty`、`List.range` の上下逆転およびステップ超過 `E04100`、`fromInt`/`fromNat`/`fromRat` の整数値と有限小数と 17 桁丸めと 1000 桁超 `E04108`、ならびに `fromChar`/`join`/`map`/`toNat` の境界値を検証）
  - `adr0036_a1_eval_compiler_and_stdlib_catalog_parity`（評価器と `mcore`/`mcore_ir` 降下経路での 11 関数解決、`StdExportSig` 整合、および `E04108` 説明登録を検証）
  - `adr0036_a2_docs_specs_lsp_budget_and_musl_preserved`（文書更新、`lsp-budget.sh <= 16` ms 維持、および `musl` 契約を検証）

## トレードオフ

- **純粋整数演算による `String.fromRat` の実装**：`f64` を仲介すれば数行で書けるが、任意精度有理数の下位桁損失と [ADR 0001](0001-language-core-syntax-and-evaluation.md) の無浮動小数方針に反するため、`BigNat`/`BigInt` の十進長除法と `round17` 規則を純粋整数演算で自前実装する。

## 参考文献

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0007: Haskell 準拠の標準ライブラリと libc および OpenSSL 非依存のランタイム基盤](0007-standard-library-and-independent-runtime.md)
- [ADR 0031: 標準ライブラリの拡充および Golem 固有型の非予約化](0031-complete-stdlib-and-unreserve-golem-types.md)
- `tett23/golem` `docs/adr/0659-embed-tett23-emet.md`（P5）、`modules/golem-emet/src/Golem/Emet/Builtins.hs`、`modules/golem-numerals/src/Golem/Numerals/Number.hs`
