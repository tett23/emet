# ADR 適合性および予算監査の記録

- **日付**: `2026-12-08`
- **読んだコミット**: `a9fb6e57762db160c73be7be709978ec948c891c`
- **範囲**: リポジトリ全体
- **使ったモデル**: メイン Gemini 4 Carbon / `auditor`（モデル名非開示、本人報告「不明」）
- **指定した推論の強さ**: 指定なし
- **`auditor` の推論の強さ**: `EFFORT LEVEL: 1.00`
- **作業ツリー比較**: 監査の前後で作業ツリーは変わらなかった。

## 実行環境と検証出力

- 実行環境 OS: `Darwin dione4.local 27.0.0 Darwin Kernel Version 27.0.0: Tue Aug 11 21:22:49 PDT 2026; root:xnu-13432.1.9~1/RELEASE_ARM64_T6000 arm64`（`uname -a`）
- `cargo fmt --check` -> 終了コード `0`
- `cargo clippy --all-targets --locked -- -D warnings` -> 終了コード `0`（`Finished dev profile ... in 6.46s`）
- `cargo test --locked --all-targets` -> 終了コード `0`（unit `5 passed`, `adr0001` `7 passed`, `adr0002` `7 passed`, `adr0003` `7 passed`, `adr0004` `7 passed`, `adr0005` `7 passed`, `adr0007` `7 passed` [29.13s], `adr0008` `7 passed`, 計 54 件すべて成功・0 skipped）
- `sh scripts/test-check-translations.sh && sh scripts/ci/test-classify-changes.sh && sh scripts/ci/test-check-docs-links.sh && sh scripts/ci/check-docs-links.sh` -> 終了コード `0`（`all 7 translation check cases passed`, `all classify-changes tests passed`, `all check-docs-links tests passed`）
- `adr-guard check-range $(git rev-list --max-parents=0 HEAD) HEAD --allow-status --allow-links && sh scripts/check-translations.sh range $(git rev-list --max-parents=0 HEAD) HEAD` -> 終了コード `0`

## Section 3: Conformance Audit

### 未実装（`accepted-pending`、違反には数えない）
- **[ADR 0006](../adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)** (`docs/adr/0006-evaluator-to-compiler-transition-cli-and-verification.md`, `Status: accepted-pending`): `build`・`repl`・`lint`・`fmt`・`lsp` サブコマンド、`mCore` / `mSSA` / `emetc` コンパイルバックエンドと差動テスト、`peg-hs` CLI プロセス連携、Lean 4 / TLA+ 形式検証モデルおよび証明が未実装（CLI では `test`・`explain`・`help` のみ実装）。

### `accepted` ADR の適合監査

1. 観点: [ADR 0007](../adr/0007-standard-library-and-independent-runtime.md) 違反（libc 非依存・vDSO・macOS Trust・BoGo/x509-limbo/RFC 9618/テスト範囲） / 重大度: 高
   根拠: `docs/adr/0007-standard-library-and-independent-runtime.md:24-29, 40, 56, 60-67`; `src/runtime/os.rs:34-97, 348-368`, `src/runtime/mod.rs:17-20, 178-319`, `src/runtime/x509.rs:425-496, 506`, `src/runtime/tls.rs:1413`, `tests/adr0007.rs:244-258, 1019-1304`。
   何が問題か:
   - 「実装すること 2」「不変条件 I2」に反し、vDSO が未接続で `RuntimeHostHandler` / `dns` / `x509` が Rust `std` (`libc`) に依存しており、`tests/adr0007.rs:251` の `ldd` 検査が `"libc"` の検証を省いている。
   - 「実装すること 3, 4」「受けいれ条件 A3」「テスト設計」に反し、`BoGo` シム連携および `x509-limbo` (`limbo.json`) コーパスが未導入、macOS `Security.framework` / RFC 9618 ポリシー検証 / 既定 `distrustedSPKIHashes` / RSA TLS ハンドシェイク / `Net.tlsGet` 配線が欠落している。
   - テスト名: `adr0007_i1`〜`i4`, `adr0007_a1`〜`a3` が `tests/adr0007.rs` に存在し全通（ただし `os::linux` 経路は macOS 上では「未確認」）。

2. 観点: [ADR 0002](../adr/0002-project-manifest-and-module-resolution.md) 違反（プロジェクト外パス探索） / 重大度: 中
   根拠: `docs/adr/0002-project-manifest-and-module-resolution.md:27`（「任意のプロジェクト外パスへの無制限な相対パス探索」を実装しない）, `src/manifest.rs:166-169`, `src/module.rs:716-717`。
   何が問題か: `EmetManifest::resolve_entry_file` (`src/manifest.rs:167-169`) が `[package].entry` の `..` や絶対パスを拒否せず、パッケージ外の任意ファイルを参照できてしまう。
   確認済み（問題なし）: 循環参照検出、`emet.toml` 起点解決、`pub`/`pub(package)`/`pub(super)`/`pub(in <path>)` 可視性制御、テスト名 `adr0002_i1`〜`i3`, `adr0002_a1`〜`a3` (`tests/adr0002.rs`) は全通。

3. 観点: [ADR 0008](../adr/0008-integrated-testing-library-and-parallel-runner.md) 細部乖離（`doctest` の CST 経路未使用、並列状態機械の戻り値未照合、空スイート JSON メタデータ固定） / 重大度: 低
   根拠: `docs/adr/0008-integrated-testing-library-and-parallel-runner.md:34`, `src/testing/emet_bridge.rs:84-86, 146`, `src/testing/state_machine.rs:166-176`。
   何が問題か: `run_emet_tests` (`emet_bridge.rs:146`) は `extract_doctests_from_cst` ではなく `extract_doctests_from_source` を呼んでおり、`files.is_empty()` かつ `--format json` 時に `seed:1, jobs:1` をハードコードする (`85` 行)。また `check_state_machine_parallel` (`state_machine.rs:166-176`) は各コマンドが `Ok` かのみ確認し、出力値 `O` がモデルの遷移結果と一致するか照合していない。
   確認済み（問題なし）: テスト名 `adr0008_i1`〜`i4`, `adr0008_a1`〜`a3` (`tests/adr0008.rs`)、エフェクト境界、`-j` 決定論、LPT + `test-timings.bin` + `emet test timings` は全通。

4. 観点: 文書と採択済み ADR・実態との矛盾 (`README.md`, `README.ja.md`, `docs/specifications.md`, `docs/roadmap.md`) / 重大度: 高
   根拠: `README.md:14, 70, 73`, `README.ja.md:14, 70, 73`, `docs/specifications.md:4` vs `161-168`, `docs/roadmap.md:4-8, 26-27`, `.github/workflows/ci.yml:1-41`。
   何が問題か:
   - `README.md:14` / `README.ja.md:14` および `docs/specifications.md:4` が「基礎 ADR は現在 `accepted-pending` で言語処理系は未実装段階」と記述しており、ADR `0001`〜`0005`, `0007`, `0008` が `accepted` かつ実装済みであること（同じ `docs/specifications.md:161-168` の表とも）矛盾する。
   - `README.md:70` / `README.ja.md:70` が「CI は Docs ワークフローのみで Rust のビルドやテストを行わない」と虚偽を記載している（`.github/workflows/ci.yml` で `fmt` / `clippy` / `cargo test` を実行中）。
   - `README.md:73` / `README.ja.md:73` が「最小クレート骨格のプレースホルダテスト」と記述している。
   - `docs/roadmap.md:4-8` は「ロードマップには今の `emet` にまだ無いものだけを書く」と定義しつつ、`26-27` 行で実装済みの「木構造評価器と言語核」「`emet test`」を未実装項目見出しに残したまま括弧書きで「実装済み」と併記している。

5. その他の採択済み ADR の確認結果（問題なし）
   - **[ADR 0001](../adr/0001-language-core-syntax-and-evaluation.md)** (`tests/adr0001.rs`): `実装すること`・`実装しないこと`・`adr0001_i1`〜`i4`, `adr0001_a1`〜`a3` の 7 テスト全通を確認。
   - **[ADR 0003](../adr/0003-type-system-hkt-dependent-refinements.md)** (`tests/adr0003.rs`): `実装すること`・`実装しないこと`・`adr0003_i1`〜`i4`, `adr0003_a1`〜`a3` の 7 テスト全通を確認。
   - **[ADR 0004](../adr/0004-algebraic-effects-and-open-row-syntax.md)** (`tests/adr0004.rs`): `実装すること`・`実装しないこと`・`adr0004_i1`〜`i4`, `adr0004_a1`〜`a3` の 7 テスト全通を確認。
   - **[ADR 0005](../adr/0005-diagnostic-principles-and-explain.md)** (`tests/adr0005.rs`): `実装すること`・`実装しないこと`・`adr0005_i1`〜`i4`, `adr0005_a1`〜`a3` の 7 テスト全通、および `src/` 内の実使用 `E[0-9]{5}` コードが `src/explain.rs` と 1 対 1 一致することを確認（`E00000` は `src/diagnostic.rs:76` の到達不能フォールバックのみ）。

### 予算監査
- **予算なし**: `docs/budgets.md` は存在せず、`rg -n -i '予算|budget' docs README.md README.ja.md` も一致 `0` 件（`rg_exit=1`）。

## 未確認事項

- **Linux (`x86_64` / `aarch64`) 上でのビルド・実動**: 本監査は macOS `arm64`（`Darwin 27.0.0`）上で実施したため、`src/runtime/os.rs:115-410` の `#[cfg(target_os = "linux")]`（`syscall6`, `getpid`, `pipe2`, `read_fd`, `write_fd`, `close_fd`, `openat`, `fcntl`, `clock_gettime_monotonic`, `wall_time_secs`, `getrandom`, `nanosleep_ms`）、`CertPool::load_linux_roots`、および `tests/adr0007.rs:245-258` (`ldd`) と `:1004-1017` の実行結果は **未確認**（特に `linux::openat` と `linux::fcntl` は `tests/adr0007.rs:1004-1017` にもテストが無い）。
- **外部実ネットワークに対する DNS / TLS 接続**: 外部 DNS サーバおよびインターネット上の実 TLS サーバへの接続検証は未実施（`tests/adr0007.rs` のローカルループバックのみ実行確認）。
