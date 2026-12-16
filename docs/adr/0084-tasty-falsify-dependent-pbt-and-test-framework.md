# ADR 0084: `tasty` および `falsify` 準拠と依存型、精製型、`Row` カインド統合型テスト基盤の拡充

Status: accepted-pending

## 文脈

現在の `emet` は [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)、[ADR 0046](0046-executable-examples.md)、および [ADR 0047](0047-compact-test-output.md) により `TestTree`、LPT 並列ランナー、ゴールデンテスト、doctest、および Rose tree ベースの基本的なプロパティベーステスト（PBT）を備えている。
さらに [ADR 0076](0076-add-rank-n-types-and-type-operators.md)（ランク N 全称型と型演算子）、[ADR 0077](0077-row-kind-and-row-parameterized-types.md)（行カインド `Row`）、[ADR 0078](0078-prenex-kind-polymorphism.md)（カインド多相）、および [ADR 0079](0079-lambda-expressions.md)（無名関数）が実装されたことで、Haskell 標準には無い依存精製型、GADT、エフェクト行多相を直接テストライブラリ設計へ活かせる段階に達した。

本 ADR は `UnkindPartition/tasty`、`UnkindPartition/tasty-golden`、および `well-typed/falsify` の一次ソース調査（[調査報告](../research/2026-12-16-tasty-falsify-dependent-pbt-and-test-libraries.md)）に基づき、Emet の PBT エンジンと `Test` ライブラリを刷新する仕様を定める。

## 調査した事項

現行 `emet`（`29f0789`）と参照 3 リポジトリを比較し、次の事実を確認した（詳細は [調査報告](../research/2026-12-16-tasty-falsify-dependent-pbt-and-test-libraries.md)）。

- **現行 `emet` PBT の限界（[src/testing/prop.rs](../../src/testing/prop.rs)、[src/testing/state_machine.rs](../../src/testing/state_machine.rs)、[src/testing/emet_bridge.rs](../../src/testing/emet_bridge.rs)、[src/eval.rs](../../src/eval.rs)）**：
  - `Gen<T>`（`src/testing/prop.rs:192-270`）は `Rose<T>` 方式であり、`bind`（230-243 行）が固定 `right_seed` を使うため外側縮小時の右辺独立縮小（`Selective` / `perturb`）が行えない。
  - `Range`（116-119 行）が `i64` 限定で線形生成のみ、`Property` の棄却比率制御（`discard` / `maxRatio`）と `label`/`collect`、縮小履歴と拒否候補の記録、高階関数生成（`Fun` / `:->`）が欠けている。
  - `.emet` 側の `Test.Prop.forAll`（`src/eval.rs:13507-13511`）は 1 回のみのサンプル実行であり、`StateMachine` ブリッジ（`emet_bridge.rs:1112-1168`）は `state_machine.rs` の並列線形化検査とトレース縮小へ未接続である。
- **現行 `emet` テストランナーの限界（[src/testing/tree.rs](../../src/testing/tree.rs)、[src/testing/runner.rs](../../src/testing/runner.rs)、[src/testing/mod.rs](../../src/testing/mod.rs)、[stdlib/Test.emet](../../stdlib/Test.emet)）**：
  - `TestTree` が固定 4 バリアントで `IsTest` / `Ingredient` / `TestReporter` の拡張点を持たず、`PlusTestOptions`（`localOption`）や `AskOptions`、`OptionSet` も無い。
  - `WithResource`（`tree.rs:417-422, 500-516`）は `-p` フィルタ前に `acquire` を先行実行しており、複数 `-p` の `And` 結合や AWK/ERE 式 `After`、CLI `--timeout`、`Golden --accept` 更新も欠けている。
  - `Test.emet`（1-22 行）が `<Fail, Rand, Trace>` やホストエフェクトの固定列挙に縛られており、`Kind::Row` を用いた効果多相テストを表現できていない。

## 実装すること

### 1. `falsify` 準拠の `SampleTree` ベース内部統合縮小エンジン（`src/testing/prop.rs`, `stdlib/Test/Prop.emet`, `src/eval.rs`）

- **`SampleTree` と `Gen a` の置換**：
  - `Rose<T>` に代えて `SampleTree = SampleTree Sample SampleTree SampleTree | Minimal`（`Sample = NotShrunk Word64 | Shrunk Word64`）を評価器の `lazy` サンク木および Rust ランナー側表現として導入する。
  - `Gen a` を `SampleTree -> (a, List SampleTree)` とし、`Selective`（到達枝のみ縮小）および Elias ガンマ符号化レンズに基づく `perturb` / `bindIntegral` を備えて、依存ペア `(x : A, B x)` や `bindGen` でも生成器の構造不変条件を保った独立縮小を行う。
- **`Range a` と高階関数生成 `Fun`**：
  - `Range a` を `Constant | FromWordN Precision (WordN -> a) | Smallest` に拡張し、`uniform`、`inclusive`、`withOrigin`、`skewedBy`、`towards` を提供する。
  - GADT 上に `data (:->) a b`（`Nil | Unit | Table | Sum | Prod | Map`）と `Fun a b`、`class Function a` を定義し、純粋高階関数のランダム生成、最小化、および反例の有限写像表としての表示を実現する。
- **`Property` エフェクト行と縮小診断**：
  - `Property` の実行文脈をモナド変換子ではなく Emet のエフェクト行 `<Prop, Discard, Log, Rand, Fail | e>` として定義し、`forAll`（複数試行と縮小）、`discard`（`maxRatio` 上限付き）、`label` / `collect`、`runDeterministic` 短絡最適化、`ShrinkExplanation`（初期反例、縮小履歴、拒否候補、最終反例、`--falsify-replay <seed>` 用シード）を提供する。

### 2. 精製型（LIA）、依存型、GADT からの自動導出と検証統合（`src/typesys.rs`, `src/testing/prop.rs`, `stdlib/Test/Prop/`）

- **精製型（`Ty::Refined`）の LIA 領域抽出**：
  - `src/typesys.rs` の LIA ソルバが解ける線形精製型（例：`{ n : Int | 1 <= n && n <= 100 }` や `{ k : Nat | k > 0 }`）から、`Range` の上下限を静的に抽出して `Gen` と `Exhaustive` の `Tiers` を生成する。
  - LIA で直接境界を解けない非線形精製述語については基底型の生成器へ `Discard` フィルタを合成し、縮小ステップ中も常に精製述語を満たす候補だけを辿る。
- **GADT および型クラス駆動の生成導出**：
  - GADT（例：`Vec n a`, `Fin n`）に対する生成器導出では、要求インデックスと単一化可能なコンストラクタだけを列挙して `Selective` で分岐し、到達不能枝を型検査時点で除外する。
  - 既存の `exhaustive`（`Test.Prop.Exhaustive`）にも GADT 到達可能枝のみの `Tiers` 構築を導入する。

### 3. `tasty` と `tasty-golden` 準拠のテストツリーおよび `StateMachine` 統合（`src/testing/`, `stdlib/Test*.emet`）

- **拡張可能 `TestTree`、`Ingredient`、および `OptionSet`**：
  - `IsTest` 型クラスと `Ingredient`（`TestReporter` / `TestManager`）を導入し、既存の `Human` / `Json` / `Ai` 出力を標準 `TestReporter` へ分離する。
  - `localOption` / `adjustOption` / `askOption`（サブツリー局所の `TestOpt` エフェクトまたは `OptionSet`）と環境変数 `EMET_TEST_*` を追加し、試行回数、シード、`--timeout`、および Golden `--accept` / `--no-create` をサブツリー単位および CLI の双方から制御できるようにする。
- **遅延 `WithResource`、`Row` 多相、および強化 `After`**：
  - `WithResource` を `-p` フィルタ通過後の実行直前に `NotCreated -> BeingCreated -> Created` で遅延初期化し、依存する全テスト完了まで `Finalizer` 待機を保証する（対象テスト 0 件時は `acquire` / `release` を一切呼ばない）。
  - `TestTree` / `withResource` / `prop` が `Row` パラメータ（[ADR 0077](0077-row-kind-and-row-parameterized-types.md)）で任意のエフェクト行を記述でき、ハンドラによる放電後にテストツリーへ統合できるようにする。
  - `After` に AWK/ERE パターン式と複数 `-p` の `And` 結合、および `dependentTestGroup` / `inOrderTestGroup` を追加する。
- **`StateMachine` ブリッジ完成**：
  - `emet_bridge.rs` へ `state_machine.rs` の 2 スレッド並列線形化検査とコマンド列トレース縮小（部分コマンド列削除と各コマンド引数縮小）を接続する。

## 実装しないこと

- QuickCheck 流の `Arbitrary` と独立した事後 `shrink :: a -> List a` 関数による手動縮小（縮小破損を防ぐため `SampleTree` 内部統合縮小のみを採用する）。
- 任意の未放電ホスト作用（`<File>` や `<Net>` 等）を事前ハンドラや `withHostEffects` / `sandbox` 明示なしに純粋 `prop` へ暗黙に持ち込むこと。

## 不変条件

- I1: `SampleTree` 上の `Gen`、`Selective`、および `perturb` により、依存ペア `(x, y)` や `bindGen` を含む生成器で偽陽性（不変条件違反の縮小候補）を生じずに決定論的シードで再現し縮小できる。
- I2: LIA 精製型および GADT に対する自動生成と縮小は、生成された初期値およびすべての縮小中間値において精製述語と GADT インデックス契約を満たす。
- I3: `Data.Falsify` / `Test.Prop` の `Fun a b`（`:->`）と `Property` の `discard` / `maxRatio` / `label` / `ShrinkExplanation` が評価器とコマンド出力で正しく記録し報告される。
- I4: `Test.WithResource` は `-p` フィルタで対象外となったサブツリーでは `acquire` と `release` を呼ばず、対象サブツリーでは初回実行時に 1 度だけ確保して全依存テスト終了後に解放する。
- I5: `localOption` によるサブツリー単位のタイムアウト、シード、Golden `--accept` 上書き、および `StateMachine` の `.emet` ブリッジ並列線形化検査が動作する。
- I6: 本 ADR 導入後も `wasm32-wasip1` staticlib ビルドと [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算上限（LSP `<= 16` ms、PR CI `<= 300` s）を満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空リストや `0` 要素を含む失敗性質と同一 `--falsify-replay` シードの再実行 | 最小反例、縮小ステップ、拒否候補を記録し、同一シードで完全に同一結果を再現する | I1, I3 |
| `{ n : Int \| 10 <= n && n <= 20 }` 精製型引数と `Vec 3 Int` GADT 引数への `prop` | 初期値も縮小値も常に `10..=20` と長さ `3` を満たす | I2 |
| 100% 棄却される述語 `discard` 実行と `Fun Int Int` を使う高階性質失敗 | 前者は `maxRatio` 超過で放棄報告し、後者は最小有限写像表を表示する | I3 |
| 2 グループのうち 1 グループだけ `withResource` を持ち、`-p` で別グループのみ選択 | `withResource` の `acquire` / `release` は 0 回しか呼ばれない | I4 |
| サブツリーに `localOption (PropTests 5)` や `StateMachine.parallel` を指定した `.emet` 実行 | 局所回数のみ 5 回で走り、並列競合モデルで非線形実行を検出してトレース縮小する | I5 |
| 全モジュール追加後の `wasm32-wasip1` ビルドと `scripts/ci/validate-budgets.sh` | 警告 0 で通過し全予算以下を維持する | I6 |

## 受けいれ条件

- A1: `SampleTree`、`Selective`、`Range a`、`Fun a b`、`Property` エフェクト行、および `ShrinkExplanation` が `src/testing/prop.rs`、`src/eval.rs`、`stdlib/Test/Prop.emet` に実装され、単体および結合テストが通過する。
- A2: LIA 精製型と GADT 向けの自動導出、`IsTest` / `Ingredient` / `OptionSet` / 遅延 `WithResource` / 強化 `After` / `Golden --accept` / `StateMachine` `.emet` ブリッジが動作する。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が更新され、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`wasm32-wasip1` ビルド、`cargo test --locked --all-targets`、および予算検査が通過する。

## テスト設計

- `tests/adr0084.rs` に次のテストを先行追加して実装する。
  - `adr0084_i1_sample_tree_selective_perturb_replays_and_shrinks_deterministically`
  - `adr0084_i2_refined_lia_and_gadt_generators_preserve_invariants_across_shrinks`
  - `adr0084_i3_fun_generation_discard_ratio_and_shrink_explanation`
  - `adr0084_i4_lazy_with_resource_skips_filtered_and_awaits_finalizers`
  - `adr0084_i5_local_option_golden_accept_and_parallel_state_machine_bridge`
  - `adr0084_a1_a3_docs_specs_wasi_build_and_lsp_budget_preserved`

## トレードオフ

- Rose tree より `SampleTree`（遅延サンク木）の表現が一段複雑になるが、`bind` や依存型で最も問題になりやすい縮小の停滞と不変条件破壊を構造的に根絶できる。
- `WithResource` の遅延初期化はフィルタ済み実行で無駄な初期化を省く一方、テスト実行開始時の依存グラフ解決ロジックを増やす（`tasty` の `NotCreated -> BeingCreated -> Created` 状態遷移でデッドロックや循環は静的検査と状態機械で防ぐ）。

## 参考文献

- [調査報告: `tasty` と `falsify` および依存型前提テスト基盤の比較調査](../research/2026-12-16-tasty-falsify-dependent-pbt-and-test-libraries.md)
- `UnkindPartition/tasty` (`0394c73e647834829e7f500c9dab0be3ff9e4f11`), `UnkindPartition/tasty-golden` (`b07df68c7590f4121622b09e60fa6503bbe4d57b`)
- `well-typed/falsify` (`b102afdde0773c9ae924cf9d3bf938bc24a0979f`)
- [ADR 0008: 統合テストライブラリと並列テストランナー](0008-integrated-testing-library-and-parallel-runner.md)
- [ADR 0076](0076-add-rank-n-types-and-type-operators.md)、[ADR 0077](0077-row-kind-and-row-parameterized-types.md)、[ADR 0078](0078-prenex-kind-polymorphism.md)
