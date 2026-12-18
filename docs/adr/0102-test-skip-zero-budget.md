# ADR 0102: テストの skip 0 件予算

Status: proposed

## 文脈

テストの失敗を一時的に回避するために `#[ignore]` などの skip 属性を残すと、回帰の検出が抜けたまま継続的インテグレーションが通る状態が定着する。[ADR 0030](0030-lsp-and-ci-performance-budgets.md) と [ADR 0073](0073-report-lsp-budget-overruns-without-failing-ci.md) では、`docs/budgets.md` と `budget-check` の枠組みで性能や待ち時間の予算を機械的に計測して監視している。

テストの網羅性を予算として管理するため、テストスイート内の skip 件数を 0 件以下に保つ予算を追加する。

## 調査した事項

現在のリポジトリの `src/`、`tests/`、`fuzz/` には `#[ignore]` 属性が付いたテストは 0 件である。

`rust-lsp-budget` ジョブと `budget-ci.yml` の `measure` ジョブは `emet` バイナリだけをリリースビルドし、テストバイナリ全体をコンパイルしない。そのため、`docs/budgets.md` から呼ぶ計測コマンドはテストバイナリの再コンパイルを伴わずに実行できる必要がある。

## 実装すること

`scripts/ci/test-skip-count.sh` を追加し、`src/`、`tests/`、`benches/`、`examples/`、`fuzz/` 配下の `.rs` ファイルに含まれる `#[ignore]`（理由付きの `#[ignore = "..."]` と `#[cfg_attr(..., ignore...)]` を含む）の件数を数え、最終行に整数 1 つを標準出力へ出力する。

`docs/budgets.md` に予算行 `テストの skip 件数`（指標と単位: `件`、比較: `<=`、値: `0`、計測のコマンド: `sh scripts/ci/test-skip-count.sh`、ADR: `ADR 0102 A1`）を追加する。

`scripts/ci/validate-budgets.sh` に `sh scripts/ci/test-skip-count.sh` の検証を追加し、結果が `0` でない場合は CI を失敗させる。

## 実装しないこと

`cargo test` の全ターゲットを `budget-ci.yml` や `rust-lsp-budget` 内でコンパイル・実行する方式は採用しない。動的テストランナー（`emet test` の依存失敗による `Skipped`）の集計も対象外とする。

## 不変条件

- I1: `scripts/ci/test-skip-count.sh` は対象ディレクトリ内の `.rs` ファイルに含まれる `#[ignore]` 属性の件数と一致する非負整数を標準出力の最終行に出力する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `.rs` ファイルが存在しない空ディレクトリ | `0` を出力する | I1 |
| `#[ignore]` を含まないテストファイル | `0` を出力する | I1 |
| `#[ignore]` と `#[ignore = "reason"]` と `#[cfg_attr(unix, ignore)]` を各 1 件含む | `3` を出力する | I1 |

## 受けいれ条件

- A1: `docs/budgets.md` に `テストの skip 件数`（`<= 0`、`sh scripts/ci/test-skip-count.sh`）が記載され、リポジトリに対して `sh scripts/ci/test-skip-count.sh` が `0` を出力する。
- A2: `scripts/ci/validate-budgets.sh` が `sh scripts/ci/test-skip-count.sh` の結果を検証し、`0` 以外の値で失敗する。

## テスト設計

`tests/adr0102.rs` で `adr0102_i1_count_script_reports_exact_ignore_count`、`adr0102_a1_budgets_md_and_repo_skip_count_are_zero`、`adr0102_a2_validate_budgets_checks_skip_count` を実装する。

## トレードオフ

`cargo test -- --ignored --list` ではなく静的走査を選ぶことで、`rust-lsp-budget` と `budget-ci.yml` にテストバイナリのコンパイル時間を追加せずに 0 件制約を維持できる。条件付きコンパイル内の `#[ignore]` も 1 件として数えるため、見落としより厳格側の判定になる。

## 参考文献

- [ADR 0030: LSP and CI performance budgets](0030-lsp-and-ci-performance-budgets.md)
- [ADR 0073: Report LSP budget overruns without failing CI](0073-report-lsp-budget-overruns-without-failing-ci.md)
