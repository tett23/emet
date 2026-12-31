# ADR 0029: 非信頼入力に対するファジング基盤の導入と境界検証

Status: superseded [{"part":"PR および main プッシュ時の fuzz ジョブの割り当て","by":["docs/adr/0055-share-pr-fuzz-builds.md"],"kind":"replace"},{"part":"定期 fuzz のスケジュール","by":["docs/adr/0057-move-fuzz-to-nightly-ci.md"],"kind":"replace"},{"part":"ファズターゲットの数","by":["docs/adr/0070-fit-peg-hs-into-ci-and-fuzzing.md"],"kind":"replace"}]

## 文脈

`emet` は外部クレート非依存の純粋 Rust 実装を基本とし、言語フロントエンド、バイナリとテキスト形式の符号化と復号器、C ABI（Application Binary Interface）、および独自ランタイムを単一クレートに備えている。
これらの構成要素は、外部ファイル、標準入力、IPC（Inter-Process Communication、プロセス間通信）ペイロード、C ポインタ経由のバイト列、およびネットワークから到来する非信頼入力を直接解釈する信頼境界に位置する。

これまでの各 ADR（[ADR 0009](0009-sandbox-path-containment-and-recursion-bounds.md)、[ADR 0010](0010-linux-syscall-vdso-and-macos-trust.md)、[ADR 0011](0011-dns-resolver-dos-and-spoofing-hardening.md)、[ADR 0012](0012-constant-time-crypto-and-kat-vectors.md)、[ADR 0013](0013-tls-x509-security-fixes-and-corpus-verification.md)、[ADR 0016](0016-emit-binary-mcore-ir.md)、[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md)、[ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md)、[ADR 0021](0021-lsp-full-features-workspace-and-utf16.md)、[ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md)、[ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md)、および [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md)）は、境界チェックと決定的な単体および結合テスト、さらに Lean 4 と TLA+（Temporal Logic of Actions）による形式検証を導入した。
しかし、計画済みのテストケースだけでは捉えにくい境界値、異常タグ列、部分入力、および複合変異入力を連続的に探索するカバレッジ誘導型ファジング基盤はまだ備わっていない。

一方、`emet` は本体の `[dependencies]` を外部依存ゼロの `mimoid` のみに限定し、`Cargo.lock` へ他のクレートを混入させない制約と、`x86_64-unknown-linux-musl` に `+crt-static` を組み合わせた libc 非依存静的ビルド契約を課している（[ADR 0007](0007-standard-library-and-independent-runtime.md)、[ADR 0010](0010-linux-syscall-vdso-and-macos-trust.md)、[ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md)）。
そのため、本 ADR は本体の依存グラフおよびビルド契約を一切変更しない隔離パッケージとして `cargo-fuzz`（libFuzzer）基盤を定義し、非信頼入力境界ごとのファズターゲット、実行制限と辞書、回帰テストへの還流規則、および CI（Continuous Integration、継続的インテグレーション）運用を定める。

## 調査した事項

現行リポジトリ（`ecfe09a`）および開発環境を調べ、次の一次事実を確かめた。

- **依存関係と静的ビルド契約（[Cargo.toml](../../Cargo.toml)、[tests/adr0025.rs](../../tests/adr0025.rs)）**：[Cargo.toml](../../Cargo.toml)（13–14 行）の `[dependencies]` は `default-features = false` を付けた `mimoid` のみであり、`tests/adr0025.rs`（50–84 行）の `adr0025_i1_cargo_deps_only_mimoid_and_static_musl_no_c_deps` が `Cargo.toml` と `Cargo.lock` に `emet` と `mimoid` 以外を含めないよう検査している。
- **CI 分類とワークフロー構成（[.github/workflows/ci.yml](../../.github/workflows/ci.yml)、[.github/workflows/docs.yml](../../.github/workflows/docs.yml)、[.github/workflows/formal.yml](../../.github/workflows/formal.yml)、[scripts/ci/classify-changes.sh](../../scripts/ci/classify-changes.sh)）**：[scripts/ci/classify-changes.sh](../../scripts/ci/classify-changes.sh)（28–43 行）は、`README.*`、`CONTRIBUTING.*`、`LICENSE.*`、および標準 `docs/` 配下の Markdown 以外を含む変更（`fuzz/` 配下や `.github/workflows/` を含む）で `docs_only=false` を出力する。[.github/workflows/ci.yml](../../.github/workflows/ci.yml) の `rust` ジョブ（31–58 行）は既定の安定版ツールチェーンで `cargo fmt --check`、`cargo clippy`、`musl` 静的ビルド、および `cargo test --locked --all-targets` を実行しており、Nightly ツールチェーンや `cargo-fuzz` を持たない。また、3 つのワークフローファイルはいずれも外部 GitHub Actions を完全長（40 桁）のコミット SHA で固定している。
- **ツールチェーンと既存リポジトリの運用実例（手元環境および `tett23/sofel` [ADR 0177](https://github.com/tett23/sofel/blob/main/docs/adr/0177-fuzz-targets-for-untrusted-paths.md)、0184、0186）**：手元の開発環境には `nightly-2026-11-01-aarch64-apple-darwin` と `cargo-fuzz 0.13.2` が導入済みである。また、同開発体制の `tett23/sofel`（`docs/adr/0177-fuzz-targets-for-untrusted-paths.md`、`0184-fuzz-limits-seeds-and-dictionaries.md`、`0186-fuzz-default-rss-limit-and-per-change-artifacts.md`、`fuzz/Cargo.toml`、`fuzz/run.sh`、`.github/workflows/fuzz-scheduled.yml`）は、`fuzz/Cargo.toml` に `[workspace] members = ["."]` を置いて親ワークスペースから分離し、`fuzz/nightly.txt`（`nightly-2026-11-01`）と `fuzz/run.sh` による `-max_len=20000 -timeout=10 -rss_limit_mb=2048 -malloc_limit_mb=256` の統一実行および定期ワークフローのコーパス引き継ぎを運用している。
- **言語フロントエンドおよび LSP（Language Server Protocol）の入力境界（[src/syntax.rs](../../src/syntax.rs)、[src/fmt.rs](../../src/fmt.rs)、[src/manifest.rs](../../src/manifest.rs)、[src/lsp.rs](../../src/lsp.rs)、[src/numeric.rs](../../src/numeric.rs)）**：[src/syntax.rs](../../src/syntax.rs) は `validate_source_bytes`（468 行）、`parse_module`（514 行、`MAX_SYNTAX_DEPTH = 256` は 511 行）、および `check_literal`（4370 行）、[src/numeric.rs](../../src/numeric.rs) は `parse_numeric_literal`（926 行）、[src/fmt.rs](../../src/fmt.rs) は `format_source`（51 行）、[src/manifest.rs](../../src/manifest.rs) は `parse_toml`（289 行、ネスト深度上限 `128`）、[src/lsp.rs](../../src/lsp.rs) は `utf8_offset_to_lsp_pos`（105 行）、`lsp_pos_to_utf8_offset`（121 行）、`recover_parsed_prefix`（174 行）、および `LspServer::handle_message`（561 行）を公開している。
- **データ交換、中間表現 IR（Intermediate Representation）、および埋め込み C ABI の境界（[src/cbor.rs](../../src/cbor.rs)、[src/json.rs](../../src/json.rs)、[src/peg_json.rs](../../src/peg_json.rs)、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、[src/vfs.rs](../../src/vfs.rs)、[src/embed.rs](../../src/embed.rs)、[src/ffi.rs](../../src/ffi.rs)）**：[src/cbor.rs](../../src/cbor.rs) は `parse_cbor`（40 行）、`parse_cbor_with_depth`（45 行）、および `encode_cbor`（288 行、`DEFAULT_MAX_CBOR_DEPTH = 256` は 22 行）、[src/json.rs](../../src/json.rs) は `parse_json`（125 行）、`parse_json_with_max_depth`（130 行）、および `render_json`（148 行、`DEFAULT_MAX_JSON_DEPTH = 256` は 9 行）、[src/peg_json.rs](../../src/peg_json.rs) は `decode_peg_json`（106 行）、`decode_peg_cbor`（1016 行）、`decode_peg_auto`（1058 行）、および `peg_ast_to_module`（1636 行）、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) は `parse_frontend_core_binary`（1126 行、`MCOR` すなわち mCore バイナリ形式を復号）と `FrontendCoreModule::validate_expr_depth`（970 行、`MCORE_MAX_EXPR_DEPTH = 4096` は 34 行、`MAX_EXACT_INT_WORDS = 64` は 35 行）を備える。[src/ffi.rs](../../src/ffi.rs) は `emet_engine_new`（170 行）、`emet_engine_free`（188 行）、`emet_load_memory_project`（234 行）、`emet_program_free`（314 行）、`emet_call_cbor`（331 行）、`emet_compile_cbor`（434 行）、`emet_ide_query_cbor`（519 行）、および `emet_buffer_free`（583 行）を提供し、`emet_call_cbor`（343 行）と `emet_compile_cbor`（452 行）は有効な `EmetProgram` ポインタを前提とし、4 関数いずれも `catch_unwind` で捕捉した予期せぬ Rust パニックを戻り値 `-1` へ写像する（299–303、418–422、502–506、568–572 行）。
- **ランタイムプロトコルおよびバイナリの入力境界（[src/runtime/dns.rs](../../src/runtime/dns.rs)、[src/runtime/x509.rs](../../src/runtime/x509.rs)、[src/runtime/tls.rs](../../src/runtime/tls.rs)、[src/runtime/crypto.rs](../../src/runtime/crypto.rs)、[src/runtime/os.rs](../../src/runtime/os.rs)）**：[src/runtime/dns.rs](../../src/runtime/dns.rs) は `decode_message`（448 行）、`read_name`（540 行）、および `parse_resolv_conf`（176 行、`MAX_DNS_PACKET_SIZE = 1232` は 23 行、`MAX_POINTER_JUMPS = 64` は 27 行）、[src/runtime/x509.rs](../../src/runtime/x509.rs) は `Certificate::from_der`（276 行）、`Certificate::from_pem`（391 行）、`Certificate::verify_hostname`（421 行）、および `CertPool::add_pem`（565 行、`DEFAULT_MAX_RSA_KEY_SIZE = 8192` は 29 行）を備え、ASN.1（Abstract Syntax Notation One）の DER（Distinguished Encoding Rules）および PEM（Privacy-Enhanced Mail）入力を処理する。[src/runtime/tls.rs](../../src/runtime/tls.rs) は `TlsRecord::decode_with_limit`（130 行）および `impl<S: Read + Write> TlsConnection<S>`（430 行、`connect` は 463 行、`accept_with_options` は 818 行）を備える。[src/runtime/crypto.rs](../../src/runtime/crypto.rs) は `parse_der_uint`（1822 行）と各種署名検証および認証付き暗号 AEAD（Authenticated Encryption with Associated Data）復号関数（889, 1186, 1739, 1949, 2094, 3172, 3501 行）を備える。[src/runtime/os.rs](../../src/runtime/os.rs) は 64 ビット ELF（Executable and Linkable Format、以下 ELF64）形式の vDSO（virtual Dynamic Shared Object）解析を行う `parse_elf64_vdso_gettimeofday`（402 行）と `parse_elf64_vdso_symbol`（173 行）、さらに `validate_linux_openat_args`（42 行）および `checked_timespec_nanos`（53 行）を備える。

## 実装すること

### 1. 隔離されたファジングパッケージ（`fuzz/`）

ルートの `Cargo.toml` および `Cargo.lock` から完全に切り離された独立パッケージとして `fuzz/` ディレクトリを配置する。
`fuzz/Cargo.toml` には `[workspace] members = ["."]` と `[package.metadata] cargo-fuzz = true` および `edition = "2024"` を設定し、`[dependencies]` は `libfuzzer-sys = "0.4.13"` と `emet = { path = ".." }` のみとする。
依存解決は専用の `fuzz/Cargo.lock` に固定し、ルートの `Cargo.toml` と `Cargo.lock` および `x86_64-unknown-linux-musl` 静的ビルド契約（[ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md)）へ外部依存を加えない。

ファジング作業時に生成されるビルド成果物と可変コーパスがリポジトリを肥大化させないよう、`fuzz/.gitignore` で `fuzz/target/`、`fuzz/corpus/`、および `fuzz/artifacts/` を追跡対象外とする。
代わりに、小規模で代表的な初期入力を `fuzz/seeds/<target>/` に、構文およびフォーマット語彙を `fuzz/dict/` にそれぞれ Git 管理で置く。
また、ターゲット間で共通するバイト分割ヘルパとメモリ専用ストリーム（`Read + Write`）を `fuzz/src/lib.rs` にまとめ、構造化生成のための新規クレート `arbitrary` 等は追加しない。
なお、各境界の入力検査自体はクレート `emet` の公開 API 上に直接定義されるため、ルートの統合テストからも `fuzz/src/lib.rs` に依存せず同じ公開 API と C ABI を直接呼び出して不変条件を検証できる。

### 2. ツールチェーン固定と統一実行スクリプト（`fuzz/nightly.txt`, `fuzz/run.sh`）

ツールチェーンとツール版は `fuzz/nightly.txt`（内容 `nightly-2026-11-01`）と `cargo-fuzz` `0.13.2` に固定する。
実行入口として POSIX `/bin/sh` 準拠の `fuzz/run.sh` を置き、ローカル開発者、プルリクエスト（以下 PR）時の CI スモーク実行、および定期ワークフローのすべてで同一のリソース上限と引数規則を強制する。

`fuzz/run.sh` の仕様は次のとおりとする。

- **引数形式**：`sh fuzz/run.sh [--seeds] <target> <seconds>` のみを受け付ける。`--seeds` 以外の未知オプション、引数の不足または過剰、`<target>` に登録外の名前やパス区切りを含む場合、`<seconds>` が `1` 未満の整数（`0` は libFuzzer の無制限実行 `-max_total_time=0` になるため禁止）または非数値の場合、あるいは `--seeds` 指定時に対応する `fuzz/seeds/<target>/` が空または不在の場合はエラーメッセージを出して非 `0` で終了する。
- **第 1 コーパス引数**：常に `fuzz/corpus/<target>` をディレクトリ作成のうえ libFuzzer の第 1 コーパス引数（新規発見入力の保存先）として渡す。`--seeds` が指定されたときのみ、`fuzz/seeds/<target>` を第 2 コーパス引数（読み取り専用初期シード）として追加する。
- **辞書と資源上限**：辞書ファイルは第 3 節のターゲット一覧表に定めた対応関係で決定し、`fuzz/dict/<辞書名>` が存在すれば `--` の後に `-dict=<辞書パス>` を渡す。すべての実行に共通して `-max_total_time=$seconds -max_len=20000 -timeout=10 -rss_limit_mb=2048 -malloc_limit_mb=256` を渡す。

### 3. 12 個のファズターゲットと境界不変条件（`fuzz/fuzz_targets/*.rs`）

`emet` のすべての非信頼入力境界を重複なく網羅するため、`fuzz/Cargo.toml` の `[[bin]]` として次の 12 ターゲットを定義し、各 `[[bin]]` に `test = false`、`doc = false`、および `bench = false` を設定する。

| ターゲット名 | 主な入口関数と対象境界 | 辞書（`fuzz/dict/`） | パニック禁止に加えて検証する性質 |
| --- | --- | --- | --- |
| `syntax_fmt` | `validate_source_bytes`、`parse_module`、`check_literal`、`parse_numeric_literal`、`format_source` | `syntax.dict` | `format_source` が `Ok(s)` を返したら再整形 `format_source(file, &s) == Ok(s)`（冪等性）と `parse_module` 成功が成り立つこと |
| `manifest_toml` | `parse_toml`、`find_manifest_root_with_provider` | `syntax.dict` | 深度 `128` 超過や異常キー列に対しパニックせず診断で拒否すること |
| `cbor_decode` | `parse_cbor`、`parse_cbor_with_depth`、`encode_cbor` | `json_cbor.dict` | `parse_cbor` が `Ok(v)` を返したら `encode_cbor(&v)` 後の `parse_cbor` が `Ok(v)` に一致すること |
| `json_decode` | `parse_json`、`parse_json_with_max_depth`、`render_json` | `json_cbor.dict` | `parse_json` が `Ok(v)` を返したら `render_json(&v)` 後の `parse_json` が `Ok(v)` に一致すること |
| `peg_payload` | `decode_peg_json`、`decode_peg_cbor`、`decode_peg_auto`、`peg_ast_to_module` | `json_cbor.dict` | 任意ペイロードでパニックせず、形式不良を `E01014` 等として返すこと |
| `mcor_decode` | `parse_frontend_core_binary`、`FrontendCoreModule::validate_expr_depth` | `mcor.dict` | 非正規フラグ、タグ範囲外、`MCORE_MAX_EXPR_DEPTH`（`4096`）超過、および `MAX_EXACT_INT_WORDS`（`64`）超過でパニックしないこと |
| `lsp_protocol` | `utf8_offset_to_lsp_pos`、`lsp_pos_to_utf8_offset`、`recover_parsed_prefix`、`LspServer::handle_message` | `json_cbor.dict` | 位置変換がパニックや境界外参照（OOB: Out-of-Bounds）を起こさず、`0..=text.len()` と行境界で単調であること |
| `embed_cabi` | `MemorySourceProvider::from_files`、`lint_project`、`emet_load_memory_project`、`emet_call_cbor`、`emet_compile_cbor`、`emet_ide_query_cbor`、`emet_buffer_free` | `json_cbor.dict` | 最小有効プロジェクトから得た `EmetProgram` に対する呼び出しを含め C ABI 戻り値が `catch_unwind` のパニック捕捉コード `-1` を返さず、ハンドルと `EmetBytes` を毎回解放すること |
| `dns_decode` | `decode_message`、`read_name`、`parse_resolv_conf` | なし | ポインタ圧縮循環（`MAX_POINTER_JUMPS = 64`）や切り詰めパケットで無限ループおよびパニックしないこと |
| `x509_der_pem` | `Certificate::from_der`、`Certificate::from_pem`、`CertPool::add_pem`、`Certificate::verify_hostname` | `tls_x509.dict` | 不正 ASN.1 DER および PEM 構造と巨大 RSA 鍵長（`DEFAULT_MAX_RSA_KEY_SIZE = 8192` 超過）をエラーで拒否すること |
| `tls_record` | `TlsRecord::decode_with_limit`、`TlsConnection::connect`、`TlsConnection::accept_with_options`（インメモリ `Read + Write`） | `tls_x509.dict` | 任意レコード長とハンドシェイク応答列（ClientHello、ServerHello、Certificate）に対し有限手順で終了しパニックしないこと |
| `crypto_and_os` | `parse_der_uint`、各種署名検証および AEAD 復号、`parse_elf64_vdso_gettimeofday`、`parse_elf64_vdso_symbol`、`validate_linux_openat_args`、`checked_timespec_nanos` | なし | 任意 DER 整数、非最短署名、悪意ある ELF64 ヘッダ、過剰時刻値、および NULL バイト列に対し OOB や算術パニックを起こさないこと |

各ターゲットは入力先頭から過大な計算時間やメモリ消費を招かないよう、C ABI 呼び出しの `step_limit`（例：`10_000` ステップ）と `max_return_spread`、および TLS レコード読取の上限バイト数（`-max_len=20000` に収まる有限スライス）で上界を揃える。
これにより、純粋な無限計算による `-timeout=10` の誤検知を防ぎつつパーサとデコーダの本質的な分岐を探索できる。

### 4. 回帰テストへの還流と CI ワークフロー（`.github/workflows/ci.yml`, `.github/workflows/fuzz-scheduled.yml`）

ファジング実行中にクラッシュ、パニック、`catch_unwind` の `-1` 応答、タイムアウト、または資源超過が見つかった場合は、必ず libFuzzer の最小化（`-minimize_crash=1` 等）で再現入力を縮小し、先に該当機能または `tests/` へ決定的な単体回帰テストを追加してから本体を修正する。
最小化入力はバイナリや JSON フィクスチャまたはバイト配列リテラルとしてリポジトリに残し、通常の `cargo test --locked --all-targets` で永続的に回帰防止を検証する。

CI では、コストと検出力を両立させるため次の 2 経路を運用する。

- **PR および `main` プッシュ時（`.github/workflows/ci.yml`）**：既存の `classify` ジョブが `docs_only != 'true'` を判定した場合のみ、新しく追加する `fuzz` ジョブを実行する。`fuzz` ジョブは `fuzz/nightly.txt` の toolchain と `cargo-fuzz --version 0.13.2 --locked` を入れ、全 12 ターゲット並列（`fail-fast: false`）でシード無しの短時間スモーク実行 `sh fuzz/run.sh <target> 30` を行う。いずれかが失敗した場合は `if: failure()` で `actions/upload-artifact` により `fuzz/artifacts/<target>` を保存する（`if-no-files-found: ignore`）。
- **定期実行ワークフロー（`.github/workflows/fuzz-scheduled.yml`）**：週 2 回（`cron: '23 3 * * 1,4'`、UTC）および `workflow_dispatch` で起動し、`permissions: contents: read`、タイムアウト `60` 分、`fail-fast: false` とする。全 12 ターゲット並列マトリクスで `actions/cache/restore` により前回コーパス（`fuzz-corpus-<target>-` プレフィックス）を復元した上で `sh fuzz/run.sh --seeds <target> 600` を実行し、`if: always()` で `actions/cache/save` によりコーパスを更新し、失敗時のみ `actions/upload-artifact` でクラッシュ成果物をアップロードする。なお、両ワークフローで使用するすべての外部アクションは完全長（40 桁）のコミット SHA で固定する（[ADR 0014](0014-test-runner-timeout-ci-pinning-and-formal-guards.md)、[ADR 0015](0015-ci-formal-verification-and-nightly-issues.md)）。

## 実装しないこと

- `emet` 言語本体や標準テストライブラリ（`src/testing/`）への `fuzz` キーワードおよび新しいテスト構文の追加（`emet` プログラム側の試験には既存の標準テストライブラリの `Property` と `Exhaustive` テストモードを維持する）。
- `fuzz/Cargo.toml` への `arbitrary` 等の追加外部クレート導入（構造化入力の切り出しは `fuzz/src/lib.rs` の軽量ヘルパで完結させ、サプライチェーンとビルド時間を増やさない）。
- インプロセス解析用共有および静的ライブラリ `libpeghs` の内部 Haskell および C 実装と外部プロセス `peg-hs` バイナリ本体に対するファジング（`emet` 側が責務を持つのは `src/peg_json.rs` のデコーダおよびスキーマ境界までとし、`peg-hs` 本体のファジングは `tett23/peg-hs` 側で行う）。
- OSS-Fuzz など外部クラウドファジング基盤との連携設定。

## 不変条件

- I1: 全 12 個のファズターゲット境界は、空バイト列、`-max_len=20000` 上限の任意バイト列、不正 UTF-8 列、および深度上限超過入力のすべてに対して Rust パニックを起こさず正常終了またはエラー値を返す。
- I2: `syntax_fmt` における `format_source` の `Ok` 出力は再整形に対して冪等であり、`cbor_decode` と `json_decode` の `Ok` 復号結果は再符号化後の再復号と同値であり、`embed_cabi` の 4 つの C ABI 呼び出し（`emet_load_memory_project`、`emet_call_cbor`、`emet_compile_cbor`、`emet_ide_query_cbor`）は `catch_unwind` のパニック捕捉コード `-1` を返さない。
- I3: `fuzz/Cargo.toml` は `[workspace] members = ["."]` によりルートから隔離されており、ルート `Cargo.toml` の `[dependencies]` は `mimoid` のみ、`Cargo.lock` は `emet` と `mimoid` のみを保ち、`x86_64-unknown-linux-musl` 静的ビルドへ新たな外部依存を追加しない。
- I4: `fuzz/run.sh` は存在しない `<target>`、`0` 以下（`-max_total_time=0` の無制限化防止）または非数値の `<seconds>`、およびシード不在時の `--seeds` を非 `0` 終了コードで拒否し、有効な実行時には `fuzz/corpus/<target>` を第 1 コーパス引数として明示対応表の辞書（対象のみ）と `-max_len=20000 -timeout=10 -rss_limit_mb=2048 -malloc_limit_mb=256` を適用する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空バイト列 `&[]` を全 12 ターゲット境界へ投入 | パニックせず終了または診断とエラー返却で終了する | I1 |
| `20000` バイト境界および深度 `257` と `4097` の超過入力（JSON、CBOR、構文、`MCOR`） | 深度と長さ上限エラーで拒否しスタックオーバーフローやパニックを起こさない | I1 |
| 構文有効な Emet ソース（`syntax_fmt`）、有効 CBOR（`cbor_decode`）、有効 JSON（`json_decode`） | 再整形の冪等性および再符号化と再復号の往復一致が成り立つ | I2 |
| 任意 CBOR ペイロードを `emet_load_memory_project`、`emet_ide_query_cbor`、および有効 `EmetProgram` に対する `emet_call_cbor` と `emet_compile_cbor` へ投入 | 戻り値 `-1` を返さず、`emet_program_free` と `emet_buffer_free` で解放できる | I2 |
| ルートで `adr0025_i1_cargo_deps_only_mimoid_and_static_musl_no_c_deps` と `musl` ビルドを実行 | `[dependencies]` は `mimoid` のみ、`Cargo.lock` は `emet` と `mimoid` のみで成功する | I3 |
| `sh fuzz/run.sh invalid 1`、`sh fuzz/run.sh cbor_decode 0`、`sh fuzz/run.sh cbor_decode -1`、`sh fuzz/run.sh --seeds cbor_decode 1`（シード空） | 引数エラーまたはシード不在エラーを出力し非 `0` で終了する | I4 |

## 受けいれ条件

- A1: `fuzz/`（`fuzz/Cargo.toml`、`fuzz/Cargo.lock`、`fuzz/nightly.txt`、`fuzz/run.sh`、`fuzz/.gitignore`、`fuzz/src/lib.rs`、`fuzz/dict/`、`fuzz/seeds/`、および 12 個の `fuzz/fuzz_targets/*.rs`）が構成され、`fuzz/nightly.txt` 固定 toolchain と `cargo-fuzz 0.13.2` で全 12 ターゲットがビルドでき、各ターゲットでシード付き短時間ファズ実行にクラッシュとパニックなしで成功する。
- A2: `.github/workflows/ci.yml` に PR 時短時間ファズジョブ、`.github/workflows/fuzz-scheduled.yml` に週 2 回定期ファズワークフローが追加され、すべての外部アクションが完全長コミット SHA で固定され、`classify-changes.sh` が `fuzz/` 配下の変更を非ドキュメント変更として扱うことを検証できる。
- A3: ルートの `cargo test --locked --all-targets`（`tests/adr0025.rs` と `tests/adr0029.rs` を含む）および `x86_64-unknown-linux-musl` 静的ビルドが既存どおり成功し、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [docs/roadmap.md](../roadmap.md) が整合する。

## テスト設計

- ルートの統合テスト `tests/adr0029.rs`（安定版ツールチェーンで実行可能）で次の識別子名の自動テストを実装し、さらに Nightly と `cargo-fuzz` を必要とする実ビルドとスモーク実行を CI の `fuzz` ジョブおよび受け入れ時の手動確認として実施する。
  - `adr0029_i1_all_fuzz_targets_survive_empty_boundary_and_max_len_inputs`（`emet` 公開 API に対して空入力、`20000` バイト境界、不正 UTF-8、および深度超過入力を投入してもパニックせず、12 個の `fuzz/fuzz_targets/*.rs` が対応入口を呼ぶことを検証）
  - `adr0029_i2_fmt_cbor_json_roundtrip_and_cabi_no_panic_code`（`format_source` 冪等性、CBOR と JSON の往復同値性、および 4 つの C ABI 関数が `-1` を返さないことを検証）
  - `adr0029_i3_fuzz_workspace_isolated_from_root_cargo_and_musl`（`fuzz/Cargo.toml` の `[workspace]` 隔離、ルート `Cargo.toml` と `Cargo.lock` の不変、および `fuzz/Cargo.lock` 分離を検証）
  - `adr0029_i4_fuzz_run_sh_validates_args_seeds_dict_and_limits`（`fuzz/run.sh` の不正引数、`0` 以下秒数、およびシード不在時の非 `0` 終了と、明示辞書対応表、第 1 引数 `fuzz/corpus/<target>`、および `-max_len=20000 -timeout=10 -rss_limit_mb=2048 -malloc_limit_mb=256` 適用を検証）
  - `adr0029_a1_all_twelve_fuzz_targets_registered_with_dict_and_seeds`（`fuzz/Cargo.toml` の全 12 ターゲット定義、辞書とシード配置、および `fuzz/nightly.txt` の整合を検証）
  - 手動および `fuzz` ジョブ確認（`A1`）：`cargo +$(cat fuzz/nightly.txt) fuzz build` により全 12 ターゲットが警告エラーなしでビルドでき、`sh fuzz/run.sh --seeds <target> 1` が各ターゲットでクラッシュとパニックなく終了することを実機で確認する。
  - `adr0029_a2_ci_and_scheduled_fuzz_workflows_pinned_and_classified`（`.github/workflows/ci.yml` の `fuzz` ジョブ、`.github/workflows/fuzz-scheduled.yml` の `cron` とキャッシュとアーティファクト設定、外部アクションの完全長コミット SHA 固定、および `classify-changes.sh` の分類判定を検証）
  - `adr0029_a3_docs_specs_readme_roadmap_and_musl_synced`（[docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) との整合を検証。合わせて `cargo test --locked --all-targets` と `x86_64-unknown-linux-musl` + `+crt-static` ビルドの通過を確認する）

## トレードオフ

- **本体ワークスペースからの隔離と開発体験**：`fuzz/Cargo.toml` を `[workspace]` で分離することでルートの `cargo test` や IDE の workspace 解決には `fuzz/` が直接含まれなくなるが、ルートの「`mimoid` のみ依存、`Cargo.lock` 2 パッケージ限定、`musl` libc 非依存」という契約を損なわずに `libfuzzer-sys` を使える利益が上回る。
- **PR CI での短時間ファズと定期実行の分担**：PR 時に 12 ターゲット × 30 秒のシード無しスモークを実行するため CI の並列枠を消費するが、`docs_only` 時には `classify` で丸ごとスキップでき、重大なパニックやメモリ破損をマージ前に早期検出しつつ深い探索は週 2 回 600 秒の定期実行へ逃がせる。
- **インメモリ C ABI と構造化ヘルパの手書き**：`arbitrary` クレートを入れず `fuzz/src/lib.rs` の軽量スライス分割で構造化するため複雑な意味論を持つ構文木の到達率はシードと辞書に依存しやすいが、クレート供給網や `cargo-fuzz` 版更新に伴う摩擦を最小化でき、`syntax.dict`、`mcor.dict`、および小サイズシードの組み合わせで十分な分岐網羅が得られる。

## 参考文献

- LLVM Project: libFuzzer – a library for coverage-guided fuzz testing (<https://llvm.org/docs/LibFuzzer.html>)
- Rust Fuzz Book: Using `cargo-fuzz` (<https://rust-fuzz.github.io/book/cargo-fuzz.html>)
- `tett23/sofel` [ADR 0177](https://github.com/tett23/sofel/blob/main/docs/adr/0177-fuzz-targets-for-untrusted-paths.md) (`docs/adr/0177-fuzz-targets-for-untrusted-paths.md`), [ADR 0184](https://github.com/tett23/sofel/blob/main/docs/adr/0184-fuzz-limits-seeds-and-dictionaries.md) (`docs/adr/0184-fuzz-limits-seeds-and-dictionaries.md`), [ADR 0186](https://github.com/tett23/sofel/blob/main/docs/adr/0186-fuzz-default-rss-limit-and-per-change-artifacts.md) (`docs/adr/0186-fuzz-default-rss-limit-and-per-change-artifacts.md`)
