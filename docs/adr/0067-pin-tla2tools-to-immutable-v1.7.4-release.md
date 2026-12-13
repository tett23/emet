# ADR 0067: tla2tools.jar を作り直されない v1.7.4 のリリースに固定する

Status: proposed

## 文脈

[Emet ADR 0015](0015-ci-formal-verification-and-nightly-issues.md) は、TLA+ のツールを公式リリースの固定バージョンから取得し、SHA-256 のダイジェストで検証すると決めた。
[Formal のワークフロー](../../.github/workflows/formal.yml)の `tlc` ジョブは、tlaplus の `v1.8.0` のリリースから `tla2tools.jar` を取得し、固定したダイジェストと照合している。
この照合が、ワークフローもモデルも変えていない PR で失敗するようになった。
ダイジェストを更新するだけでは同じ失敗が繰り返されるため、取得元のリリースを選び直す。

## 調査した事項

2026-12-13 21:15 UTC の時点で、tlaplus の `v1.8.0` のタグは `master` の先頭と同じコミット `5b5eae3` を指していた（`git ls-remote https://github.com/tlaplus/tlaplus.git` で確認した）。
`v1.8.0` のリリースは `master` から作り直され続けており、同じ URL から取れるバイト列が変わる。

この変化で、`tlc` ジョブは同じ日に二度止まった。

| 時刻 (UTC) | 出来事 |
| --- | --- |
| 03:43 | [PR #49](https://github.com/tett23/emet/pull/49) がダイジェストを `60f4f0a3…` に更新してマージされた（[issue #44](https://github.com/tett23/emet/issues/44) の修正） |
| 15:20 | [実行 49126991743](https://github.com/tett23/emet/actions/runs/49126991743) の `tlc` ジョブは `60f4f0a3…` で通った（これより後、20:56 までの実行は文書だけの変更で `tlc` を省いた） |
| 20:56 | [実行 49162763546](https://github.com/tett23/emet/actions/runs/49162763546) から、`tlc` ジョブは取得のステップでダイジェストの不一致により落ちている |
| 21:15 | 同じ URL から取得した jar のダイジェストは `a44d1d01…` だった |

[Emet ADR 0015](0015-ci-formal-verification-and-nightly-issues.md) の I4 は固定のダイジェストを求めるので、中身の変わる URL とは両立しない。
ダイジェストを追いかけて更新すると、検証した jar とは別の jar を次の日に受け入れることになり、固定の意味がなくなる。

版付きのタグのうち最新のものは `v1.7.4` で、コミット `5a47802` を指す。
このリリースの `tla2tools.jar` は `TLC2 Version 2.19 of 08 August 2024 (rev: 5a47802)` と名乗り、SHA-256 は `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88` だった。
この jar で `formal/` の三つのモデルを CI と同じ引数で検査し、いずれも `Model checking completed. No error has been found.` で終わった。

| モデル | 生成した状態 | 異なる状態 |
| --- | ---: | ---: |
| [TestScheduler](../../formal/TestScheduler.tla) | 1,025 | 217 |
| [TestTimeoutAndModel](../../formal/TestTimeoutAndModel.tla) | 1,086 | 752 |
| [TlsHandshake](../../formal/TlsHandshake.tla) | 905 | 472 |

## 実装すること

- `tlc` ジョブの取得 URL を `https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar` に変え、照合するダイジェストを `936a2620…` の全桁に変える。ステップ名の版も `v1.7.4` にそろえる。
- [Emet ADR 0015 のテスト](../../tests/adr0015.rs)が参照する URL とダイジェストを同じ値に変える。
- TLA+ のツールは、上流が作り直さない版付きのリリースからだけ取得する。`v1.8.0` のように `master` から作り直されるリリースは使わない。

## 実装しないこと

- `tla2tools.jar` をリポジトリや自前のストレージに置くこと。`v1.7.4` の資産が差し替えられたときに、改めて検討する。
- Maven のリポジトリなど、GitHub のリリース以外の配布元から取得すること。
- `v1.8.0` にしかない TLC の機能を使うこと。今のモデルは使っていない。

## 不変条件

- I1: `tlc` ジョブは `releases/download/v1.7.4/tla2tools.jar` から jar を取得し、`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88` との `sha256sum -c` が通らない限りモデル検査を始めない。
- I2: Formal のワークフローは、作り直されるリリース `releases/download/v1.8.0/` を参照しない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `v1.7.4` の jar が上の SHA-256 と一致する | 三つのモデルの検査に進む | I1 |
| `v1.7.4` の資産が差し替えられ、ダイジェストが一致しない | 取得のステップで止まり、モデル検査を始めない | I1 |
| ワークフローに `v1.8.0` の URL が残っている | テストが失敗する | I2 |

## 受けいれ条件

- A1: この変更の PR の CI で、`tlc` ジョブが `v1.7.4` の jar で三つのモデルの検査を通す。

## テスト設計

- `adr0015_i4_external_action_shas_and_tool_sha256_digests_are_pinned` は、URL とダイジェストを `v1.7.4` の値に変えて残す。[Emet ADR 0015](0015-ci-formal-verification-and-nightly-issues.md) の I4 はこの変更の後も成り立つ。
- `adr0067_i1_tla2tools_v1_7_4_url_and_digest_gate_the_tlc_run` は、`tlc` ジョブが `v1.7.4` の URL とダイジェストを持ち、照合のステップがモデル検査のステップより前にあることを確かめる。
- `adr0067_i2_formal_workflow_never_references_rebuilt_v1_8_0` は、ワークフローの全体に `releases/download/v1.8.0/` が無いことを確かめる。
- A1 は、PR の CI の `tlc` ジョブのログで確かめる。

## トレードオフ

`v1.7.4` は 2024年8月の版で、それより後の TLC の修正と機能を使えない。
上流が `v1.8.0` より後に版付きのリリースを出し、作り直されないことを確かめられたら、新しい ADR で上げる。

GitHub のリリースの資産は、保守者が差し替えられる。
そのため `v1.7.4` でも中身が変わらない保証は無いが、差し替えられたときは今回と同じくダイジェストの照合で止まり、検証していない jar でモデル検査を進めることは無い。

## 参考文献

- [Emet ADR 0015: PR 時形式検証実行、夜間定期検証、および失敗時 Issue 自動起票の CI 運用](0015-ci-formal-verification-and-nightly-issues.md)
- [tlaplus/tlaplus のリリース](https://github.com/tlaplus/tlaplus/releases)
- [PR #82 での失敗の報告](https://github.com/tett23/emet/pull/82#issuecomment-7680244683)
