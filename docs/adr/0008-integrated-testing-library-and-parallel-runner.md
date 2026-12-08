# ADR 0008: 本体統合の標準テストライブラリ、`emet test`、およびバイナリ実行履歴最適化

Status: superseded [{"part":"実装すること","by":["docs/adr/0009-sandbox-path-containment-and-recursion-bounds.md","docs/adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md"],"kind":"supplement","note":"純粋テスト区分FS境界強化と実タイムアウトおよび並列状態機械出力照合を追加"}]

## 文脈

`emet` の品質を言語実装の初期段階から体系的に検証するため、単体テスト、BDD（Behavior-Driven Development、振る舞い駆動開発）、網羅的および乱数ベースのプロパティベーステスト（PBT: Property-Based Testing）、ゴールデンファイル比較テスト、ならびにドキュメント埋め込みテスト（`-- >>>`）を統合した標準テストライブラリが必要である。
また `emet test` はマルチスレッドで並列実行し、過去の実行時間ログからテスト分割を自動最適化する要件を持ち、あわせてエフェクト許容規則、保存形式、および可読化コマンドの方針を確定する必要がある。

## 調査した事項

- Haskell のテストライブラリ群を調査し（[testing-library-specification.md](../research/testing-library-specification.md)）、次の設計要素を抽出した。
  - `UnkindPartition/tasty`：`TestTree`、`SingleTest`、`testGroup`、`WithResource`、`ResourceSpec`、`After`、`IsTest`、`IsOption`、および `StatusMap` と `ConsoleReporter` による並列実行かつ木構造順の決定論的出力。
  - `HUnit` と `Hspec`：期待値と実測値を対比する基本表明、`describe` と `it` による階層記述 DSL、ならびに `before` と `around` フック。
  - `Hedgehog` と `QuickCheck`：遅延ローズツリーによる統合シュリンク、`Range`（`origin`, `linear`, `linearFrom`, `constant`, `constantFrom`, `bounds`）による範囲と縮小原点明示、`sequential` と `parallel` 状態機械検証、ならびに `Arbitrary` 風の導出支援。
  - `SmallCheck` と `rudymatela/leancheck`：`Listable` とサイズ階層列（`tiers`、`cons0` から `cons5` 等）による決定論的網羅列挙（`holds`, `fails`, `counterExample`）。
  - `UnkindPartition/tasty-golden`：`goldenVsFile` や `goldenVsStringDiff` 等のバイナリ安全比較、および `--accept`、`--no-create`、`--size-cutoff`、`--delete-output`（`never`, `onpass`, `always`）。
  - `doctest`（および `tett23/golem` の `extensions/*.emet`）：`-- >>>` と複数行 `:{` および `:}` ブロックの抽出検証。
- 仕様調整の結果、以下の方針を確定した。
  1. 標準テストライブラリは外部プラグインではなく **`emet` 本体のツールチェーンへ統合**する。
  2. エフェクト許容規則は **案 A（`<Fail, Rand, Trace>` の 2 階層厳格分離）と決定論的サンドボックスハンドラの組み合わせ（案 A＋サンドボックス）** を採る。
  3. `doctest` の失敗時は **`peg-hs` CST からの位置情報と周辺コード抜粋および差分をユーザーにとって最もわかりやすい形で表示**する。
  4. `test-timings` は **案 T2（`target/emet/test-timings.bin` 等のバイナリキャッシュ）** を採用し、**人間可読形式および JSON 形式（`--format json`）で表示する `emet test timings` コマンド**を設ける。
  5. 自動分割の詳細パラメータと、TLA+ または Lean 4 で検証するワークスティーリングの不変条件契約は、**しばらく実装を進めて挙動を確かめてから確定**する。

## 実装すること

1. **本体統合 `Test` 標準モジュール群と共通 `TestTree`**：
   - `Test`、`Test.Assert`、`Test.Spec`、`Test.Prop`、`Test.Prop.Exhaustive`、`Test.Prop.StateMachine`、`Test.Golden`、および `Test.Doc` を本体ツールチェーンへ統合する。
   - すべてのテストパラダイムを単一の `TestTree` 中間表現へ正規化し、一意の `test_id`、パターンフィルタ（`-p`）、依存エッジ、および共有リソース寿命管理を統一的に扱う。
2. **案 A＋サンドボックス方式のエフェクト境界**：
   - 標準テスト（`it`, `prop`, `exhaustive`）の型は [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) に基づき `<Fail, Rand, Trace>` に限定する。
   - ファイルや時刻を扱う単体およびプロパティテストにはランナー既定の決定論的サンドボックスハンドラ（仮想ファイルシステムや仮想時計）を束縛し、生のホスト OS リソースに触れるテストは `itHost` や `goldenVsFile` 等へ型レベルで分離する。
3. **わかりやすい `doctest`（`-- >>>`）抽出と診断表示**：`peg-hs` の CST から `-- >>>` と `:{` / `:}` を抽出し、失敗時はソースファイルパス、行番号、周辺コード抜粋、入力式、期待出力、実測出力、および色や構造に対応した差分を表示する。
4. **バイナリ `test-timings`（案 T2）と `emet test timings` コマンド**：
   - 実行時間ログ（`test_id`、`last_duration_us`、`ema_duration_us`、`sample_count`、`last_outcome`、`updated_at_epoch_s`）を `target/emet/test-timings.bin` へ読み書きし、指数移動平均（`ema_duration_us`）を用いて重み付き LPT（Longest Processing Time First、最長処理時間優先）整列でマルチスレッド（`-j`）へ分配する。
   - 未知テストには同モジュール中央値または保守的既定値を割り当て、失敗やタイムアウトで `ema_duration_us` を歪めない更新規則を設ける。
   - `--no-history`（読み書き無効化）および `--timings-read-only`（更新抑制）に加え、バイナリキャッシュの内容を人間可読な表または JSON（`--format json`）へ変換表示する `emet test timings` サブコマンドを実装する。
5. **決定的出力、シード再現性、および一括報告**：[ADR 0005](0005-diagnostic-principles-and-explain.md) の原則に従い、並列実行順によらず `TestTree` 定義順で結果を報告し、失敗が複数あっても 1 件目で止めずに全テストを実行し、各プロパティテストのシードをルート `--seed` と `test_id` のハッシュから決定論的に導出する。

## 実装しないこと

- テキスト JSON や JSONL ファイルを正本とするテストタイミング永続形式（バイナリを正本とし、可読化は `emet test timings` で担う）。
- 微小テストバッチ結合閾値や TLA+ または Lean 4 向けワークスティーリング厳密不変条件の先行固定（初期実装の運用結果を見て後続 ADR で確定する）。

## 不変条件

- I1: 標準テスト API（`it`, `prop`, `exhaustive`）に生のホストエフェクト（`File`, `Net` 等）を含む関数をサンドボックスハンドラなしで渡した場合、コンパイル時エラーになる。
- I2: ワーカースレッド数（`-j 1` から `-j N`）および `test-timings` の有無や内容を変えても、`TestTree` 定義順のレポート順と同一 `--seed` 下の各プロパティテスト入力系列は変化しない。
- I3: `emet test timings --format json` が出力する JSON と実際の `target/emet/test-timings.bin` 記録内容（`test_id`、所要時間、回数、結果）は完全に一致し、タイミングファイルが空または未存在でも `emet test` 自体は失敗しない。
- I4: `TestTree` に複数の独立した失敗が含まれる場合、最初の失敗でテストスイート実行を打ち切らず、全選択対象テストの結果を終了コード 1 とともに報告する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 生の `<File>` を要求する関数を `it` に直接渡す | 型エラーとしてコンパイル時に拒否される | I1 |
| サンドボックスハンドラ配下で仮想ファイルを読む 2 つの並列テスト | 互いに干渉せず並列実行に成功する | I1 |
| 同一テストスイートと `--seed 42` を `-j 1` と `-j 8` で実行（履歴有無も変更） | テスト実行ログ順と出力結果および生成乱数系列が一致する | I2 |
| `target/emet/test-timings.bin` 未存在時の初回 `emet test` 実行 | エラーにならず実行完了し新規バイナリログが生成される | I3 |
| `emet test timings` と `emet test timings --format json` | バイナリログ内容を人間可読表および JSON Lines または JSON 配列として出力する | I3 |
| 3 件のテストのうち 1 件目と 3 件目が失敗するスイート | 3 件とも実行され 2 件の失敗を木順で報告し終了コード 1 を返す | I4 |

## 受けいれ条件

- A1: `Test`、`Test.Assert`、`Test.Spec`、`Test.Prop`、`Test.Prop.Exhaustive`、`Test.Golden`、`Test.Doc`（`-- >>>`）が `emet test` から単一 `TestTree` として並列実行できる。
- A2: 失敗した `-- >>>` テストで、元ファイル名、コメント行番号、コード抜粋、入力式、期待値、実測値および差分が出力される。
- A3: `target/emet/test-timings.bin` を用いた LPT スケジューリング、`--no-history`、ならびに `emet test timings [--format human|json]` が動作する。

## テスト設計

- 単体テストおよび結合テストを以下の命名で実装する。
  - `ADR 0008 I1: 標準テストへの生ホストエフェクト混入をコンパイル時に拒否する`
  - `ADR 0008 I2: スレッド数と過去ログ有無に関わらず出力順と乱数シードが再現する`
  - `ADR 0008 I3: バイナリタイミングログ未存在時実行と timings 可読および JSON 出力が一致する`
  - `ADR 0008 I4: 複数失敗時に途中停止せず全テスト結果をまとめて報告する`
  - `ADR 0008 A1: 全テスト種別を統合TestTreeとして emet test で並列実行できる`
  - `ADR 0008 A2: doctest 失敗時にファイル位置とコード抜粋と差分をわかりやすく表示する`
  - `ADR 0008 A3: バイナリ履歴を使ったLPT配分と emet test timings を検証する`

## トレードオフ

- 案 A＋サンドボックスによりテスト記述の厳格さと並列安全性を両立できるが、生の OS 挙動を確かめる結合テストでは専用 API（`itHost` 等）の選択が必要になる。
- バイナリ形式（案 T2）を正本とすることで大規模スイートの読み書きを高速化し `target/` に集約できる一方、人間が内容を見るためには必ず `emet test timings` コマンドを介する必要がある。

## 参考文献

- [testing-library-specification.md](../research/testing-library-specification.md)
- [cli-specification-proposal.md](../research/cli-specification-proposal.md)
- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)
- [ADR 0005](0005-diagnostic-principles-and-explain.md)
- [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md)
