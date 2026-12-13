# ADR 0053: Rust の PR CI を検査の種類とテストターゲットで分割する

Status: superseded-pending [{"part":"通常の結合テストの割り当て","by":["docs/adr/0058-balance-native-integration-shards.md","docs/adr/0065-shorten-pr-ci-critical-path-jobs.md"],"kind":"replace"},{"part":"WASI 結合テストのジョブ配置","by":["docs/adr/0059-split-wasi-integration-checks.md"],"kind":"replace"},{"part":"LSP 予算ジョブと adr0030 の割り当て","by":["docs/adr/0060-remove-redundant-host-builds-from-ci.md"],"kind":"replace"},{"part":"ジョブ表の rust-musl の行と静的 musl のキャッシュの範囲","by":["docs/adr/0065-shorten-pr-ci-critical-path-jobs.md"]}]

## 文脈

[ADR 0030](0030-lsp-and-ci-performance-budgets.md) は、非文書変更の PR CI のクリティカルパスを第 95 百分位で 300 秒以下にする予算を定めた。
現在は静的 musl とファジングが独立している一方、ネイティブの `rust-test` が整形、Clippy、LSP 計測用のリリースビルド、全 Rust テスト、予算スクリプトの検査を順に実行する。
この直列部分を分割し、一つのジョブでテストをビルドして実行する時間と、キャッシュを転送する時間も短縮する。

## 調査した事項

2026 年 12 月 13 日に Emet のコミット `64d2ce8` の [収集スクリプト](../../scripts/ci/ci-latency.sh) を実行した。
初回試行で成功した非文書変更の PR CI 直近 20 件の第 95 百分位は 527 秒だった。
分類後の最長ジョブは、次の表の 5 件すべてで `rust-test` だった。

| 実行 | 分類込みのクリティカルパス（秒） | `rust-test`（秒） | キャッシュ復元（秒） | リリースビルド（秒） | 全 Rust テスト（秒） |
| --- | ---: | ---: | ---: | ---: | ---: |
| [49077467024](https://github.com/tett23/emet/actions/runs/49077467024) | 472 | 467 | 103 | 38 | 256 |
| [49076980246](https://github.com/tett23/emet/actions/runs/49076980246) | 476 | 471 | 110 | 37 | 254 |
| [49076433502](https://github.com/tett23/emet/actions/runs/49076433502) | 527 | 523 | 112 | 42 | 293 |
| [49073477602](https://github.com/tett23/emet/actions/runs/49073477602) | 534 | 529 | 111 | 52 | 337 |
| [49075470230](https://github.com/tett23/emet/actions/runs/49075470230) | 447 | 442 | 111 | 39 | 262 |

最も遅い実行では、`cargo test --locked --all-targets` のステップだけで 337 秒かかった。
そのため、リリースビルドを別ジョブへ移しても、既存のテストコマンドをそのまま残すと 300 秒を超える場合がある。
また、[49077467024 のジョブログ](https://github.com/tett23/emet/actions/runs/49077467024/job/150964697147) では、ソースが異なる復元キーから約 3.26 GB のキャッシュを復元するのに 103 秒かかった。
同じ実行で全テストのビルドは約 155 秒かかり、テスト実行では `adr0037` が 48.07 秒、`adr0004` が 28.18 秒、`adr0039` が 13.35 秒を占めた。

[`adr0030` のテスト](../../tests/adr0030.rs) は LSP を測るためにリリースバイナリを使う。
`adr0037`、`adr0038`、`adr0039`、`adr0040`、`adr0041` はテスト内から WASI のために Cargo を呼ぶ。
この二つの前提を、それぞれのテストが走るジョブで用意する。

## 実装すること

[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の「PR CI のキャッシュと並列分割による非破壊高速化」で定めたネイティブ検査の割り当てを、次の表に置き換える。
[CI ワークフロー](../../.github/workflows/ci.yml) の各ジョブは `classify` だけに依存する。
既存の静的 musl、WASI 静的ライブラリと 12 ターゲットのファジングは、現在のジョブで実行する。

| ジョブ | 担当 |
| --- | --- |
| `rust-lint` | ツールチェーンの版表示、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings` |
| `rust-test` | `cargo test --locked --lib --bins --examples --benches` |
| `rust-integration` | 通常の結合テストを二つのジョブに分けて実行 |
| `rust-wasi-tests` | WASI ターゲットを用意し、Cargo を呼ぶ五つの結合テストを一つのジョブで実行 |
| `rust-lsp-budget` | リリースバイナリのビルド、`adr0030`、`validate-budgets.sh` |
| `rust-musl` | 現行の静的 musl ビルドとテスト、WASI 静的ライブラリの検査 |
| `fuzz` | 現行の 12 ターゲットのスモークテスト |

結合テストの一覧は、ルートの `emet` パッケージを対象に `cargo metadata --locked --no-deps --format-version 1` の `test` ターゲットから作る。
`adr0030` は `rust-lsp-budget` に、`adr0037` から `adr0041` は `rust-wasi-tests` に割り当てる。
残りの名前を `LC_ALL=C` で昇順に並べ、先頭を 0 として偶数の位置と奇数の位置を二つのジョブに分ける。
現行の 45 ターゲットの場合、LSP が 1 件、WASI が 5 件、通常の二つのジョブが 20 件と 19 件になる。
テストを割り当てられたジョブは、選んだ名前を `--test <名前>` として一回の `cargo test --locked` に渡す。
通常の結合テストの一方が空のときは、そのジョブでは Cargo のテストコマンドを呼ばない。
一覧の取得に失敗した場合や、専用の割り当て先に指定したテストが見つからない場合はジョブを失敗させる。

`rust-lsp-budget` は、同じチェックアウトで作ったリリースバイナリへの絶対パスを `EMET_BIN` に設定してから `adr0030` と `validate-budgets.sh` を実行する。
`rust-wasi-tests` は一つのチェックアウトと一つの Cargo の既定出力ディレクトリを使う。
これにより `adr0037` などが起動する Cargo が同じビルド出力を再利用し、既存のアーカイブ検査も同じパスを参照できる。

分割した五種類のネイティブジョブは、プラットフォーム、アーキテクチャ、Rust ツールチェーン定義、`Cargo.lock` によって区別した Cargo レジストリと Git 依存のキャッシュを使う。
キャッシュから復元する範囲は `~/.cargo/registry` と `~/.cargo/git` に絞る。
各ジョブで `target/` を新たに作り、ジョブ内のステップで共有する。
静的 musl とファジングのキャッシュは現行の範囲を使う。

文書だけの変更には分類ジョブの結果を使い、ネイティブ検査、静的 musl、ファジングのジョブを省く。
文書と ADR の検査は既存のワークフローで続ける。
`rust-test` のジョブ名は、計測スクリプトが非文書変更の実行を数えるために使う。
分割後も、分類の実行時間と有効な後続ジョブのうち最長の実行時間を足して、クリティカルパスを算出する。

## 実装しないこと

Cargo のテストプロファイル、300 秒と 16 ms の予算値、および成功した初回試行を集計する規則はこの提案の対象外とする。
既存のテストと形式検証の削減、外部アクションの SHA 固定の緩和、予算超過を理由としたマージブロックの追加も範囲外とする。

## 不変条件

- I1: 成功した非文書変更の実行では、分割後のネイティブ Rust テストが分割前の `cargo test --locked --all-targets` のテストターゲットをそれぞれ一回実行する。
- I2: `adr0030` と予算スクリプトは、同一チェックアウトで作成したリリースバイナリを使う。
- I3: 分割ジョブは、分類以外のジョブの完了、ほかのジョブのビルド出力、およびネイティブの `target/` の復元に依存しない。
- I4: 文書だけの変更ではネイティブ検査、静的 musl、ファジングがスキップされ、Docs の文書検査と ADR 検査が走る。
- I5: 分類の秒数と、最長の有効な後続ジョブの秒数の合計を、完了した非文書変更の各成功実行について記録する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 通常の結合テストを追加 | 二つの通常ジョブの片方だけが検出して実行する | I1 |
| 専用の割り当て先にあるテスト名を削除 | 失敗し、削除したまま成功を報告しない | I1 |
| 冷キャッシュのコード変更 | 全対象をビルドして実行する | I1, I2, I3 |
| README と ADR だけの変更 | ビルドを省き、文書と ADR を検査する | I4 |
| 分類が 5 秒、後続が 40・120・220 秒 | 225 秒を記録する | I5 |

## 受けいれ条件

- A1: 実際の非文書変更 PR で全検査が通り、分割前後のネイティブテストターゲットの一覧が一致する。
- A2: 分割後の成功した非文書変更の初回試行が 20 件揃った時点で、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の計測により p95 が 300 秒以下と確認できる。

## テスト設計

`adr0053_i1_test_target_partition` は、分割対象の重複、欠落、新規ターゲット、専用ターゲット欠落を検査する。
実際の `--all-targets --no-run --message-format=json` が列挙したテスト実行ファイルのターゲットを、新しいジョブの和集合と比べる。
[ADR 0030](0030-lsp-and-ci-performance-budgets.md) のワークフロー検査のうち従来の一括コマンドを前提にした部分は、この同等性の検査に置き換える。

`adr0053_i2_i3_job_inputs` はジョブの依存先、キャッシュの対象、WASI ターゲットの準備、`EMET_BIN` のパスを確かめる。
`adr0053_i4_docs_only` は文書だけの変更と、例ファイルなどのビルド・テスト入力を含む変更を分類し、ジョブの実行条件を比較する。
`adr0053_i5_latency` は分類と複数の後続実行を含む模擬履歴でクリティカルパスを照合する。

A1 は実 PR で冷キャッシュと再利用時を確認し、ジョブ別の復元、コンパイル、テスト実行、保存時間を記録する。
A2 は `sh scripts/ci/ci-latency.sh collect tett23/emet` で集めた実行履歴を使い、対象 20 件の実行 ID と p95 を記録する。
`validate-budgets.sh` の模擬 CI レコードは、この実測の代わりに使わない。

## トレードオフ

ジョブを分けると、複数のランナーでネイティブのクレートをビルドするため、ランナーの合計実行時間が増える場合がある。
その代わりに、最長ジョブに含まれるテストのリンクと実行を減らし、大きなビルド出力の転送を省く。
分割後の最長ジョブが変わった場合は、実測したジョブ名と時間をもとに次の改善箇所を決める。

## 参考文献

- [ADR 0030](0030-lsp-and-ci-performance-budgets.md)
- [現行の CI ワークフロー](../../.github/workflows/ci.yml)
- [GitHub Actions のジョブ依存関係](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idneeds)
- [GitHub Actions の依存キャッシュ](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching)
- [Cargo のテストターゲット選択](https://doc.rust-lang.org/cargo/commands/cargo-test.html#target-selection)
