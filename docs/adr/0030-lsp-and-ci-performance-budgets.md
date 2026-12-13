# ADR 0030: LSP 応答予算（16 ms）と PR CI 予算（300 s）の設定および非破壊高速化

Status: superseded [{"part":"PR CI のキャッシュと並列分割による非破壊高速化","by":["docs/adr/0053-split-pr-ci-rust-jobs.md"]}]

## 文脈

`emet` は言語サーバー（LSP: Language Server Protocol、[ADR 0021](0021-lsp-full-features-workspace-and-utf16.md)）と継続的インテグレーション（CI: Continuous Integration、[.github/workflows/ci.yml](../../.github/workflows/ci.yml)）を備えているが、定量的な応答および実行時間の性能予算と、その超過を自動検知する仕組みがまだない。
人間がエディタで入力する際にひっかかりを感じない 60 FPS（Frames Per Second、1 秒あたりの描画回数）相当の応答目標は `16` ms（`1000 / 60` ms ≒ `16.6` ms）であり、開発者がプルリクエスト（以下 PR）の検証待ちで集中を切らさない完了目標は 5 分（`300` s）である。

一方、`emet` は `formal/LspUtf16.lean`（UTF-8 と UTF-16 変換の単調性および往復対応）、`formal/Termination.lean`（最適化停止性）、`formal/Fmt.lean`（整形の冪等性）、および `formal/TestScheduler.tla` 等の形式検証モデルと、`adr0001` から `adr0029` までの全結合テスト、静的 `musl` 契約、および 12 ターゲットのファジング検証（[ADR 0029](0029-untrusted-input-fuzzing-and-ci.md)）を備えている。
そのため、検証内容やテスト範囲を一切削減して速度を稼ぐのではなく、形式検証とテストの意味論を完全に保持したまま性能予算を設定し、両予算を安定して満たす高速化をあわせて行う必要がある。

## 調査した事項

現行リポジトリ（`7424989`、`ADR 0029` 統合後の `main`）の実測とソースコードから次の一次事実を確かめた。

- **LSP 応答時間の実測値（リリースビルド `~/.local/bin/emet lsp --stdio`、2026-12-09 計測）**：
  - 5 行の単一モジュールでは、`didOpen` が `11.142` ms、`didChange` 中央値が `0.922` ms、`textDocument/semanticTokens/full` 中央値が `0.136` ms、`textDocument/hover` 中央値が `0.067` ms、`textDocument/completion` 中央値が `0.452` ms であった。
  - 202 行（トップレベル関数 `100` 本）のモジュールでは、`didOpen` が `40.663` ms、`didChange` 中央値が `52.641` ms、`textDocument/semanticTokens/full` 中央値が `10.541` ms、`textDocument/hover` 中央値が `5.865` ms、`textDocument/completion` 中央値が `6.926` ms となり、特に `didChange` が `16` ms 予算の `3` 倍以上を超過していた。
- **LSP 処理の二次計算量と重複解析（[src/lsp.rs](../../src/lsp.rs)、[src/scope.rs](../../src/scope.rs)、[src/diagnostic.rs](../../src/diagnostic.rs)、[src/typesys.rs](../../src/typesys.rs)）**：
  - `encode_semantic_tokens_utf16`（[src/lsp.rs](../../src/lsp.rs) 1364–1400 行）および診断出力（4928–4929 行）は、トークンおよび診断ごとにテキスト先頭から `\n` と UTF-16 長を数える `utf8_offset_to_lsp_pos`（105–116 行）を繰り返し呼び出している。
  - `ScopeIndex::ref_at_offset` および `binder_at_offset`（[src/scope.rs](../../src/scope.rs) 512–526 行）はスパン索引を持たず、`refs` および `binders` の全要素を毎回線形探索している。
  - `resolve_symbol_at`（[src/lsp.rs](../../src/lsp.rs) 2789–2992 行）および `find_exact_top_level_decl_at`（2994–3066 行）は呼び出しごとに `scan_lossless_tokens` を再実行し、`update_document`（728–773 行）および `refresh_standalone`（775–825 行）は `resolve_module_scope` を 2 回呼び出し、`recover_parsed_prefix`（187–202 行）は構文エラー時に宣言境界を末尾から順次全パースしている。さらに `Span::from_source`（[src/diagnostic.rs](../../src/diagnostic.rs) 185–198 行）も毎回先頭から改行数を走査し、`TypeEnv::new`（[src/typesys.rs](../../src/typesys.rs) 958–1010 行）は毎回組み込み型と標準シグネチャの `BTreeMap` を再構築している。
- **PR CI 所要時間の実測値（GitHub Actions `CI` ワークフロー）**：
  - PR #39 が `355` s（`13:03:29Z` から `13:09:24Z`）、PR #40 が `257` s（`13:16:53Z` から `13:21:10Z`）、PR #41 が `314` s（`13:32:05Z` から `13:37:19Z`、内訳 `classify` `12` s、`rust` ジョブ `281` s のうち `cargo test --locked --all-targets` `157` s と `musl` テスト `77` s）であった。
  - [ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) の `fuzz` ジョブを含む PR #43（`7424989` へ統合済み）では、[.github/workflows/ci.yml](../../.github/workflows/ci.yml) に Cargo および `target` キャッシュが存在しないため、`CI/rust` が `282` s（`4m42s`）、`CI/fuzz` の 12 ターゲットが `228` s から `322` s（`3m48s` から `5m22s`）を要し、PR 全体で `300` s 予算を超過している。なお [Cargo.toml](../../Cargo.toml)（21 行）の `[profile.test] opt-level = 3` は暗号プリミティブ試験の実行速度維持のため [ADR 0012](0012-constant-time-crypto-and-kat-vectors.md) で設定されたものである。
- **リポジトリ群の予算書式と `tett23/dotfiles` `bin/budget-check`（`tett23/dotfiles` `bin/budget-check`）**：
  - `conformance-audit` 規約および `/Users/tett23/dotfiles/bin/budget-check`（1–352 行）は、6 列見出し `| 名前 | 指標と単位 | 比較 | 値 | 計測のコマンド | ADR |` を持つ `docs/budgets.md` を要求し、`--measure-to <ファイル>` と `--report-from <ファイル>` によるトークン非保持計測ジョブと Issue 報告ジョブの分離を規定している。
  - `bin/budget-check`（161–164 行）は計測コマンド実行時に `GH_TOKEN` および `GITHUB_TOKEN` を消去して実行する。そのため GitHub Actions API 履歴を集める処理は事前 `collect` ジョブへ分離して JSON ファイルとして `measure` ジョブへ渡す必要がある（同開発体制の `tett23/shem` `.github/workflows/ci-budget.yml` と同一構成）。なお `bin/budget-check` の最終変更コミットは `9b9e3f3e339ab69e0baf942d7d4a73359d11c3ea` である。

## 実装すること

### 1. 予算一覧の定義（`docs/budgets.md`）

リポジトリルートに `docs/budgets.md` を新設し、`bin/budget-check` 仕様に準拠する 6 列の表へ次の 5 つの予算を定める。

| 名前 | 指標と単位 | 比較 | 値 | 計測のコマンド | ADR |
| --- | --- | --- | --- | --- | --- |
| `LSP didChange 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh didChange` | `ADR 0030 A1` |
| `LSP semanticTokens/full 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh semanticTokens` | `ADR 0030 A1` |
| `LSP hover 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh hover` | `ADR 0030 A1` |
| `LSP completion 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh completion` | `ADR 0030 A1` |
| `プルリクエスト CI 所要時間` | `直近 20 件の第 95 百分位 (秒)` | `<=` | `300` | `sh scripts/ci/ci-latency.sh p95` | `ADR 0030 A2` |

### 2. LSP 応答計測スクリプトと 16 ms 以内への非破壊高速化（`scripts/bench/lsp-budget.sh`, `src/lsp.rs`, `src/scope.rs`, `src/diagnostic.rs`, `src/typesys.rs`, `src/lint.rs`）

- **決定的な LSP 計測スクリプト（`scripts/bench/lsp-budget.sh`）**：テストフィクスチャ（`tests/fixtures/lsp_bench_202.emet`、トップレベル関数 `100` 本の `202` 行モジュール）を用い、リリースバイナリ（環境変数 `EMET_BIN` 指定時はそれを優先し、未指定かつ未構築時は `cargo build --release --locked --bin emet` で構築）を起動して `didChange`、`semanticTokens`、`hover`、`completion` を各 `15` 回（ウォームアップ `3` 回後）計測し、中央値（小数第 3 位、`ms`）を標準出力の最終行へ出力する。`didChange`、`semanticTokens`、`hover`、および `completion` 以外の未知引数、引数の不足、または過剰な引数に対してはエラーメッセージを出して非 `0` で終了する。
- **事前構築 `Utf16LineIndex`（`src/lsp.rs`, `src/diagnostic.rs`）**：テキストの 1 パス走査で各行先頭バイト位置および非 ASCII 行のみ UTF-16 オフセット写像を構築する `Utf16LineIndex` を導入する。既存の公開関数 `utf8_offset_to_lsp_pos` と `lsp_pos_to_utf8_offset` の仕様（`formal/LspUtf16.lean` の境界、単調性、および往復対応定理）を 1 文字単位で維持したまま、`encode_semantic_tokens_utf16`、`publish_diagnostics_notif`、および `Span::from_source` 群（一括変換時は `Utf16LineIndex` 経由）の先頭再走査を $O(N + T)$ へ削減する。
- **`DocumentState` キャッシュと `ScopeIndex` 索引（`src/lsp.rs`, `src/scope.rs`）**：`DocumentState` に文書変更時 1 回生成した無損失トークン列（`Vec<LosslessToken>`）、`Utf16LineIndex`、およびマニフェスト探索結果（同一親ディレクトリ間の不要な再 `stat` 抑止）を保持する。`ScopeIndex` には開始バイト位置ソート済みインデックスを持たせて `ref_at_offset` と `binder_at_offset` を二分探索 $O(\log R)$ 化し、`semanticTokens` 内では 2 ポインタ $O(T + R)$ で属性を解決する。さらに `find_exact_top_level_decl_at` はキャッシュ済みトークン二分探索を用いる。
- **重複検査排除と `TypeEnv` 基盤共有（`src/lsp.rs`, `src/typesys.rs`）**：`update_document` の非ワークスペース経路における冗長な `placeholder_scope` の無条件解決を取り除き、`TypeEnv::new(None)` の不変ベース環境（プリミティブ型、組み込みシグネチャ、および組み込みクラス定義）を `std::sync::OnceLock` でプロセス内 1 回だけ構築して複製コストを最小化する。また `recover_parsed_prefix` の宣言境界探索には線形後方探索ではなく最大有効境界への二分探索を適用し、構文回復でも最悪計算量を $O((\log D) \cdot N)$ へ抑える。なお、高速化前後で `didChange` 診断、語彙トークン配列、ホバー本文、および補完候補列が意味論および位置とも完全一致することを統合テストで検証する。

### 3. PR CI 計測スクリプトと 300 s 以内への非破壊高速化（`scripts/ci/ci-latency.sh`, `scripts/ci/validate-budgets.sh`, `.github/workflows/ci.yml`, `.github/workflows/budget-ci.yml`）

- **CI 所要時間収集と計測スクリプト（`scripts/ci/ci-latency.sh`）**：サブコマンド `collect`、`p95`、および `summary` を備える POSIX シェルスクリプトを配置する。`collect` は `gh api` で対象リポジトリの `CI` ワークフローから非 `docs_only`（`rust` または分割後の `rust-test` ジョブがスキップされなかった）の成功済み `pull_request` 初回試行直近最大 `20` 件を取得し、キュー待ちを除くジョブ実行のクリティカルパス所要秒数を JSON で出力する。`p95` は環境変数 `EMET_CI_LATENCY_RECORDS` が指す JSON から第 `95` 百分位（`ceil(0.95 * N)` 位）の秒数を標準出力最終行に出力し、`EMET_CI_LATENCY_RECORDS` 未設定、件数 `0`、または JSON 不正時はエラーを出力して非 `0` で終了する。
- **PR CI のキャッシュと並列分割による非破壊高速化（[.github/workflows/ci.yml](../../.github/workflows/ci.yml)）**：現行のテスト項目、形式検証、静的 `musl` 検証、および 12 ターゲット `fuzz` 検証を一切削減せず、次の変更でクリティカルパスを `300` s 以下へ短縮する。
  1. `rust` ジョブを `rust-test`（`fmt`、`clippy`、`cargo test --locked --all-targets`）と `rust-musl`（`x86_64-unknown-linux-musl` + `+crt-static` ビルド、`ldd` 検査、`adr0007` と `adr0010` テスト、および `validate-budgets.sh` 検証）の 2 つの並列ジョブへ分割する。
  2. `actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9`（`v6.1.0`）を用い、`rust-test`、`rust-musl`、および `fuzz` ジョブの `~/.cargo` レジストリ、共有コンパイル済みビルド出力（`target/` および `fuzz/target/`）、ならびに `cargo-fuzz` 0.13.2 インストール済みバイナリ（`$HOME/.cargo/bin/cargo-fuzz`）をロックファイルおよびソースキーでキャッシュする。
  3. [Cargo.toml](../../Cargo.toml) の `[profile.test] opt-level = 3` は暗号プリミティブ性能維持のため変更せず、キャッシュ再利用によって再ビルド時間を吸収する。
- **予算検査と報告ワークフロー（`.github/workflows/budget-ci.yml` および `scripts/ci/validate-budgets.sh`）**：`conformance-audit` スキルと `bin/budget-check` のセキュリティ分離規約に従い、`workflow_run`（`workflows: [CI]`, `types: [completed]`）および `workflow_dispatch` で起動する 3 段ワークフローを追加する。
  - `collect` ジョブ：`github.event.workflow_run.event == 'pull_request' && github.event.workflow_run.conclusion != 'cancelled'`（または `workflow_dispatch`）時に対象 PR コードをチェックアウトせず、`actions: read` および `contents: read` 権限で `scripts/ci/ci-latency.sh collect` を実行し、収集 JSON `ci-latency.json` を `actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9`（`v7.0.2`）で保存する。
  - `measure` ジョブ：`contents: read` および `persist-credentials: false` の下で本体と `tett23/dotfiles`（`ref: 9b9e3f3e339ab69e0baf942d7d4a73359d11c3ea`）をチェックアウトし、`actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333`（`v8.0.2`）で取得した `ci-latency.json` へ `EMET_CI_LATENCY_RECORDS` を設定する。加えて `cargo build --release --locked --bin emet` でリリースバイナリを構築して `EMET_BIN` を設定し、`jq -e '.count >= 1'` を満たすとき（履歴 `0` 件時のみ計測スキップ）トークン非保持のまま `sh .budget-tools/bin/budget-check --measure-to "$RUNNER_TEMP/budget-results"` を実行する。
  - `report` ジョブ：対象リポジトリ本体をチェックアウトせず `tett23/dotfiles` のみをチェックアウトし、`contents: read` と `issues: write` 権限で `sh .budget-tools/bin/budget-check --report-from "$RUNNER_TEMP/budget-results"` を実行して `budget-violation` Issue を起票または更新する。
  - 加えて `rust-test` ジョブ（`.github/workflows/ci.yml`）の検証ステップとして `tett23/dotfiles`（`ref: 9b9e3f3e339ab69e0baf942d7d4a73359d11c3ea`）のチェックアウトおよび `cargo build --release --locked --bin emet` を行ったうえで `scripts/ci/validate-budgets.sh` を実行し、模擬 CI レコード（`count: 20`、`p95: 300`）を `EMET_CI_LATENCY_RECORDS` に渡して `bin/budget-check --measure-to` がエラー行 `E` を出さず全 5 行が `R` を返すことを毎回検証する。なお、両ワークフローのすべての外部アクションは完全長（40 桁）のコミット SHA で固定する（[ADR 0014](0014-test-runner-timeout-ci-pinning-and-formal-guards.md)、[ADR 0015](0015-ci-formal-verification-and-nightly-issues.md)）。

## 実装しないこと

- [Cargo.toml](../../Cargo.toml) の `[profile.test] opt-level = 3` の削除やダウングレード（[ADR 0012](0012-constant-time-crypto-and-kat-vectors.md) の暗号試験時間を悪化させない）。
- `CI` や `Formal` のテスト対象、静的 `musl` 検査、12 ターゲット `fuzz` スモーク、Lean 4 型検査、または TLC（Temporal Logic Model Checker）モデル検査の間引きや削除。
- `budget-violation` 検出時の PR ブロック（予算超過の追跡は `bin/budget-check` の Issue 起票および更新で行い、PR マージ自体はブロックしない）。
- `tett23/dotfiles` 本体や `bin/budget-check` スクリプト自体の変更。

## 不変条件

- I1: `tests/fixtures/lsp_bench_202.emet`（`202` 行および `100` 関数）に対してリリースバイナリの `emet lsp --stdio` が返す `didChange`、`semanticTokens/full`、`hover`、および `completion` の各中央値応答時間はすべて `16` ms 以下である。
- I2: 高速化後の `LspServer` および `Utf16LineIndex` は、任意の UTF-8、`\r\n`、およびサロゲートペア入力における `utf8_offset_to_lsp_pos` と `lsp_pos_to_utf8_offset` の変換結果（`formal/LspUtf16.lean` 準拠）、ならびに `didChange` 診断列、`semanticTokens` データ配列、`hover` 本文、および `completion` 候補集合を既存仕様と一致させる。
- I3: 非ドキュメント変更時の `CI` ワークフロー直近最大 `20` 件におけるクリティカルパス所要時間の第 `95` 百分位は `300` s 以下であり、分割後の並列ジョブ群（`rust-test`、`rust-musl`、`fuzz`）は既存の全テスト、`ldd` 検査、および `12` ターゲットスモーク検査をすべて維持する。
- I4: `docs/budgets.md` は `bin/budget-check` が要求する 6 列構造と `<=` 数値閾値（LSP 4 項目が `16`、CI が `300`）を満たし、`scripts/ci/ci-latency.sh` と `scripts/bench/lsp-budget.sh` は正常時に数値を最終行へ出力し、不正引数やレコード不足時に非 `0` で終了する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `sh scripts/bench/lsp-budget.sh` へ `didChange`、`semanticTokens`、`hover`、`completion` を指定 | いずれも最終行に `16.000` 以下の実数 ms を出力する | I1 |
| `sh scripts/bench/lsp-budget.sh unknown`（不正引数） | エラーを出力して非 `0` で終了する | I4 |
| サロゲートペア、`\r\n`、および構文エラーを含む複数モジュールの LSP 操作列 | `Utf16LineIndex` 変換結果、診断集合、トークン列、ホバー、および補完が仕様と一致する | I2 |
| 模擬 CI 履歴（`0` 件、環境変数未設定、破損 JSON、および正常 `20` 件）を `ci-latency.sh p95` へ投入 | `0` 件、環境変数未設定、および破損 JSON は非 `0` 終了、正常 `20` 件は第 `95` 百分位を出力する | I3, I4 |
| キャッシュ有効化およびジョブ並列化後の `CI` 実行および `validate-budgets.sh` 実行 | 全必須検査が通ったうえで CI 所要時間第 `95` 百分位 `<= 300` s、全 `budget-check` 結果行が `R` になる | I3, I4 |

## 受けいれ条件

- A1: `scripts/bench/lsp-budget.sh`、`tests/fixtures/lsp_bench_202.emet`、`Utf16LineIndex`、`DocumentState` キャッシュ、`ScopeIndex` 索引、`OnceLock` ベース環境、および `recover_parsed_prefix` 二分探索が実装され、既存全 LSP テストと等価性を保ったまま実機計測で 4 種の LSP 予算すべてが `16` ms 以下を満たす。
- A2: [.github/workflows/ci.yml](../../.github/workflows/ci.yml) のジョブ分割と `actions/cache` 最適化、`.github/workflows/budget-ci.yml` の 3 段 `bin/budget-check` ワークフロー、`scripts/ci/ci-latency.sh`、および `scripts/ci/validate-budgets.sh` が実装され、すべての外部アクションが完全長コミット SHA で固定され、実際の非ドキュメント変更 PR CI 時間が `300` s 以下であることを確認できる。
- A3: `docs/budgets.md`、[docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が整合し、`lean formal/*.lean`、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルドがすべて通過する。

## テスト設計

- ルートの統合テスト `tests/adr0030.rs` で次の識別子名の自動テストを実装し、あわせて手動および実機 CI 上での実測手順を分けて検証する。
  - `adr0030_i1_lsp_budget_fixture_all_operations_within_16ms`（リリースバイナリまたは `EMET_BIN` 下での `didChange`、`semanticTokens/full`、`hover`、`completion` 各中央値が `16` ms 以下であることを検証）
  - `adr0030_i2_lsp_optimizations_preserve_utf16_diagnostics_tokens_and_queries`（BMP すなわち基本多言語面、サロゲートペア、`\r\n`、および途中構文エラーを含む文書に対して、`Utf16LineIndex` と基準実装 `utf8_offset_to_lsp_pos` および `lsp_pos_to_utf8_offset` の全オフセット完全一致、ならびに診断、セマンティックトークン、ホバー、および補完の非破壊等価性を検証）
  - `adr0030_i3_ci_workflow_parallel_cached_and_preserves_all_checks`（[.github/workflows/ci.yml](../../.github/workflows/ci.yml) に `rust-test`、`rust-musl`、`fuzz` が揃い、従来チェック項目と SHA 固定 `actions/cache` が設定されていることを検証）
  - `adr0030_i4_budgets_table_and_measurement_scripts_contract`（`docs/budgets.md` の 6 列書式、模擬レコードに対する `scripts/ci/ci-latency.sh` の正常算出と異常拒否、`scripts/bench/lsp-budget.sh` の不正引数拒否、および `scripts/ci/validate-budgets.sh` 合格を検証）
  - `adr0030_a1_lsp_cache_typeenv_and_tests_adr0021_preserved`（`tests/adr0021.rs` の期待値と `Utf16LineIndex`、`DocumentState` キャッシュ、`ScopeIndex` 索引、`OnceLock` ベース環境の整合をプログラム的に検証）
  - 手動確認（`A1`）：`cargo build --release --locked --bin emet` 後、`sh scripts/bench/lsp-budget.sh` を `didChange`、`semanticTokens`、`hover`、`completion` の全 4 種で実行し、いずれも `16.000` ms 以下であることを実機で確認する。
  - `adr0030_a2_budget_ci_workflow_split_permissions_and_dotfiles_pinned`（`.github/workflows/budget-ci.yml` の `collect` / `measure` / `report` 権限分離、アーティファクト受け渡し、および `dotfiles` 固定 SHA 整合を検証）
  - CI 実測確認（`A2`）：PR 上で分割およびキャッシュ化後の `.github/workflows/ci.yml` と `.github/workflows/budget-ci.yml` が実行され、`CI` の実所要時間が `300` s 以下に収まったことを GitHub Actions の実行ログで確認する。
  - `adr0030_a3_docs_budgets_specs_readme_and_roadmap_synced`（`docs/budgets.md`、[docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の整合を検証）
  - 手動および CI コマンド確認（`A3`）：`lean formal/*.lean`、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルドのすべてがエラーなしで通過することを確認する。

## トレードオフ

- **LSP 内のキャッシュ保持とメモリ消費**：`DocumentState` ごとに `Vec<LosslessToken>` と `Utf16LineIndex` を保持するため開いている文書数に比例したメモリが増えるが、`1` ファイルあたりソース長の定数倍に収まり、対話クエリごとに再字句解析と再線形走査を行うコストを取り除ける利益が大きい。
- **`actions/cache` の活用とキャッシュ不在時の挙動**：キャッシュヒット時は再コンパイルを大幅に短縮して `300` s 以内へ収められる一方、大規模な依存更新直後のキャッシュミス時は初回ビルド時間を要する。ただし `rust-test`、`rust-musl`、および `fuzz` の並列化によってキャッシュミス時でもクリティカルパスが従来単一ジョブより短縮される。
- **PR ブロックの回避と Issue 追跡**：性能予算違反時に即座に PR マージを拒否すると環境揺らぎで開発が止まりやすいため、`conformance-audit` 標準どおり `workflow_run` の `budget-check` による `budget-violation` Issue 自動追跡を採る。

## 参考文献

- `tett23/dotfiles` `bin/budget-check`（コミット `9b9e3f3e339ab69e0baf942d7d4a73359d11c3ea`、計測と報告のジョブ分離仕様）
- `tett23/shem` `docs/adr/0056-budget-ci-latency.md`、`.github/workflows/ci-budget.yml`
- `tett23/peg-hs` `docs/adr/0102-judge-performance-budgets-in-ci.md`、`docs/budgets.md`、`scripts/lsp-budget.sh`
- `tett23/golem` `docs/adr/0392-budget-the-pull-request-ci-at-five-minutes.md`
