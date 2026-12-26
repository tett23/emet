# ADR 0179: 比較の命令数の合否を一度だけ CI で確かめて issue に記録する

Status: proposed {"depends":["docs/adr/0083-report-scheduled-ci-failures-in-issues.md","docs/adr/0177-judge-comparison-cost-by-instructions.md"]}

## 文脈

[ADR 0177](0177-judge-comparison-cost-by-instructions.md) A2 は、比較の変更前後を六つの処理で計り、命令数の増加を判定する。
同 ADR のテスト設計は、CI では命令数を数えられるとは限らないため、A2 を手で計ると定めた。
一方、[計測記録](../benchmarks/2026-12-26-adr0177-comparison-instructions.md) には、macOS の `proc_pid_rusage` と `/usr/bin/time -l` による命令数、計測器、四つの入力が残っている。
この手順を macOS の runner で一度試し、命令数を数えられない場合も未判定として報告する。

## 調査した事項

既存の `.github/workflows/ci-failure.yml` は、固定した dotfiles の `bin/report-ci-failure` を計測と別のジョブで動かす。
そのコマンドの `bench` 形式は、空でない失敗項目のファイルを受け取り、`ci-failure` issue を作るか、同じ題の開いた issue にコメントする。
[dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/2bc52d88df74860db527b4cfb72a0356d15704e6/docs/adr/0166-accept-adrs-with-measured-conditions.md) は、比較ワークフローを既定ブランチに置き、ステータス変更後に `workflow_dispatch` で一度動かすと決めている。

## 実装すること

Emet [ADR 0177](0177-judge-comparison-cost-by-instructions.md) A2 専用の `workflow_dispatch` を追加する。
入力の二つの 40 桁 SHA は、変更前 `2815a9e44e462f73a5f7104573fb71adf1ec9137` と変更後 `8b2cac6ac7d2ea90b4edeb7797d1eb782c590b64` に限る。
計測ジョブは、同じ macOS arm64 runner と同じ Rust コンパイラで両版をリリースビルドし、[計測記録](../benchmarks/2026-12-26-adr0177-comparison-instructions.md) の計測器と入力を使う。

各処理と経路について、変更前どうしを交互に 11 回ずつ計る組を 5 組実行する。
その後、変更前と変更後を交互に 11 回ずつ計る。
命令数の中央値の差から揺れと増減を求め、揺れが 5% を超えたら未判定とし、それ以外は増加が `max(3%, 2 × 揺れ)` を超えたときに不合格とする。
所要時間と生の計測値も artifact に残すが、合否には使わない。

計測ジョブは issue の書き込み権限を持たない。
別の報告ジョブは、固定した dotfiles と結果 artifact だけを読み、失敗または未判定の項目があるときに `bin/report-ci-failure bench "ADR 0177 A2"` を実行する。
計測の失敗で結果が作れなかったときも、報告ジョブは未判定の項目を作り、成功として扱わない。
計測ジョブだけが時間切れで取り消されたときも報告し、ワークフロー全体が取り消されたときは報告しない。
失敗または未判定の項目を issue に渡した後、報告ジョブは失敗として終了する。

[ADR 0083](0083-report-scheduled-ci-failures-in-issues.md) I5 の issue 書き込み権限の許可先に、この比較ワークフローの報告ジョブだけを加える。
ほかのジョブとワークフローの権限は広げない。

## 実装しないこと

Emet [ADR 0177](0177-judge-comparison-cost-by-instructions.md) A2 の閾値、六つの処理、命令数の区間を変更しない。
PR ごとや定期実行で、この長い比較を繰り返さない。
`bin/report-ci-failure` を Emet に複製しない。

## 不変条件

- I1: 計測ジョブは、固定した二つのコミットと六つの処理だけを比べ、どの処理も同じ runner と OS で変更前どうし 5 組と変更前後 1 組を各 11 回ずつ交互に動かす。
- I2: 揺れが 5% を超えた処理、許容幅を超えて命令数が増えた処理、または計測できなかった処理は、失敗項目に載り、成功判定にならない。
- I3: 報告ジョブは計測対象のコードを実行せず、固定した dotfiles と結果 artifact だけで issue を更新する。
- I4: issue に失敗または未判定を記録した実行は、報告ジョブの失敗としても見える。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 揺れ 0%、増加 3% | 失敗項目なし | I2 |
| 揺れ 1%、増加が 3% を超える | 超過を記録 | I2 |
| 揺れが 5% を超える | 未判定を記録 | I2 |
| 計測途中で失敗 | 未判定を記録 | I2 |
| 片方の SHA が異なる | 計測しない | I1 |
| 計測ジョブだけが時間切れ | 未判定を報告 | I2, I3, I4 |
| ワークフロー全体を手動で取消 | 報告しない | I3 |

## 受けいれ条件

- A1: 判定スクリプトの境界試験とワークフローの構成試験が通る。
- A2: 比較ワークフローを既定ブランチに置き、Emet [ADR 0177](0177-judge-comparison-cost-by-instructions.md) A2 の失敗と未判定を `report-ci-failure bench` に渡せる。

## テスト設計

I2 と A1 は、保存した小さな計測列で、3% ちょうど、3% 超過、揺れ 5% 超過、計測値の不足を判定スクリプトに渡して確かめる。
I1、I3、I4 は、ワークフローから固定 SHA、macOS runner、権限、dotfiles の固定コミット、artifact の受け渡し、取消の条件、`bench` の呼び出しと失敗での終了を検査する。
A2 は、既定ブランチに入った後の `workflow_dispatch` と報告ジョブの実行で確かめる。

## トレードオフ

固定した二つの版を一度だけ計るため、通常の PR CI の時間は増えない。
一方、後続の Emet の性能を継続的に監視するものではない。
揺れが大きい実行は再測定を要するが、未判定を issue に残せば合格との取り違えを防げる。

## 参考文献

- [Emet ADR 0177](0177-judge-comparison-cost-by-instructions.md)
- [Emet ADR 0177 A2 の計測記録](../benchmarks/2026-12-26-adr0177-comparison-instructions.md)
- [dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/2bc52d88df74860db527b4cfb72a0356d15704e6/docs/adr/0166-accept-adrs-with-measured-conditions.md)
