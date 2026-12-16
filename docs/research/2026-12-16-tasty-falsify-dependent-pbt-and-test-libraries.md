# `tasty` と `falsify` および依存型前提テスト基盤の比較調査

## 概要

本研究は、`emet` のテストライブラリおよび標準ライブラリ拡充に向けた設計判断のため、Haskell の `UnkindPartition/tasty`、`UnkindPartition/tasty-golden`、および `well-typed/falsify` の一次ソースを調査し、現行 `emet`（`29f0789`）の `src/testing/`、`stdlib/Test*`、および型システム（精製型、GADTs、System Fω、行カインド `Row`、カインド多相）との差分を整理したものである。

調査の結果、`emet` は `TestTree`、LPT 並列スケジューラ、ワークスティーリング、バイナリ安全な Golden テスト、および Rose tree ベースの `Gen` をすでに備える一方、内部統合縮小（`SampleTree` と `Selective`）、`Property` 実行モナドまたは効果行、`Range a`、高階関数生成（`Fun` / `:->`）、`IsTest` / `Ingredient` プラグイン境界、ツリー局所オプション（`localOption` / `OptionSet`）、`WithResource` の遅延確保、`StateMachine` の `.emet` ブリッジ接続、ならびに LIA 精製型と GADT からの生成器導出が欠けていることが分かった。

未確認事項として、`falsify` 流 `SampleTree` を厳格評価言語の `emet` 上で遅延無限木（`Thunk`）として実装した際のメモリ割り当て量と LSP / CI 予算への実測影響は、実装時のベンチマークで計測する必要がある。

## 対象と基準版

| 対象 | リポジトリ | 確認コミット |
| --- | --- | --- |
| `tasty` | `UnkindPartition/tasty` | `0394c73e647834829e7f500c9dab0be3ff9e4f11` |
| `tasty-golden` | `UnkindPartition/tasty-golden` | `b07df68c7590f4121622b09e60fa6503bbe4d57b` |
| `falsify` | `well-typed/falsify` | `b102afdde0773c9ae924cf9d3bf938bc24a0979f` |
| `emet` | `tett23/emet` | `29f078947f778c8248f8f46d1c17e94de94e27ca` |

## 構成比較と関係図

```mermaid
flowchart TD
    subgraph Falsify["falsify（b102afd）"]
        ST["SampleTree（無限SplitMix木 + Minimal）"]
        GEN["Gen a = SampleTree -> (a, [SampleTree])"]
        SEL["Selective Gen（分岐側のみ縮小）"]
        PROP["Property' e a（Log/Discard/Deterministic）"]
        FN["Fun / :->（Claessen 2012 高階関数生成）"]
        ST --> GEN --> SEL --> PROP
        FN --> GEN
    end

    subgraph Tasty["tasty（0394c73）"]
        TT["TestTree（Single/Group/WithResource/After/PlusOptions/Ask）"]
        OPT["IsOption / OptionSet / EnvOptions"]
        RES["ResourceSpec（NotCreated->BeingCreated->Created 遅延確保）"]
        ING["Ingredient（TestReporter / TestManager）"]
        TT --> OPT
        TT --> RES
        TT --> ING
    end

    subgraph EmetNow["現行 emet（29f0789）"]
        ETT["TestTree（固定4バリアントと部分一致After）"]
        EGEN["Rose<T>（i64 Range、固定seed bind、1パス貪欲縮小）"]
        ELIA["Ty::Refined（LIAソルバ） + GADT + Kind::Row + Rank-N + プレネクス多相"]
    end

    Falsify -. "SampleTree + Selective + Fun + Discard" .-> EmetNow
    Tasty -. "localOption + Ingredient + 遅延WithResource" .-> EmetNow
```

図中、上 2 枠は一次ソースから観察した `falsify` および `tasty` の設計構造であり、点線は `emet` への取り込み対象（設計案）を表す。

## 詳細分析

### 1. `falsify` と現行 `emet` PBT の比較

| 観点 | `falsify`（`b102afd`） | 現行 `emet`（`29f0789`） | 設計上の示唆 |
| --- | --- | --- | --- |
| 生成と縮小の表現 | `SampleTree = SampleTree Sample SampleTree SampleTree \| Minimal` と `Gen a = SampleTree -> (a, [SampleTree])`（`SampleTree.hs:37-108`, `Internal/Generator.hs:67`） | `Rose<T>` と `Gen<T>`（`Fn(usize, u64) -> Rose<T>`、`src/testing/prop.rs:12-112, 192-270`） | `SampleTree` は値と縮小候補を同一の木で表現するため、`bind` 時の縮小破損や冗長再計算を防げる |
| モナド結合と独立縮小 | `Selective Gen` は到達枝のみ縮小し、`bindIntegral` / `perturb` は `encIntegerEliasG` 由来のレンズで右辺を独立縮小（`Internal/Generator.hs:74-111, 155-171`） | `Gen::bind` が固定 `right_seed` を渡すため外側の縮小時に右辺が連動縮小しにくい（`prop.rs:230-243`） | 依存ペア `(x : A, B x)` や `bindGen` で構造不変条件を保ったまま左辺および右辺を独立縮小できる |
| `Range` の設計 | GADT `Range a`（`Constant \| FromWordN Precision (WordN -> a) \| Smallest`）で `uniform`, `skewedBy`, `towards` を持つ（`Range.hs:46-359`） | `i64` 専用の `Constant \| Linear` のみ（`prop.rs:116-188`） | 任意型 `Range a` と `WordN` 精度制御により、`Nat`、`Int`、`Rat`、`Char` の境界と原点偏りを統一できる |
| `Property` と棄却と分類 | `Property' e a` が `discard`, `label`/`collect`, `testShrinking`, `runDeterministic`, `Final` 再実行, `ShrinkExplanation`（拒否候補と履歴ログ）を備える（`Internal/Property.hs:193-438`, `Internal/Driver.hs:119-497`） | `check_prop` / `shrink_rose` が最大 256 ステップの 1 パス貪欲縮小で `initial_value` と `shrunk_value` のみ返す（`prop.rs:387-462`）。`forAll` は 1 回サンプルのみ（`eval.rs:13507-13511`） | Emet のエフェクト行 `<Prop, Discard, Log, Rand, Fail \| e>` に写像することで `Property` 層とエフェクト多相関数テストを統一できる |
| 高階関数生成 | `data (:->)` と `Fun a b`、`class Function a`、`GFunction`（`ConcreteFun.hs:58-130`, `Internal/Generator/Function.hs:33-250`） | なし（`Prop.emet:1-24`） | Emet の GADT 上に直接 `:->` を定義し、高階関数とアロー法則のプロパティテストを可能にする |
| 状態機械テスト | （`tasty` / 別パッケージ担当） | `state_machine.rs` に逐次および 2 スレッド線形化検査があるが、`emet_bridge.rs:1112-1168` が未接続 | `.emet` 側ブリッジを並列線形化検査とトレース縮小（部分列削除と引数縮小）へ接続する |

### 2. `tasty` / `tasty-golden` と現行 `emet` ランナーの比較

| 観点 | `tasty`（`0394c73`）と `tasty-golden`（`b07df68`） | 現行 `emet`（`29f0789`） | 設計上の示唆 |
| --- | --- | --- | --- |
| `TestTree` と拡張性 | `IsTest` 型クラス、6 バリアント（`PlusTestOptions`, `AskOptions` 含む）、`Ingredient`（`TestReporter` / `TestManager`）（`Core.hs:68-137, 357-380`, `Ingredients.hs:75-161`） | 固定 4 バリアント（`SingleTest`, `Group`, `WithResource`, `After`、`tree.rs:203-222`）と固定 3 出力形式（`Human`, `Json`, `Ai`） | `IsTest` と `TestReporter` 相当を解放し、`Prop`、`Exhaustive`、`Golden`、および利用者のカスタムテストを統一表現で扱う |
| オプション体系 | `IsOption`, `OptionSet`, `localOption`, `adjustOption`, 環境変数 `getEnvOptions`（`Options.hs:46-150`, `Options/Env.hs:32-55`） | `TestConfig` のみでツリー局所上書き不可、`--timeout` CLI フラグも未露出（`mod.rs:50-66`） | サブツリー単位のシード、試行回数、タイムアウト、Golden 受諾切替を `localOption` で付与可能にする |
| 資源寿命と依存関係 | `WithResource` をフィルタ後に `NotCreated -> BeingCreated -> Created` で遅延初期化し、全 `Finalizer` 完了を待機。`After` は `Expr`（AWK/ERE）と循環検査を持つ（`Run.hs:153-181, 326-667`） | `flatten_test_tree` が `-p` フィルタ前に `spec.acquire` を即時実行（`tree.rs:417-422, 500-516`）。`After` は単一文字列部分一致のみ（`runner.rs:424-427`） | フィルタ後の遅延初期化へ改め、複数 `-p` の `And` 結合および型安全またはパターン式 `After` を備える |
| Golden テスト | `--accept`、`--no-create`、`SizeCutoff`、`DeleteOutputFile` をサポート（`Golden/Internal.hs:20-180`） | `DeterministicSandbox` のみに制限され、`--accept` 更新が未接続（`emet_bridge.rs:913-1028`） | `--accept` / `--no-create` オプション連携を追加する |

### 3. Emet 固有の型システムを前提とした設計上の強み

1. **精製型（`Ty::Refined`）と LIA ソルバ（`src/typesys.rs:2, 800-804`）による静的領域抽出**：`{ x : Int \| lo <= x && x <= hi }` のような精製型は、型レベルの線形制約から直接 `Range` の上下限を抽出して生成器を構成でき、一般述語に対しては `Discard` 境界と組み合わせて不変条件を満たす縮小のみを通せる。
2. **GADTs、カインド多相（[ADR 0078](../adr/0078-prenex-kind-polymorphism.md)）、System Fω（[ADR 0076](../adr/0076-add-rank-n-types-and-type-operators.md)）の活用**：`data (:->) a b` による高階関数表現およびインデックス制約付き GADT（例：`Vec n a`、`Fin n`）に対し、到達可能なコンストラクタだけを単一化して `Selective` で組む生成と縮小を設計できる。
3. **行カインド `Row`（[ADR 0077](../adr/0077-row-kind-and-row-parameterized-types.md)）によるエフェクト多相テスト**：現行 `Test.emet` は `<Fail, Rand, Trace>` とホストエフェクトの文字列分岐でテスト種別を固定しているが、`Row` パラメータを持つ `TestTree` / `withResource` / `Property` を用いることで、任意のエフェクト行 `<\|e>` をハンドラで放電してテストツリーへ埋め込む表現を型安全に統一できる。

## 参考文献

- `UnkindPartition/tasty` (`0394c73e647834829e7f500c9dab0be3ff9e4f11`), `core/Test/Tasty/{Core,Ingredients,Options,Run,Parallel,Patterns}.hs`, `core/Test/Tasty/Options/{Core,Env}.hs`, `core/Test/Tasty/Ingredients/ConsoleReporter.hs`
- `UnkindPartition/tasty-golden` (`b07df68c7590f4121622b09e60fa6503bbe4d57b`), `Test/Tasty/Golden.hs`, `Test/Tasty/Golden/{Advanced,Internal}.hs`
- `well-typed/falsify` (`b102afdde0773c9ae924cf9d3bf938bc24a0979f`), `src/Test/Falsify/{SampleTree,Range}.hs`, `src/Test/Falsify/Internal/{Generator,Generator/Shrinking,Generator/Precision,Generator/Function,Property,Shrinking,Driver,Search,Range,Fun}.hs`, `src/Data/Falsify/ConcreteFun.hs`
- `tett23/emet` (`29f078947f778c8248f8f46d1c17e94de94e27ca`), `src/testing/{prop,exhaustive,state_machine,tree,runner,golden,doc,mod,emet_bridge}.rs`, `stdlib/Test.emet`, `stdlib/Test/*.emet`, `src/typesys.rs`, `src/eval.rs`
- [ADR 0008: 統合テストライブラリと並列テストランナー](../adr/0008-integrated-testing-library-and-parallel-runner.md)
- [ADR 0076: System Fω の型（ランク N の全称型と型演算子）を入れる](../adr/0076-add-rank-n-types-and-type-operators.md)
- [ADR 0077: 行のカインドと、行をパラメータに取る型](../adr/0077-row-kind-and-row-parameterized-types.md)
- [ADR 0078: 宣言の先頭で量化するカインド多相](../adr/0078-prenex-kind-polymorphism.md)
