# ADR 0094: テストランナーの自動分割閾値とワークスティーリングの不変条件を確定する

Status: accepted-pending

## 文脈

`emet test` の並列テストランナーは [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) と [ADR 0014](0014-test-runner-timeout-ci-pinning-and-formal-guards.md) によって導入され、過去の実行時間履歴 `target/emet/test-timings.bin` に基づく重み付き LPT（Longest Processing Time First）スケジューリング、ワークスティーリング、および実行時タイムアウトを備えている。
しかし、微小テストをまとめて実行するチャンク結合の閾値と、ワークスティーリングを含むスケジューラの形式不変条件の確定は、実装と挙動の観察後に決める方針として [docs/roadmap.md](../roadmap.md#L43) の未決事項に残されていた。
テストランナーと形式モデルの実装が安定した現在の状況を踏まえ、自動分割パラメータとワークスティーリング不変条件を確定する。

## 調査した事項

[src/testing/runner.rs](../../src/testing/runner.rs#L542-L763) と [src/timings.rs](../../src/timings.rs#L12-L24) を調査し、現行のスケジューラと実行時間推定の実装を確認した。
[src/timings.rs](../../src/timings.rs#L15-L24) では、未計測テストの既定推定時間 `DEFAULT_UNKNOWN_DURATION_US = 10_000`（10 ms）、EMA 平滑化係数 `alpha = 0.3`（`EMA_ALPHA_NUM = 3`, `EMA_ALPHA_DEN = 10`）、およびスパイク抑制上限 `SPIKE_CLAMP_FACTOR = 4` が定義されている。
[src/testing/runner.rs](../../src/testing/runner.rs#L121-L143) の `TestConfig::default()` は、ワーカー数 `jobs` を `std::thread::available_parallelism()` の値（取得失敗時は `4`、下限 `1`）に設定し、[src/testing/runner.rs](../../src/testing/runner.rs#L570) の `execute_dag` は実行時に `jobs` を `1..=n` の範囲へ丸めている。

スケジューラの配分と奪取については、[src/testing/runner.rs](../../src/testing/runner.rs#L582-L596) で初期レディ集合を `sort_lpt`（推定時間降順、同率は `test_id` 昇順）で整列し、現在の推定負荷 `worker_loads[w]` が最小（同率は最小 `worker_id`）のワーカーキューへ `push_back` している。
また、[src/testing/runner.rs](../../src/testing/runner.rs#L751-L763) の `pop_or_steal` は、自身のキュー先頭を `pop_front` で取り出し、空のときは空でない他ワーカーのうちキュー長 `q.len()` が最大のワーカーから先頭（最重項目）を `pop_front` で奪う構造になっている。
一方で、現在は 1 件のテスト単位でキューへ積んでおり、微小テストを束ねるチャンク結合ロジックは未実装である。

[formal/TestScheduler.tla](../../formal/TestScheduler.tla#L19-L118) も確認した。
現行の TLA+ 仕様は単一の共有列 `pending` に対する `Dispatch(w)`、`Finish(w, outcome, dur)`、`Timeout(w, dur)`、ならびに性質 `NoLostTests`、`DeterministicResults`、`TimingsSafeOnTimeout`、`TimeoutReleasesWorker`、および `TimeoutTerminates` を検査しており、ワーカーごとのローカルデキュー、チャンク分割、および `Steal` 遷移はまだモデル化されていない。

## 実装すること

### 1. 微小テストの自動チャンク結合パラメータと境界制約

[src/testing/runner.rs](../../src/testing/runner.rs) に、初期レディ集合の LPT 整列後に適用するチャンク結合パスと次の定数を導入する。

- `MICRO_TEST_THRESHOLD_US: u64 = 1_000`（1 ms）：推定所要時間 `estimates[idx]` が `1_000` us 未満のテストを微小テストとする。
- `CHUNK_TARGET_US: u64 = 5_000`（5 ms）：1 チャンク内のテスト推定時間の合計上限を `5_000` us とする。
- `CHUNK_MAX_TESTS: usize = 32`：1 チャンクに含める最大テスト件数を `32` 件とする。

チャンク結合では、まず LPT 整列後の初期レディ集合において、以下の非結合条件に該当するテストおよび `estimates[idx] >= MICRO_TEST_THRESHOLD_US` のテストを単独チャンク（サイズ `1`）として切り出す。
残る結合対象の微小テストは、互換キー `(resource_scopes, lazy_scopes_by_test, timeout_ms)`（それぞれ `FlattenedTest.resource_scopes`、`FlattenedSuite.lazy_scopes_by_test[idx]`、および `options_by_test[idx].timeout_ms().or(config.timeout_ms)`）で定義する互換バケットごとに LPT 順を保ったまま振り分け、各バケット内の先頭から順に貪欲結合を適用する。
具体的には、現在組み立て中のチャンクへ次のテストを加えたときに合計推定時間が `CHUNK_TARGET_US` 以下かつ件数が `CHUNK_MAX_TESTS` 以下であれば同チャンクへ追加し、どちらかを超える場合は新しいチャンクを開始する（LPT 整列後のバケット単位貪欲結合）。

なお、次の 3 条件のいずれかに該当するテスト同士は同じチャンクへ束ねず、依存関係やホスト作用を持つテストは単独チャンクとする。

1. `After` 依存関係（`!dag.deps_of[idx].is_empty() || !dag.dependents_of[idx].is_empty()`）を持つテスト。
2. エフェクト区分が `TestEffectClass::HostEffects` であるテスト。
3. `resource_scopes`、`lazy_scopes_by_test`、または実効タイムアウト値（`timeout_ms`）が異なるテスト（`FlattenedTest` に親グループを表す別フィールドは無く、親グループ由来の共有状態やタイムアウト境界はこの互換キーにより区別される）。

また、チャンク内の各テストは失敗分離を保つため、実行ループ内で 1 テストごとに独立して `run_single_test` を呼び出して実行する。
したがって、チャンク内の 1 件で失敗、パニック、またはタイムアウトが発生しても同チャンクの残りのテストを省略せず実行し、それぞれの結果を `st.results[idx]` へ個別に記録する。

### 2. チャンク単位 LPT 配分とワークスティーリング規則

`worker_queues` の要素型を単一テスト添字 `usize` から実行チャンク `TestChunk`（テスト添字列 `Vec<usize>` と合計推定時間 `u64`）へ拡張する。
初期レディ集合から構築したチャンク列を、チャンク合計推定時間の降順（同率は先頭テストの `test_id` 昇順）で整列し、現在の総推定負荷が最小のワーカーキュー（同率は最小 `worker_id`）へ順に `push_back` する。

`pop_or_steal` では、自身のデキューが空のワーカー `worker_id` が、空でない他ワーカーのうち残チャンク数 `q.len()` が最大（同率は最小 `worker_id`）の被害者キューから先頭（最も重いチャンク）を `pop_front` で奪う。
なお、現行の [src/testing/runner.rs](../../src/testing/runner.rs#L760) は `.max_by_key(|(_, q)| q.len())` を用いて同率時に末尾の最大 `worker_id` を選択しているため、最小 `worker_id` で決定的にタイブレークするよう `.max_by_key(|(id, q)| (q.len(), std::cmp::Reverse(*id)))` へ改める。
チャンク内で実行された各テストの完了時には、従来どおりテスト単位で `resource_remaining` と `lazy_remaining` の減算、解放処理、および後続 `After` 依存テストの起床を行う。

### 3. `formal/TestScheduler.tla` へのワークスティーリング不変条件の追加

[formal/TestScheduler.tla](../../formal/TestScheduler.tla)（および [formal/TestScheduler.cfg](../../formal/TestScheduler.cfg)）を更新し、ワーカーごとのキュー `queues[w]`（チャンクの列）、チャンク単位ディスパッチ、および `Steal(w, victim)` 遷移を追加する。
チャンク内の逐次実行をモデル化するため、`running[w]` は単一のテスト ID または `"idle"` から実行中チャンクの残りテスト列 `Seq(Tests)`（空列 `<<>>` が `"idle"`、先頭 `Head(running[w])` が現在実行中のテスト）へ改め、`Finish` および `Timeout` は `Head(running[w])` の結果を記録して `running'[w] = Tail(running[w])` へ進める。

既存の性質のうち、[tests/adr0006.rs](../../tests/adr0006.rs#L779) と [tests/adr0015.rs](../../tests/adr0015.rs#L277) が検査する `NoLostTests` および [tests/adr0014.rs](../../tests/adr0014.rs#L299-L323) が検査する既存活性性質 `TimeoutTerminates`（`<>AllDone`、および `DeterministicResults`、`TimingsSafeOnTimeout`、`TimeoutReleasesWorker`）はそのまま保持し、`AllDone` を `\A w \in Workers : Len(queues[w]) = 0 /\ running[w] = <<>>` へ更新したうえでスティーリング導入後に再検証する。
あわせて、チャンク実行回数追跡（`exec_count[t]`）と次の安全不変条件を新規に追加して TLC で検証する。

- `DisjointQueuesAndRunning`: 実行中（`running[w]`）および各ワーカーキュー（`queues[w]`）内のテスト集合が互いに交差せず、未実行テストの重複配分が存在しないこと。
- `NoLostOrDuplicateTests`: 既存の `NoLostTests` に加えて、任意の状態で各テストの実行回数が 1 回以下（`exec_count[t] <= 1`）であり、`AllDone` 到達時点で全テストがちょうど 1 回実行され結果が確定していること。
- `TimeoutTerminates`（既存活性性質の保持と再検証）: チャンク単位実行・スティーリング・タイムアウトが混在しても必ず `AllDone` へ到達すること。

### 4. ロードマップと仕様書の更新

実装時に [docs/roadmap.md](../roadmap.md#L43) の未決事項から「テスト自動分割パラメータとワークスティーリングの不変条件」を削除し、確定した定数と不変条件を [docs/specifications.md](../specifications.md) へ反映する。

## 実装しないこと

- 実行中にチャンクを動的に再分割するワークスプリッティング機構（チャンクは初期配分時に上限 `5_000` us および `32` 件で十分に小さく保たれるため導入しない）。
- ロックフリー Chase-Lev デキューへのデータ構造置き換え（スケジューラ全体のクリティカルセクションはテスト実行時間に比べ極小であり、`Mutex<SchedulerState>` と `Condvar` による決定論的同期を維持する）。
- `After` 依存で後からレディになったテスト同士の事後チャンク再結合（依存解放時は単体チャンクとしてワーカーキューへ積む）。

## 型とデータ構造

[src/testing/runner.rs](../../src/testing/runner.rs) の `SchedulerState` をチャンク単位へ改める。

```rust
pub const MICRO_TEST_THRESHOLD_US: u64 = 1_000;
pub const CHUNK_TARGET_US: u64 = 5_000;
pub const CHUNK_MAX_TESTS: usize = 32;

struct TestChunk {
    indices: Vec<usize>,
    estimated_us: u64,
}

struct SchedulerState {
    worker_queues: Vec<VecDeque<TestChunk>>,
    remaining_deps: Vec<usize>,
    results: Vec<Option<TestCaseResult>>,
    remaining_tests: usize,
    resource_remaining: Vec<usize>,
    lazy_remaining: Vec<usize>,
    done: bool,
}
```

## 不変条件

- I1: チャンク結合は推定時間 `MICRO_TEST_THRESHOLD_US`（`1_000` us）未満かつ `After` 依存を持たない `PureDeterministic` テストで、同一の `resource_scopes`、`lazy_scopes_by_test`、および `timeout_ms` を持つ互換バケット群に対してのみ行われ、各チャンクの合計推定時間は `CHUNK_TARGET_US`（`5_000` us）以下、件数は `CHUNK_MAX_TESTS`（`32` 件）以下であり、チャンク内の一部の失敗やタイムアウトによって残りのテストがスキップされない。
- I2: 任意の `jobs >= 1`、任意のスティーリング発生順、およびタイムアウト発生下において、すべての選択テストは重複や欠落なくちょうど 1 回ずつ完了して `TestTree` 定義順で報告され、`formal/TestScheduler.tla` の `NoLostTests`、`DisjointQueuesAndRunning`、`NoLostOrDuplicateTests`、および `TimeoutTerminates` が成り立つ。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| テスト数 `0` 件の空 `TestTree` | チャンク `0` 件で正常終了し、未消費リソースが解放される | I1, I2 |
| 推定 `100` us の同一スコープ純粋テスト `33` 件 | `32` 件（`3_200` us）と `1` 件（`100` us）の 2 チャンクに分割され全 33 件実行される | I1 |
| 推定 `999` us テストと `1_000` us テスト、および `After` や `HostEffects` や別リソースを持つテストの混在 | `1_000` us テスト、`After` 関連、`HostEffects`、異種リソースのテストは単独チャンクに保たれる | I1 |
| 1 チャンクの先頭テストが失敗またはタイムアウトする入力と、偏った負荷での `-j 1` 対 `-j 4` 実行 | 同チャンクの残りテストも実行され、スティーリング経由でも全結果が `TestTree` 順で一致する | I1, I2 |

## 受けいれ条件

- A1: [src/testing/runner.rs](../../src/testing/runner.rs) にチャンク結合定数と分割関数およびチャンク対応 `pop_or_steal` が実装され、[formal/TestScheduler.tla](../../formal/TestScheduler.tla) の TLC モデル検査、`tests/adr0094.rs`、および既存テスト全件が通過し、[docs/roadmap.md](../roadmap.md) と [docs/specifications.md](../specifications.md) が更新される。

## テスト設計

- `tests/adr0094.rs` に次のテストを追加する。
  - `adr0094_i1_micro_test_chunking_bounds_and_isolation`: `999` us / `1_000` us 境界、`32` / `33` 件境界、`5_000` us 上限、`After` / `HostEffects` / 異種リソース非結合、およびチャンク内失敗時の後続テスト完走を検証する。
  - `adr0094_i2_work_stealing_completes_all_tests_once`: 重いテストと多数のチャンクが偏在するスイートを `-j 1` から `-j 8` で実行し、全件 1 回実行、スティーリング動作、および `TestTree` 定義順の一致を検証する。
  - `adr0094_a1_tla_work_stealing_and_docs_aligned`: [formal/TestScheduler.tla](../../formal/TestScheduler.tla) および `.cfg` の定義と不変条件（`NoLostTests`, `DisjointQueuesAndRunning`, `NoLostOrDuplicateTests`, `TimeoutTerminates`）が実装定数および仕様書と一致することを検証する。

## トレードオフ

- `MICRO_TEST_THRESHOLD_US = 1_000`、`CHUNK_TARGET_US = 5_000`、`CHUNK_MAX_TESTS = 32` を固定することで、1 チャンクあたりの最大遅延を 5 ms 程度に抑えつつロック取得と条件変数通知の回数を最大 32 分の 1 に削減できる一方、未知テストは既定見積 `10_000` us のため初回実行では結合されず 2 回目以降の `test-timings.bin` 蓄積後に最適化が効く。
- チャンクを 1 回のスティーリング単位とすることで `pop_or_steal` の回数を減らせる反面、実際の実行時間が推定を大きく上回る微小テストが 32 件固まった場合はそのチャンク完了まで最長末尾が少し延びる可能性がある。

## 参考文献

- [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)
- [ADR 0014](0014-test-runner-timeout-ci-pinning-and-formal-guards.md)
- [標準テストライブラリの仕様調査](../research/testing-library-specification.md#L196-L219)
- [emet のロードマップ](../roadmap.md#L43)
- [src/testing/runner.rs](../../src/testing/runner.rs#L542-L763)
- [src/timings.rs](../../src/timings.rs#L12-L24)
- [formal/TestScheduler.tla](../../formal/TestScheduler.tla)
