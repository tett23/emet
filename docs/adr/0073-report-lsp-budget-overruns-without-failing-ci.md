# ADR 0073: LSP の予算の超過で PR の CI を落とさず、issue で知らせる

Status: accepted-pending

## 文脈

[ADR 0030](0030-lsp-and-ci-performance-budgets.md) は、性能の予算の違反では PR のマージを止めず、`budget-violation` の issue で追いかけると決めた（69 行、111 行）。
その後、[ADR 0060](0060-remove-redundant-host-builds-from-ci.md) I3 が、PR の CI の LSP 予算ジョブ（`rust-lsp-budget`）について決めた。
このジョブは、四つの項目（`didChange`、`semanticTokens/full`、`hover`、`completion`）の応答時間の中央値を計測する。
四つがすべて 16 ms 以下のときに限って、ジョブを通す（50〜51 行）。
これで、予算の違反が PR の CI を落とすようになり、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の方針から外れた。

[ADR 0063](0063-parse-sources-with-peg-hs.md) の次の段は、手書きの構文解析器を消し、解析を peg-hs だけで行う。
この段の実装で `didChange` が 16 ms を超え、PR の CI が落ちるようになった。
[ADR 0063](0063-parse-sources-with-peg-hs.md) は、peg-hs の側で高速化を進めているので予算の超過を許し、予算を守らせる仕組みは別に扱うと決めている（215〜216 行）。
メンテナーは 2026-12-14 に、予算の超過は issue を立てるだけにして別に対応し、PR の CI は通すと決めた。

この ADR は、その「別に扱う」部分を決める。
PR の CI で応答時間の上限を確かめている箇所を、予算の超過で落ちないように変え、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の方針に戻す。

## 調査した事項

### LSP 予算ジョブ

- [ADR 0063](0063-parse-sources-with-peg-hs.md) の次の段の PR（[#91](https://github.com/tett23/emet/pull/91)）の CI で、`rust-lsp-budget` だけが落ちた。ジョブのログによれば、`didChange` は 202.096 ms で、ほかの三つは 16 ms 以下だった。
- LSP 予算ジョブは、`scripts/ci/validate-budgets.sh` を動かす（`.github/workflows/ci.yml` 148 行）。
- このスクリプトは、LSP の項目の上限が 16 でないとき、または値が 16 を超えるときに失敗する（45〜46 行）。計測の行の形が崩れているとき、項目が欠けたり重なったりしているとき、想定外の計測の行があるとき、模擬の CI の値が違うときにも失敗する（36〜60 行）。
- この判定の試験は `adr0060_i3_lsp_budget_results`（`scripts/ci/test-host-build-layout.sh` 31〜73 行）である。16 ms ちょうどを通し、16.001 ms、欠落、重複、非数値、模擬の CI の値の違いを落とすことを確かめる。
- LSP 予算ジョブが同じチェックアウトのリリースバイナリを使うことは、`tests/adr0030.rs` 403〜413 行が確かめる。

### 結合テストの hover の上限

PR の CI の結合テストにも、hover 一回の応答時間が 16 ms 以下であることを確かめる箇所が三つある。

- `adr0031_i4_stdlib_preserves_lsp_16ms_budget_and_static_musl_contract`（`tests/adr0031.rs` 682 行）
- `adr0036_a2_docs_specs_lsp_budget_and_musl_preserved`（`tests/adr0036.rs` 689 行）
- `adr0043_i4_a1_a3_wasi_lsp_budget_and_docs_synced`（`tests/adr0043.rs` 1290 行）

#91 では hover が予算の内にあったので、これらは落ちなかった。
しかし、hover が予算を超えれば、これらが PR の CI を落とす。

### 予算の超過を issue にする仕組み

予算の超過を issue にする仕組みは、すでにある（[ADR 0030](0030-lsp-and-ci-performance-budgets.md)）。
`Budget CI` のワークフロー（`.github/workflows/budget-ci.yml`）は、`CI` のワークフローが終わるたびに起動する（4〜7 行）。
ただし、ジョブが動くのは、終わった `CI` が PR の実行で取り消されていないときか、手で起動したときだけである（17 行）。
`measure` ジョブは、既定のブランチをチェックアウトしてリリースバイナリを作り、PR の CI の履歴が 1 件以上あるときに予算を計測する（45〜80 行）。
`report` ジョブは `budget-check --report-from` を動かす。
違反した予算に open の `budget-violation` の issue が無ければ、issue を作る。
issue があれば、前の記録が無いとき、満たした後にまた違反したとき、前の違反より値が悪いときに、コメントを付ける（dotfiles の `bin/budget-check` 14〜15 行、255〜257 行）。

## 実装すること

### LSP 予算ジョブ

LSP 予算ジョブは、今までどおり四つの項目を計測する。
LSP の項目の値が 16 ms を超えても、ジョブは失敗しない。
そのときは、超えた項目の名前、計測の値、上限を、GitHub Actions の警告の行（`::warning::`）としてジョブの出力に書く。

計測が成り立たないときは、今までどおりジョブを失敗させる。
計測が成り立たないときとは、計測の行の形が崩れているとき、上限が 16 でないとき、項目が欠けたり重なったりしているとき、値が数でないとき、想定外の計測の行があるとき、模擬の CI の値が違うときである。

`scripts/ci/validate-budgets.sh` の 45〜46 行の判定を二つに分ける。
上限が 16 でないときは、今までどおり失敗させる。
値が 16 を超えるときは、警告の行を書いて続ける。

### 結合テストの hover の上限

調べた三つの結合テストから、hover の応答時間が 16 ms 以下であることを確かめる `assert!` を取り除く。
hover の応答の中身を確かめる部分は残す。
hover の応答時間は、LSP 予算ジョブと `Budget CI` が計測する。

### issue

予算の超過を issue にするのは、今までどおり `Budget CI` の役目とする。
PR の CI からは issue を作らない。
PR の CI に `issues: write` の権限を与えずに済み、issue を書く場所も一つに保てるからである。
`docs/budgets.md` の予算の値は変えない。

### ステータスの行

この ADR を採択するときに、[ADR 0060](0060-remove-redundant-host-builds-from-ci.md) のステータスの行を、`superseded-pending` に変える。
置き換える部分は、節「LSP の回帰テストと予算計測を分離する」のうち超過で失敗させる文（50〜51 行）、不変条件 I3 とその表の行、テスト設計の `adr0060_i3_lsp_budget_results` で、種類は `replace` とする。
[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md)、[ADR 0036](0036-golem-stdlib-list-and-string-functions.md)、[ADR 0043](0043-expand-prelude-from-haskell-and-std.md) のステータスの行にも、hover の応答時間の上限の確かめをこの ADR が置き換えることを記録する。

## 実装しないこと

- `Budget CI` のワークフローの起動の条件や、issue の書き方を変えること。
- 予算の値を変えること。

## 不変条件

- I1: LSP 予算ジョブは、同じチェックアウトのリリースバイナリで四つの項目を計測する。
- I2: LSP の項目の値が 16 ms を超えても、LSP 予算ジョブは通り、超えた項目ごとに警告の行を一つ書く。
- I3: 計測の行の形の崩れ、上限が 16 でないこと、項目の欠落と重複、非数値、想定外の計測の行、模擬の CI の値の違いでは、LSP 予算ジョブは失敗する。
- I4: PR の CI の結合テストは、LSP の応答時間の上限を確かめない。
- I5: PR の CI のワークフローは、`issues: write` の権限を持たない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 四つの項目がすべて 16 ms 以下 | 通る、警告なし | I1 |
| `hover` が 16.001 ms | 通る、`hover` の警告が一行 | I2 |
| `hover` の上限が 15 | 失敗する | I3 |
| `hover` が欠落、重複、非数値 | 失敗する | I3 |
| 想定外の計測の行がある | 失敗する | I3 |
| 模擬の CI の値が 299 | 失敗する | I3 |

## 受けいれ条件

- A1: [ADR 0063](0063-parse-sources-with-peg-hs.md) の次の段の PR の CI で、`didChange` が 16 ms を超えたまま、`rust-lsp-budget` が通り、警告が出る。
- A2: その PR をマージした後、別の PR の CI が終わったときか、手で起動したときの `Budget CI` の実行で、`didChange` の open の `budget-violation` の issue があり、計測の値がその本文かコメントに残っている。結果を PR に書く。

## テスト設計

- `adr0073_i2_i3_lsp_budget_results`: `adr0060_i3_lsp_budget_results` を書き換えて、この名前に付け直す。16 ms ちょうどは警告なしで通り、16.001 ms は通って警告を一行書くことを確かめる。上限が 15、欠落、重複、非数値、想定外の計測の行、模擬の CI の値の違いは失敗することを確かめる。
- `adr0073_i4_integration_tests_do_not_assert_lsp_latency`: 調べた三つのテストのファイルに、hover の応答時間を 16 ms と比べる `assert!` が無いことを確かめる。
- `adr0073_i5_pr_ci_cannot_write_issues`: `.github/workflows/ci.yml` に `issues: write` が無いことを確かめる。
- I1 は、`tests/adr0030.rs` 403〜413 行の既存の確かめのままとする。

## トレードオフ

PR の CI が予算の超過で落ちなくなるので、超過に気づくのは、警告の行か、`Budget CI` の issue からになる。
`Budget CI` は既定のブランチを計測するので、超過の issue は、PR をマージした後の、別の PR の CI の後か手での起動で作られる。
PR の CI から PR ごとに issue を作る案もあったが、PR の CI に `issues: write` の権限を与えることになり、issue を書く場所も二つになるので採らなかった。

結合テストから応答時間の上限を外すと、hover の遅れは結合テストでは見つからなくなる。
一回の計測で上限と比べる確かめは、runner の揺らぎで落ちやすく、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) が PR を止めない理由とした環境の揺らぎ（111 行）にも当たる。

## 参考文献

- [ADR 0030](0030-lsp-and-ci-performance-budgets.md)
- [ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md)
- [ADR 0036](0036-golem-stdlib-list-and-string-functions.md)
- [ADR 0043](0043-expand-prelude-from-haskell-and-std.md)
- [ADR 0060](0060-remove-redundant-host-builds-from-ci.md)
- [ADR 0063](0063-parse-sources-with-peg-hs.md)
