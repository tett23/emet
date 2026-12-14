# ADR 0015: PR 時形式検証実行、夜間定期検証、および失敗時 Issue 自動起票の CI 運用

Status: superseded [{"part":"夜間の失敗の Issue の起票 (I3)","by":["docs/adr/0083-report-scheduled-ci-failures-in-issues.md"],"kind":"replace"}]

## 文脈

[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) および是正 ADR 群（[ADR 0009](0009-sandbox-path-containment-and-recursion-bounds.md)〜[ADR 0014](0014-test-runner-timeout-ci-pinning-and-formal-guards.md)）により、`formal/` 配下に Lean 4 証明群と TLA+ 状態機械仕様群が配置される。
現状の [.github/workflows/ci.yml](../../.github/workflows/ci.yml) は Lean 4 証明検査と TLA+ モデル検査を実行しておらず、一方で変更のたびに `push` でも重い全モデル探索を実行すると CI 資源を圧迫する。
そのため、プルリクエスト時のみ形式検証ゲートを実行し、マージ後は夜間スケジュール実行で継続監視しつつ失敗時に自動で GitHub Issue を起票する運用を確立する。

## 調査した事項

- 本リポジトリのローカル環境および公式配布仕様を確認し、Lean 4 は `lean --version` が `4.7.0` であり、`lean-toolchain` ファイル（`leanprover/lean4:v4.7.0`）と `elan` によって CI とローカルの版を一致させられることを確認した。
- TLA+ のコマンドライン検査器（`tla2tools.jar`）は Java ランタイム上で `tlc2.TLC` としてヘッドレス実行でき、対象 `.tla` モジュールごとに有限状態モデル設定 `.cfg` を添えて CI で実行できることを確認した。
- 既存の `scripts/ci/classify-changes.sh` は文書のみの変更時に `docs_only=true` を出力するため、形式検証ワークフローでも同じ判定器を用いて文書限定プルリクエスト時の不要な再計算を省略できることを確認した。

## 実装すること

1. **Lean 4 と TLA+ モデルの版固定と設定整備**：
   - リポジトリルートに `lean-toolchain`（`leanprover/lean4:v4.7.0`）を配置する。
   - `formal/` 配下の各 `.tla` 仕様に対応する有界検査設定 `.cfg`（最小でも [formal/TestScheduler.tla](../../formal/TestScheduler.tla) に対する `formal/TestScheduler.cfg`）を配置し、CI から `tlc2.TLC` を直接呼び出せる構成にする。
2. **PR 実行および夜間実行ワークフロー（`.github/workflows/formal.yml`）**：
   - トリガは `pull_request`、`schedule`（毎日 JST 03:00 に相当する `0 18 * * *`）、および手動実行用 `workflow_dispatch` のみとし、`push` イベントでは起動しない。
   - `pull_request` では `scripts/ci/classify-changes.sh` で `docs_only=true` の場合に実行を省略し、コードまたは `formal/` が変更された場合に全 `formal/*.lean` に対する `sorry` と `admit` の禁止検査、Lean 4 型検査、および設定済み全 `formal/*.tla` の TLC モデル検査を実行する。
   - 夜間 `schedule` および `workflow_dispatch` では無条件で全 Lean 4 証明と全 TLA+ モデル検査を実行する。
   - TLA+ ツールとツールチェーンの取得は、コミット SHA 固定されたアクションまたは公式リリースの固定バージョンおよび SHA-256 チェックサム検証のみで行う。
3. **夜間失敗時の自動 GitHub Issue 起票**：
   - ワークフロー全体の既定権限を `permissions: contents: read` とし、夜間実行ジョブが失敗した場合にのみ起動する後続ジョブ（`if: failure() && github.event_name == 'schedule'`）に限定して `issues: write` 権限を与える。
   - 失敗時は既存の未解決ラベル付き Issue（`formal-verification-failure`）の有無を `gh issue list` で確認し、重複があれば該当 Issue へ実行 URL 付きで追記コメントし、無ければ失敗ジョブの概要と実行ログ URL を含む Issue を `gh issue create` で自動起票する。

## 実装しないこと

- `main` への `push` イベントを契機とした形式検証ジョブの重複実行。
- 無制限状態空間のままの TLA+ 探索（CI と夜間実行では有限定数を設定した `.cfg` で決定的時間に完了させる）。

## 不変条件

- I1: `.github/workflows/formal.yml` は `pull_request`、`schedule`、および `workflow_dispatch` のみをトリガに持ち、`push` トリガを持たない。
- I2: `pull_request` 実行において `docs_only != 'true'` のとき、`formal/` 配下の全 `.lean` ファイルについて `sorry` / `admit` 不在検査と型検査が実行され、`.cfg` を持つ全 `.tla` ファイルについて TLC モデル検査が実行される。
- I3: 夜間失敗時の Issue 起票ジョブは `github.event_name == 'schedule'` かつ失敗時のみ発火し、既存のオープンな `formal-verification-failure` Issue がある場合は重複起票せず既存 Issue へ通知する。
- I4: ワークフロー内の全外部アクションはフルコミット SHA で固定され、`tla2tools.jar` の取得時は固定 SHA-256 ダイジェスト検証を通過しない限り実行されない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| コード変更を含む `pull_request` イベントと `docs_only=true` の `pull_request` イベント | 前者は Lean 4 と TLC 検査を実行し後者は省略し、`push` イベントでは発火しない | I1, I2 |
| `sorry` を含まない全 `formal/*.lean` と設定済み `formal/*.tla` | `sorry`/`admit` 検査、`lean` 検査、および `tlc2.TLC` 検査がすべて終了コード 0 で通る | I2 |
| 夜間スケジュール失敗時に同種オープン Issue が 0 件のときと 1 件以上のとき | 0 件なら新規 Issue を作成し、既に存在するなら既存 Issue へコメントして重複起票しない | I3 |
| 外部ツールダウンロードのチェックサム検証設定とワークフロー構文 | 固定 SHA と SHA-256 検証が設定され検証失敗時は実行を中断する | I4 |

## 受けいれ条件

- A1: `.github/workflows/formal.yml` と `lean-toolchain` と `formal/TestScheduler.cfg` が追加され、PR 時実行、夜間定期実行、および失敗時 Issue 自動起票ロジックが構文およびドライラン検査を通過する。
- A2: ローカル環境および CI スクリプトにおいて `formal/*.lean` の全ファイル型検査と `formal/TestScheduler.tla` の TLC 検査が通る。
- A3: 自動 Issue 起票ロジックの重複抑止分岐と `classify-changes` 連携がテストまたは検証スクリプトで確認される。

## テスト設計

- 単体検証スクリプトおよび結合テストを以下の命名で実装する。
  - `ADR 0015 I1: formalワークフローがpushトリガを持たずPRと夜間scheduleのみを持つ`
  - `ADR 0015 I2: PRと夜間でLean4のsorry不在検査とTLC検査が全対象で実行される`
  - `ADR 0015 I3: 夜間失敗時のIssue作成が重複を検査して既存Issueへ追記する`
  - `ADR 0015 I4: 外部アクションSHAとtla2toolsのSHA256ダイジェスト固定を検証する`
  - `ADR 0015 A1: formalワークフロー構文とlean_toolchainとTestScheduler_cfgが整合する`
  - `ADR 0015 A2: ローカル環境でlean全件とTLCが終了コード0で実行できる`
  - `ADR 0015 A3: 自動Issue起票の重複抑止分岐と文書限定変更時省略判定を確認する`

## トレードオフ

- `main` マージ後の形式検証を夜間実行へ寄せることで各マージ直後のリアルタイムフィードバックは数時間遅れるが、PR 時点で全形式検証を完了させるため既定ブランチの負荷と待ち時間を大幅に削減できる。
- TLA+ モデル検査を有限 `.cfg` で回すため無限状態空間の反例は網羅しないが、既知のプロトコル境界とスケジューラ不変条件を CI 上で確実に回帰防止できる。

## 参考文献

- [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0014](0014-test-runner-timeout-ci-pinning-and-formal-guards.md)
- [formal-verification-models.md](../research/formal-verification-models.md)
