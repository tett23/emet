# emet のロードマップ

この文書は、`emet` にまだ無い項目、手作業の確かめが残っている項目、決まっていない事項、および課題にしなかった事項をまとめる。
現在の振る舞いは [仕様書（`docs/specifications.md`）](specifications.md) に書き、この文書には書かない。
「扱う事項」の節に載る項目は、どれも今の `emet` にはまだ無い。
どの項目も、着手するときに ADR（`docs/adr/`）を作成する。
`accepted-pending` または `superseded-pending` の ADR がある項目には「（未実装）」と書き、その ADR へリンクする。
実装を終えたら、その項目をこの文書から消し、振る舞いを `docs/specifications.md` に書く。

## リリースの予定

現在は基礎仕様の実装を終えた段階であり、v1 および FFI 対応を含む v2 のリリース時期は未定である。
これは今の時点の計画であり、今後の ADR と仕様策定の進展によって変わりうる。

## 扱う事項

項目は、上から順に実装できるように並べる。
ほかの項目に依る項目は、その項目の後に置く。

### フロントエンドとパーサ

- **`peg-hs` rc7 CLI との外部プロセス接続**：CST（具象構文木）と AST（抽象構文木）のデコーダ基盤（`src/peg_json.rs`）は実装済みである。`tett23/peg-hs` rc7（`tett23/peg-hs ADR 0105`）の正式リリース後に外部 `peg-hs` CLI の自動起動を接続する。

### 形式検証（Lean 4 および TLA+）

- **PR 時形式検証ゲート、夜間定期検証、および自動 Issue 起票（未実装）**：[ADR 0015](adr/0015-ci-formal-verification-and-nightly-issues.md) に基づき、`lean-toolchain`、`formal/TestScheduler.cfg`、および `.github/workflows/formal.yml` を実装する。
- **Lean 4 によるコンパイラ全体の完全停止性証明**：`mCore` の有界最適化パスに関する停止性モデル（`formal/Termination.lean`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）を拡張し、全最適化パスおよび `mSSA` 降下全体の停止性を完全証明する。
- **TLA+ または Lean 4 によるマルチスレッド動作保証の完全証明**：並列テストスケジューラの TLA+ 仕様（`formal/TestScheduler.tla`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）をもとに、生成コードと並列ランタイム全体のデータ競合および決定性をモデル検査と証明で検証する。

### 監査指摘のセキュリティおよび適合是正

- **パス封じ込め強制およびパーサ再帰深度上限（未実装）**：[ADR 0009](adr/0009-sandbox-path-containment-and-recursion-bounds.md) に基づき、サンドボックス symlink 隔離、`entry` 相対パス禁止、純粋テストの FS 分離、パーサ深度制限、および `formal/PathContainment.lean` を実装する。
- **Linux 完全 libc 非依存システムコール境界および macOS 信頼統合（未実装）**：[ADR 0010](adr/0010-linux-syscall-vdso-and-macos-trust.md) に基づき、インメモリ `PT_DYNAMIC` vDSO 解決、Linux ネットワークおよび FS の直接 syscall 化、`ldd` `"libc"` 検査、`Security.framework` 統合、および `formal/VdsoAndSyscall.lean` を実装する。
- **DNS リゾルバの DoS およびスプーフィング対策（未実装）**：[ADR 0011](adr/0011-dns-resolver-dos-and-spoofing-hardening.md) に基づき、254 バイト上限、ラベル内 `.` 禁止、UDP 応答検証、`trust-ad`/`CNAME`/`NODATA` 対応、実結合テスト、および `formal/DnsName.lean` を実装する。
- **暗号プリミティブの定数時間化および既知ベクタ完備（未実装）**：[ADR 0012](adr/0012-constant-time-crypto-and-kat-vectors.md) に基づき、P-256、AES-128、GHASH の定数時間化、RFC 6979、正規 DER 検証、全 KAT と 4 GiB SHA-256 実測、および `formal/CryptoConstTime.lean` を実装する。
- **TLS 1.2/1.3・X.509 修正およびコーパス適合検証（未実装）**：[ADR 0013](adr/0013-tls-x509-security-fixes-and-corpus-verification.md) に基づき、平文 `CloseNotify` 拒否、`CCS` 上限、暗号・RSA・センチネル修正、未知 `critical` 拡張拒否、RFC 9618、`BoGo`・`x509-limbo`、および `formal/TlsHandshake.tla` と `formal/X509Verify.lean` を実装する。
- **テストランナー実タイムアウト、状態機械照合、および CI ツールチェーン固定（未実装）**：[ADR 0014](adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md) に基づき、`timeout_ms` 強制打ち切り、CST `doctest`・JSON 整合、戻り値照合、`rust-toolchain.toml`、および TLA+ タイムアウト拡張を実装する。

## v2 で扱う事項（時期は未定）

- **FFI（Foreign Function Interface、他言語関数インタフェース）への対応**：v1 では libc 非依存および OpenSSL 非依存の自己完結ランタイムを維持して一般 FFI を持たず、v2 で外部言語（C ABI 等）との相互運用を行う FFI 機構を導入する。
導入にあたっては、Algebraic Effect による作用追跡、メモリ安全境界、およびマルチスレッド安全性（データ競合や停止性への影響分離）と両立する呼び出し規約を ADR で定める。

## 未決事項

- **`explain` 診断コードの先頭 2 桁割当**：`emet explain` の診断コードは `tett23/golem` とほぼ同じく `E` と 5 桁の数字を採る方針だが、先頭 2 桁のカテゴリ割当は言語と検査系の仕様がもうすこし固まった段階で決める（[emet CLI 仕様の提案](research/cli-specification-proposal.md)）。
- **テスト自動分割パラメータとワークスティーリングの不変条件**：微小テストの結合閾値や、TLA+ または Lean 4 で検証するワークスティーリングおよび並列スケジューラの不変条件は、しばらくテストランナーの実装と運用を進めて挙動を確かめた後に決める（[標準テストライブラリの仕様調査](research/testing-library-specification.md)）。
