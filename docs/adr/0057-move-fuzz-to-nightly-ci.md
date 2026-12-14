# ADR 0057: fuzz スモークを夜間の定期実行へ移す

Status: superseded-pending [{"part":"I2 のターゲットの数","by":["docs/adr/0070-fit-peg-hs-into-ci-and-fuzzing.md"],"kind":"replace"}]

## 文脈

[Emet ADR 0055](0055-share-pr-fuzz-builds.md) で fuzz のビルドと実行を分けて計測した結果、12ジョブの fuzz が直近の PR CI でクリティカルパスを占めた。
6ジョブへの集約は runner の延べ実行時間を減らしたが、復元条件の待ち時間と libFuzzer の実行回数が採用条件を満たさなかった。
fuzz を夜間へ移し、PR では既存の決定的な回帰テストを実行する。

## 調査した事項

[CI 分割と Rust コンパイル時間の調査](../research/2026-12-13-pr-ci-split-and-rust-profiling.md) の復元条件では、クリティカルパスの中央値は12ジョブが246秒、6ジョブが257秒だった。
6ジョブでは7ターゲットで libFuzzer の実行回数が基準を下回った。

既存の PR CI の記録から fuzz のジョブだけを除くと、次の時間になる。
同じ実行内の分類時間と最長のネイティブ Rust ジョブの時間を足した試算である。

| PR CI の実行 | 現行 (秒) | 最長ネイティブ Rust ジョブ (秒) | fuzz を除いた試算 (秒) | 短縮 (秒) |
| --- | ---: | --- | ---: | ---: |
| [49095854739](https://github.com/tett23/emet/actions/runs/49095854739) | 246 | `rust-wasi-tests` (194) | 198 | 48 |
| [49098862928](https://github.com/tett23/emet/actions/runs/49098862928) | 261 | `rust-wasi-tests` (219) | 230 | 31 |

[定期 fuzz ワークフロー](../../.github/workflows/fuzz-scheduled.yml) は、設定上は週2回と手動トリガーで全12ターゲットを実行する。
各ターゲットにシードを与えて600秒の実行時間を設定し、コーパスを次回へ引き継ぐ。
失敗時の成果物の保存先はターゲットごとに分かれている。

## 実装すること

[通常の CI ワークフロー](../../.github/workflows/ci.yml) から、PR と `main` への push 時に動く fuzz のビルドと30秒のスモークジョブを外す。
[Emet ADR 0053](0053-split-pr-ci-rust-jobs.md) の Rust ジョブへの割り当てを使い、fuzz の境界や過去の失敗を扱う決定的な回帰テストもそこで実行する。
変更ファイルが fuzz の入力に当たる場合も、既存の非文書変更の分類を使う。
文書だけの変更では Rust のビルドと実行を省き、文書と ADR の検査を行う。

定期 fuzz ワークフローを毎日 **03:23 JST** に設定する。
UTC の cron は `23 18 * * *` とする。
定期実行はデフォルトブランチの先頭を検査し、手動実行では選択した ref を検査する。
手動実行を使えば、マージ前の変更に対しても必要なときに fuzz を実行できる。

定期実行と手動実行では、マニフェストの全12ターゲットを個別の runner でビルドし、各600秒の実行時間を設定して実行する。
現行の nightly、cargo-fuzz、サニタイザー、シード、辞書、コーパス、資源上限を使う。
ビルドと実行のステップを分け、実行ステップでは既存の `fuzz/run.sh --seeds <target> 600` を呼ぶ。
失敗したジョブは GitHub Actions で失敗として見えるようにし、生成されたクラッシュ成果物をターゲット別に保存する。

この提案は [Emet ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) の fuzz 実行スケジュールと、[Emet ADR 0055](0055-share-pr-fuzz-builds.md) の PR と `main` push における fuzz の配置を更新する。
PR CI の予算には [Emet ADR 0030](0030-lsp-and-ci-performance-budgets.md) の300秒を適用する。
変更後の判定に使うのは、同じ構成による非文書 PR の初回成功20件である。

## 不変条件

- I1: 通常の非文書 PR CI と `main` の push CI は、既存の Rust 検査と決定的な回帰テストを実行する。
- I2: 夜間または手動の fuzz が成功するとき、全12ターゲットをそれぞれ一回、シード付きかつ600秒の設定で実行する。
- I3: 定期実行はデフォルトブランチの先頭を使い、手動実行は選択した ref を使う。
- I4: fuzz のビルドまたは実行が失敗したターゲットは、そのジョブが失敗になり、生成されたクラッシュ成果物がターゲット別に保存される。
- I5: 文書だけの PR では Rust のビルドとテストを省き、文書と ADR の検査を行う。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| ソースまたは fuzz の入力を変える PR | 通常の Rust 検査と回帰テストを実行し、fuzz の実行は夜間または手動で行う | I1 |
| デフォルトブランチへの push | 通常の Rust 検査と回帰テストを実行する | I1 |
| 空のコーパスからの夜間実行 | 全12ターゲットがシードから実行され、実行結果が記録される | I2, I3 |
| 特定の branch を選ぶ手動実行 | 指定した ref で全12ターゲットを実行する | I2, I3 |
| 一つのターゲットでクラッシュ、成果物あり | そのジョブが失敗になり、成果物が保存され、ほかのターゲットも実行される | I4 |
| ADR の Markdown のみを変える PR | 文書と ADR の検査を行う | I5 |

## 受けいれ条件

- A1: 非文書 PR の通常 CI が通過し、既存の回帰テストの実行を確認できる。
- A2: 手動実行と最初の夜間実行のログで、選択された SHA と全12ターゲットの完了を確認する。
- A3: 最終構成で非文書 PR の初回成功が20件揃った後に、クリティカルパスの p95 が300秒以下であることを確認する。

## テスト設計

- `adr0057_i1_i5_regular_ci_keeps_regressions` は、通常 CI のイベント、fuzz ジョブの配置、既存 Rust ジョブ、回帰テストの割り当て、文書だけの変更の分類を照合する。
- `adr0057_i2_i3_scheduled_fuzz_targets_and_ref` は、cron、手動トリガー、マニフェストと matrix の一致、シードと時間の設定を確かめる。
- `adr0057_i4_failure_artifacts` は、ターゲットが失敗した後も他の matrix ジョブを続け、失敗時の成果物が適切なパスに保存されることを確かめる。
- A1 は変更を含む PR、A2 は Actions の実行履歴、A3 は該当する run ID の一覧と既存の計測スクリプトの結果で確認する。

## トレードオフ

通常の PR CI を待つ間に fuzz をビルドして実行する時間が省ける。
新しいクラッシュはマージ後の夜間実行まで見つからない場合があり、同じ夜に複数の変更が入ると原因調査の対象が広がる。
必要な変更にはマージ前の手動実行を使う。
定期実行の開始時刻は GitHub Actions のキュー状況に左右される。

## 参考文献

- [CI 分割と Rust コンパイル時間の調査](../research/2026-12-13-pr-ci-split-and-rust-profiling.md)
- [定期 fuzz ワークフロー](../../.github/workflows/fuzz-scheduled.yml)
- [GitHub Actions の定期実行](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule)
