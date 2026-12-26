# ADR 0083: 定期の CI の失敗を issue に記録し、CI で確かめる受けいれ条件を待たずに採択する

Status: superseded {"changes":[{"part":"不変条件の I1","by":["docs/adr/0178-report-peg-hs-memory-and-ci-failures-in-issues.md"]},{"part":"不変条件の I4","by":["docs/adr/0178-report-peg-hs-memory-and-ci-failures-in-issues.md"]},{"part":"不変条件の I5","by":["docs/adr/0179-report-comparison-instruction-benchmark-failures.md"],"kind":"supplement","note":"比較ワークフローの報告ジョブだけに issue 書き込み権限を許す"}]}

## 文脈

2026-12-14 に、指示者は、CI やベンチマークで確かめる受けいれ条件を待たずに ADR を採択し、条件を満たさなかったら issue を自動で立てると決めた。
リポジトリを横断する決まりは [dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md) が定める。
それによれば、各リポジトリは、数の条件を予算の一覧と `bin/budget-check` で、成否の条件を `ci-failure` の issue で追う。
成否の条件の issue は、定期のワークフローの完了ごとに動く報告のワークフローが、dotfiles の `bin/report-ci-failure --run` で立てる。
この ADR は、Emet にその報告のワークフローを足し、今の受けいれ条件をこの仕組みにつなぐ。

Emet では、[ADR 0057](0057-move-fuzz-to-nightly-ci.md) が、CI の時間の条件 (A3) を待って `superseded-pending` のまま残っている。
一方で、定期の fuzz のワークフローは、失敗を Actions の結果に残すだけで、issue にしない。
形式検証のワークフローは、[ADR 0015](0015-ci-formal-verification-and-nightly-issues.md) により、夜間の失敗を自前のラベル `formal-verification-failure` の issue にする。
ラベルと題の形が、ほかのリポジトリと違う。

## 調査した事項

- `origin/main` (2026-12-14) で `schedule` を持つワークフローは、`fuzz-scheduled.yml` (名前 `Scheduled fuzzing`、cron `23 18 * * *`) と `formal.yml` (名前 `Formal`、cron `0 18 * * *`) の二つである。どちらもワークフロー全体の `permissions` は `contents: read` である。
- `fuzz-scheduled.yml` は issue に書かない。`formal.yml` は、ジョブ `report-failure` (`needs: [lean, tlc]`、`if: failure() && github.event_name == 'schedule'`、権限 `contents: read` と `issues: write`) が、ラベル `formal-verification-failure` の開いた issue があればコメントし、無ければ題 `Nightly formal verification failed (<SHA>)` の issue を作る (`formal.yml` の 114〜150 行)。これは [ADR 0015](0015-ci-formal-verification-and-nightly-issues.md) の I3 と、仕様書の 268 行が決めている。
- `fuzz-scheduled.yml` は、ジョブ `fuzz` の行列で 14 個の fuzz の対象を、`sh fuzz/run.sh --seeds <対象> 600` で動かす (59〜60 行)。行列は `fail-fast: false` で、ジョブの打ち切りは 60 分である。
- [ADR 0057](0057-move-fuzz-to-nightly-ci.md) の受けいれ条件は、A1 (非文書の PR の通常 CI が通る)、A2 (手動の実行と最初の夜間の実行で、選んだ SHA とすべての対象の完了を確かめる)、A3 (最終の構成で非文書の PR の初回の成功が 20 件そろった後に、クリティカルパスの p95 が 300 秒以下) である (68〜70 行)。A2 は「全12ターゲット」と書くが、今の行列は 14 個である。
- 予算の一覧 (`docs/budgets.md`) には、A3 と同じ指標の行「プルリクエスト CI 所要時間」(`sh scripts/ci/ci-latency.sh p95`、`<=` 300、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) A2) がある。`budget-ci.yml` が `workflow_run` (CI の完了) でこの一覧を `bin/budget-check` で確かめ、違反は issue #46 に積まれている。最新の値は 399 秒である。
- `budget-ci.yml` は、dotfiles をコミット `9b9e3f3e339ab69e0baf942d7d4a73359d11c3ea` に固定してチェックアウトする (50〜51 行、106〜107 行)。

## 実装すること

### 報告のワークフロー

`.github/workflows/ci-failure.yml` を足す。
このワークフローは、`on.workflow_run` で `Scheduled fuzzing` と `Formal` の `completed` を受ける。
ジョブ `report` は一つで、次の式が真のときだけ動く。

```yaml
if: >-
  ${{ (github.event.workflow_run.event == 'schedule' || github.event.workflow_run.event == 'workflow_dispatch')
      && github.event.workflow_run.head_branch == 'main'
      && github.event.workflow_run.conclusion != 'cancelled' }}
```

`formal.yml` は `pull_request` でも動くが、この式により、その実行は報告しない。
ジョブの権限は `actions: read`、`contents: read`、`issues: write` だけとし、`timeout-minutes` は 5 とする。
ジョブは、dotfiles を固定したコミットで `.ci-tools` にチェックアウトし (`persist-credentials: false`)、`GH_TOKEN` と `GH_REPO` を渡して次を動かす。
Emet のリポジトリはチェックアウトせず、ビルド、テスト、`cargo` は動かさない。

- `Scheduled fuzzing` の実行: 段の `if: ${{ github.event.workflow_run.name == 'Scheduled fuzzing' }}` で、`sh .ci-tools/bin/report-ci-failure --run "$RUN_ID" fuzz`
- `Formal` の実行: 段の `if: ${{ github.event.workflow_run.name == 'Formal' }}` で、`sh .ci-tools/bin/report-ci-failure --run "$RUN_ID" scheduled`

`RUN_ID` は、段の `env` で `github.event.workflow_run.id` から渡す。

固定する dotfiles のコミットは、[dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md) の `bin/report-ci-failure` を含む最初のコミット以降とする。
`budget-ci.yml` の固定も、同じ変更で同じコミットに上げる。

### 形式検証の自前の報告をやめる

`formal.yml` のジョブ `report-failure` を消す。
形式検証の夜間の失敗は、報告のワークフローが `定期の CI の失敗: formal.yml/<ジョブの名前>` の `ci-failure` の issue にする。
[ADR 0015](0015-ci-formal-verification-and-nightly-issues.md) のステータスを、この部分について `superseded [{"part":"夜間の失敗の Issue の起票 (I3)","by":["docs/adr/0083-report-scheduled-ci-failures-in-issues.md"],"kind":"replace"}]` に変える (今は `accepted`)。
`tests/adr0015.rs` の `report-failure` を確かめるテスト (75〜96 行、223〜238 行) は、`report-failure` が無いことを確かめるテストに書き換え、名前を `ADR 0083 I5: ...` にする。
今開いている `formal-verification-failure` の issue は、仕組みを入れた後、新しい issue へのリンクを書いて閉じる。

### 受けいれ条件の扱い

[ADR 0057](0057-move-fuzz-to-nightly-ci.md) は、この ADR の実装と同じ PR で、`superseded-pending [...]` から `superseded [...]` に変える (変更の配列は今と同じ)。
A1 と A2 は、実装の PR で、Actions の実行の記録から確かめ、実行の番号を PR に書く。
A3 は、予算の一覧の「プルリクエスト CI 所要時間」の行に任せる。
この行の `scripts/ci/ci-latency.sh p95` は、直近 20 件の実行の初回の試行 (`attempts/1`) の時間から p95 を出す (`ci-latency.sh` の 50 行、72〜88 行)。
A3 の「非文書の PR の初回の成功が 20 件」と、文書だけの PR を除くかが同じかは、確かめていない。
同じでなければ、A3 と同じ選び方の行を予算の一覧に足すことを、実装の PR で決める。
`budget-ci.yml` は PR の CI の完了ごとに動くので、[dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md) の「繰り返し確かめる」を満たす。
今の値 399 秒は条件を満たしていないが、issue #46 がすでにこの違反を追っている。

### この ADR で扱わない ADR

[ADR 0060](0060-remove-redundant-host-builds-from-ci.md) の A2・A3、[ADR 0065](0065-shorten-pr-ci-critical-path-jobs.md) の A1〜A6、[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の A3 は、CI の構成を何組か並べて比べる条件である。
比べる二つの構成を一つのワークフローで動かす仕組みも、比べた値を一つの判定にするスクリプトも、今は無い。
そのため、これらは [dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md) の比較の条件にまだつなげられず、この ADR では `accepted-pending` と `superseded-pending [...]` のまま残す。
つなぐ仕組みは、続く ADR で決める。

[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の A1 と A2 は、CI のログを一度読めば確かめられる。
これは、この ADR とは別に、エージェントが確かめる。

### 仕様書

仕様書の「性能予算と CI 運用」の節に、報告のワークフロー、`ci-failure` の issue、受けいれ条件の扱いを足し、268 行の `formal-verification-failure` の段落を書き換える。どれもこの ADR と [dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md) へのリンクとともに書く。

## 実装しないこと

- 定期のワークフロー (`fuzz-scheduled.yml`、`formal.yml`) に、書き込みの権限や報告の段を足すこと。`formal.yml` からは、書き込みの権限を持つジョブがなくなる。
- 通常 CI (`ci.yml`) の失敗を issue にすること。PR で見えるためである。
- issue を自動で閉じること。
- 予算の一覧と `budget-ci.yml` の動かし方を変えること (固定する dotfiles のコミットだけを上げる)。

## 不変条件

- I1: `ci-failure.yml` の `on.workflow_run.workflows` の集合は、`.github/workflows/` の中で `on.schedule` を持つワークフローの `name` の集合に等しい。
- I2: `ci-failure.yml` の唯一のジョブの `permissions` は `{actions: read, contents: read, issues: write}` に等しく、`if` は「報告のワークフロー」の式に等しい。
- I3: `ci-failure.yml` のチェックアウトは `tett23/dotfiles` を 40 桁のコミットで固定した一つだけで、`persist-credentials` は `false` であり、`run` に `cargo` が無い。
- I4: `ci-failure.yml` の `report-ci-failure` を動かす段は二つで、`if` が `workflow_run.name == 'Scheduled fuzzing'` の段は種類 `fuzz` を、`workflow_run.name == 'Formal'` の段は種類 `scheduled` を渡す。
- I5: `ci-failure.yml` のほかに、`.github/workflows/` の中で `issues: write` を持つジョブは、`budget-ci.yml` の報告のジョブだけである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 今の `.github/workflows/` | 見張る集合が `{Scheduled fuzzing, Formal}` | I1 |
| `schedule` を持つワークフローを一つ足し、`ci-failure.yml` を変えない | テストが落ちる | I1 |
| `ci-failure.yml` のジョブの権限に `contents: write` を足す | テストが落ちる | I2 |
| `if` から `head_branch` の条件を消す | テストが落ちる | I2 |
| dotfiles の `ref` を `master` にする | テストが落ちる | I3 |
| `Formal` の実行 | 種類 `scheduled` | I4 |
| `formal.yml` に `report-failure` が残る | テストが落ちる | I5 |

## 受けいれ条件

- A1: I1〜I5 のテストが、通常 CI で通る。
- A2: 実装をマージした後に、`fuzz-scheduled.yml` を `workflow_dispatch` で一度動かし、`ci-failure.yml` の実行が終了コード 0 で終わる。

A2 は、失敗したジョブが無い実行では `gh` で issue を探さないので、issue を立てる経路は確かめない。
その経路は、dotfiles の `bin/report-ci-failure` のテスト ([dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md) の I2、I3、I7) が確かめる。

A2 は、この ADR が決める扱いにより、採択を待たせない。
A2 が満たされないときは、`ci-failure.yml` の失敗が Actions の結果に残る。

## テスト設計

- I1〜I5: `scripts/ci/test-ci-failure-workflow.sh` で、`yq` (mikefarah 版) で `.github/workflows/*.yml` を読み、上の性質を確かめる。境界の表の「テストが落ちる」の行は、テストが一時ディレクトリに写したワークフローを書き換えて確かめる。テストの名前は `ADR 0083 I1: ...` の形にする。GitHub の Ubuntu ランナーに `yq` があるかは確かめていないので、無ければ実装で入れる段を足す。
- A1: 上のテストを、通常 CI の `rust-lint` のジョブから動かす。
- A2: エージェントが `gh workflow run fuzz-scheduled.yml` と `gh run list --workflow ci-failure.yml --limit 1` で確かめ、実行の番号を実装の PR に書く。

## トレードオフ

- `workflow_run` は、既定のブランチにあるワークフローの定義で動く。そのため、`ci-failure.yml` を変える PR は、マージするまで報告のワークフローを試せない。代わりに、見張られるワークフローに書き込みの権限を足さずに済む。
- ジョブの結論だけを見るので、ジョブが通っても条件を満たさない確かめ (ログに特定の行が無いことなど) は、この仕組みでは見つからない。
- CI の構成の比較の条件は、この ADR では採択を待たせたまま残る。指示者の決定の範囲から外れるが、比べる仕組みを決めずにつなぐと、issue が立つべきときに立たない。

## 参考文献

- [dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md)
- [tett23/ktav ADR 0068](https://github.com/tett23/ktav/blob/b7291c462fc0ff33f37f1adf91bf8407c784d40a/docs/adr/0068-accept-ci-checked-conditions-and-report-failures-in-issues.md)
- [GitHub Docs: Events that trigger workflows (workflow_run)](https://docs.github.com/en/actions/writing-workflows/choosing-when-your-workflow-runs/events-that-trigger-workflows#workflow_run)
