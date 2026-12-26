# ADR 0178: peg-hs のメモリーと CI の成否を Issue で追う

Status: accepted-pending

## 文脈

[Emet ADR 0176](0176-sync-peg-hs-b4d5179.md) は、固定した `libpeghs` を使う 1600 段のプログラムの `emet check` が、スタック 8 MB と最大常駐メモリー 1,000,000,000 バイト以内で終わることを A1 とし、既存の試験が通ることを A2 とした。版の更新と一度の計測は済んだが、これらの自動条件を既定ブランチで繰り返し確かめ、満たさない結果を Issue に記録する経路が無い。この ADR は [Emet ADR 0176](0176-sync-peg-hs-b4d5179.md) の実装範囲を変えず、A1 と A2 の確認を補う。

`docs/budgets.md` と `.github/workflows/budget-ci.yml` には、数の条件を `tett23/dotfiles` の `bin/budget-check` で計測し、トークンを持たない計測ジョブから Issue 報告ジョブへ結果を渡す経路がある。`.github/workflows/ci-failure.yml` は、定期または手動で起動した `Scheduled fuzzing` と `Formal` の失敗を `bin/report-ci-failure --run` で報告する。`CI` は `workflow_dispatch` を持たず、手動起動した既定ブランチの全試験を同じ経路で報告できない。

## 実装すること

- `scripts/bench/check-memory.sh` は、`Eq` 制約を持つ関数を 1600 段つないだ入力を作り、`LIBPEGHS` の `REVISION` が `scripts/setup-peg-hs.sh` の固定値と等しいことを確かめる。`GHCRTS` を外し、スタックを 8176 KiB にして `EMET_BIN check` を実行し、最大常駐メモリーをバイトで一行に出す。Linux では GNU `time` の KiB 値を換算し、macOS では `/usr/bin/time -l` のバイト値を読む。
- `docs/budgets.md` に [Emet ADR 0176](0176-sync-peg-hs-b4d5179.md) A1 の `<= 1000000000` バイトの行を足す。既存の `budget-ci.yml` に日次の `schedule` を足し、既定ブランチで反復計測する。日次と手動実行では PR CI 所要時間の履歴が 0 件でも予算の計測を動かす。`scripts/ci/validate-budgets.sh` は新しい行と結果を検査する。
- `.github/workflows/ci.yml` に `workflow_dispatch` を足し、手動起動では文書だけの変更の判定を飛ばして全試験を動かす。`.github/workflows/ci-failure.yml` は既定ブランチの手動 `CI` と日次 `Budget CI` の完了を監視し、失敗したジョブを `report-ci-failure --run <実行番号> scheduled` に渡す。
- `docs/specifications.md` と README に、二つの条件を繰り返し確かめて Issue で追う経路を記す。

## 実装しないこと

- [Emet ADR 0176](0176-sync-peg-hs-b4d5179.md) の 1,000,000,000 バイトの上限を変えること。
- `libpeghs`、`emet check`、既存の試験の結果を変えること。
- 計測ジョブに `issues: write` を渡すこと。

## 不変条件

- I1: メモリーの計測は、固定した `libpeghs`、1600 段の入力、8176 KiB のスタック、`GHCRTS` の無い環境で行い、バイトの非負整数を出す。計測が失敗したときは非ゼロで終わる。
- I2: 予算の行は [Emet ADR 0176](0176-sync-peg-hs-b4d5179.md) A1 の `<= 1000000000` バイトをそのまま使い、既定ブランチの日次 `Budget CI` で CI 所要時間の履歴が 0 件でも計測し、Issue の書き込みは別のジョブに限る。
- I3: 既定ブランチで `workflow_dispatch` した `CI` は全試験を動かす。手動 `CI` と日次 `Budget CI` の失敗したジョブは `ci-failure` Issue に記録し、`pull_request` と `push` の実行はこの報告の対象にしない。

## 受けいれ条件

- A1: [Emet ADR 0176](0176-sync-peg-hs-b4d5179.md) A1 の予算が既定ブランチの日次 `Budget CI` で `budget-check` により計測され、上限超過が `budget-violation` Issue に記録される。
- A2: 既定ブランチで手動起動した `CI` の試験が失敗したとき、そのジョブが `ci-failure` Issue に記録される。
- A3: 既存の `CI`、`Budget CI`、`CI failure` の権限分離と、文書だけの変更に対する省略が維持される。

## テスト設計

- `scripts/bench/check-memory.sh` を、既存の `b4d5179` の `libpeghs` と `emet` の実物で動かし、出力が 1,000,000,000 より小さいバイトの整数であることを確かめる。誤った `REVISION` と、終了コードが非ゼロの `EMET_BIN` は拒否する。
- `scripts/ci/validate-budgets.sh` を実行し、`budget-check --measure-to` の結果に新しい行が一つだけあり、比較としきい値と数値を確かめる。
- `CI` の `workflow_dispatch`、`CI failure` の `workflow_run` 条件、および `Budget CI` の日次 `schedule` を、ワークフローの構文検査と実際の CI で確かめる。報告経路の書き込みは、既定ブランチへのマージ後に `workflow_dispatch` で確かめる。

## トレードオフ

1600 段の計測はリリースバイナリの構築を含む既存の `Budget CI` で行う。`validate-budgets.sh` も新しい行の契約を確かめるため、`rust-test` ジョブで一度だけ同じ計測を動かす。メモリーの値は OS とランナーで揺れるため、超過は PR を止めず Issue に記録する。

## 参考文献

- [Emet ADR 0176: peg-hs を HEAD（b4d5179）へ更新し、`emet check` のメモリーを減らす](0176-sync-peg-hs-b4d5179.md)
- [Emet ADR 0030: LSP と CI の性能予算](0030-lsp-and-ci-performance-budgets.md)
- [Emet ADR 0083: 定期 CI の失敗を Issue に報告する](0083-report-scheduled-ci-failures-in-issues.md)
