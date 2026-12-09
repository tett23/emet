# ADR 0010: Linux 完全 libc 非依存システムコール境界、インメモリ vDSO 解決、および macOS 信頼検証統合

Status: superseded [{"part":"実装すること","by":["docs/adr/0025-mimoid-library-backend-and-mcor-v2.md"],"kind":"supplement","note":"Cargo [dependencies] に外部依存ゼロの mimoid クレートを許可しつつ静的 musl 非 libc 契約を維持"}]

## 文脈

[ADR 0007](0007-standard-library-and-independent-runtime.md) は Linux で `libc` に依存しない純粋システムコールと vDSO 呼び出し、および macOS での公式システム境界と信頼検証を定めた。
しかし 2026-12-08 の[セキュリティ監査記録](../audits/2026-12-08-security-audit.md)と[適合監査記録](../audits/2026-12-08-conformance-audit.md)において、`wall_time_secs` の vDSO 未接続、`parse_elf64_vdso_gettimeofday` の形式誤り、`RuntimeHostHandler` とネットワークおよび X.509 層での Rust `std`（Linux GNU 上の `libc`）残存、および `ldd` 検査での `"libc"` 確認漏れが明らかになった。

## 調査した事項

- `src/runtime/os.rs`（34〜97 行、348〜368 行）と Go 1.27.4 の `runtime/vdso_linux.go`（104〜158 行）を比較し、カーネルがプロセスに写像する vDSO にはファイル前提のセクションヘッダ（`e_shoff`、`SHT_DYNSYM`）ではなくメモリ上の `PT_LOAD` と `PT_DYNAMIC`（`DT_STRTAB`、`DT_SYMTAB`、`DT_VERSYM`、`DT_VERDEF`）および補助ベクトル `AT_SYSINFO_EHDR` を使う必要があることを確認した。
- `src/runtime/mod.rs`（17〜20 行、178〜271 行、307〜309 行）、`src/runtime/dns.rs`（9〜11 行等）、`src/runtime/x509.rs`（13 行等）が Rust `std` のファイルおよびソケット API を呼んでおり、`tests/adr0007.rs`（251 行）の `ldd` 検査が `["libssl", "libcrypto", "libresolv"]` のみ確認し `"libc"` を除外していたことを確認した。
- `src/runtime/os.rs`（344 行、371〜388 行、511 行、565 行）、`src/runtime/mod.rs`（278 行）、および `tests/adr0007.rs`（1004〜1017 行）において、`linux::getrandom` の `n == 0` 時無限ループ、`monotonic_nanos` の未検査乗算、`ns as i64` 符号ラップ、macOS `SigNote::new` の読み込み側 `O_NONBLOCK` 誤設定（Go `os_darwin.go:116-140` との乖離）、および `linux::openat` と `linux::fcntl` のテスト欠如を確認した。
- `src/runtime/x509.rs`（488〜495 行）は macOS 上でも `/etc/ssl/cert.pem` の固定読込のみを行い、`Security.framework`（Go `crypto/x509/root_darwin.go:16-126` 相当の `SecTrustEvaluateWithError`）を呼んでいないことを確認した。

## 実装すること

1. **インメモリ `AT_SYSINFO_EHDR` vDSO 解決と直接システムコール拡張**：
   - `os::linux` にて補助ベクトル `AT_SYSINFO_EHDR` を取得し、`PT_LOAD` と `PT_DYNAMIC` に基づく ELF64 vDSO シンボル解決を実装して `wall_time_secs` と `monotonic_nanos` から呼び出す（`AT_SYSINFO_EHDR` が無効な場合は直接システムコールへフォールバックする）。
   - `os::linux` にソケット系（`socket`, `connect`, `sendto`, `recvfrom`, `setsockopt`, `poll`）とファイルおよびプロセス系（`newfstatat`, `getdents64`, `execve`, `wait4`, `unlinkat`, `mkdirat`, `openat`, `read`, `write`, `close`）の直接システムコールラッパを実装し、Linux 上の `RuntimeHostHandler`、`dns`、`x509`、および `tls` から `std` の POSIX 呼び出しを置換する。
   - Linux ターゲットのビルド構成および `tests/adr0007.rs` の `ldd` 検査に `"libc"` 非依存チェックを必須として加える。
2. **OS プリミティブの安全性修正とテスト補完**：
   - `linux::getrandom` で戻り値 `n == 0` 時にエラー終了するよう修正し、`monotonic_nanos` で `checked_mul` と `checked_add` を使い、`mod.rs` の `ns as i64` ラップを排除する。
   - macOS の `SigNote` を Go 準拠の設計（書き込み側のみ `O_NONBLOCK`、読み込み側はブロッキング待機 `sigNoteSleep`）へ改め、単体テストで検証する。
   - `linux::openat` と `linux::fcntl` に対する明示的テストを追加する。
3. **macOS `Security.framework` 検証境界の実装**：
   - `x509.rs` の macOS パスで `libSystem.B.dylib` および公式フレームワーク ABI（`SecTrustCreateWithCertificates` と `SecTrustEvaluateWithError`）を用いたシステムルート信頼検証を実行し、さらに自前の `alreadyInChain` や `SAN` や `distrustedSPKIHashes` 検証と重ねる。
4. **Lean 4 による ELF 境界と時刻演算の形式検証**：
   - `formal/VdsoAndSyscall.lean` を追加し、インメモリ ELF64 `PT_LOAD` と `PT_DYNAMIC` の範囲計算および `sec * 10^9 + nsec` の検査付き演算が整数オーバーフローや範囲外参照を起こさない条件を定理として証明する。

## 実装しないこと

- 外部の `libc` クレート、`openssl` クレート、または非公式なカーネル内部番号に依る macOS 生システムコール。
- Linux 以外の未知ターゲット向け ELF vDSO 解析。

## 不変条件

- I1: Linux 向け `emet` ランタイムおよびテスト実行物の動的リンク検査は、`libssl`、`libcrypto`、`libresolv` に加えて `libc` への動的依存を持たない。
- I2: インメモリ vDSO 解析は `PT_LOAD` と `PT_DYNAMIC` に基づきメモリ境界内のみでシンボルを解決し、`AT_SYSINFO_EHDR = 0` や破損ヘッダ時はクラッシュせずシステムコールへフォールバックする。
- I3: `linux::getrandom` は `n == 0` を受けても無限ループせず、`monotonic_nanos` は桁溢れ時にパニックや不正ラップを起こさない。
- I4: macOS 環境の `CertPool` および TLS 検証はシステム公式の `Security.framework` 判定とカスタム X.509 検証の双方を満たさなければ証明書を受理しない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| Linux 上で生成バイナリの動的リンク依存を検査 | `libc`、`libssl`、`libcrypto`、`libresolv` のいずれも検出されない | I1 |
| 正常および破損した合成インメモリ `PT_DYNAMIC` vDSO イメージ、ならびに `AT_SYSINFO_EHDR = 0` | 正常時はシンボルアドレスを解決し破損時および 0 時はフォールバックする | I2 |
| `getrandom` の 0 返却模擬および `u64::MAX` 付近の秒数入力 | 無限ループせず明示的エラーを返す | I3 |
| macOS 上でシステム未信頼の自己署名証明書を検証（自前例外設定なし） | `Security.framework` 判定が拒否し検証全体が失敗する | I4 |

## 受けいれ条件

- A1: Linux ターゲットの直接システムコール経由で `RuntimeHostHandler`、`DnsResolver`、`CertPool`、`TlsStream` が動作し、`ldd` 検査が `"libc"` を含めて通過する。
- A2: macOS 環境でブロッキング `SigNote` および `Security.framework` 検証が動作し、`linux::openat` と `linux::fcntl` のテストが通過する。
- A3: `lean formal/VdsoAndSyscall.lean` が `sorry` なしで通過する。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0010 I1: Linux成果物がlibcを含め外部Cライブラリへ動的依存しない`
  - `ADR 0010 I2: インメモリPT_DYNAMIC解決とAT_SYSINFO_EHDR未設定時フォールバックが動作する`
  - `ADR 0010 I3: getrandomゼロ返却で停止し時刻乗算がオーバーフローしない`
  - `ADR 0010 I4: macOSでSecurity_frameworkの信頼判定がX509検証に統合されている`
  - `ADR 0010 A1: 直接syscall移行後のRuntimeHostHandlerとネットワークがLinuxで動作する`
  - `ADR 0010 A2: macOSブロッキングSigNoteとlinuxのopenatとfcntlが検証される`
  - `ADR 0010 A3: Lean4のVdsoAndSyscallモデルがsorryなしで検証される`

## トレードオフ

- Linux 向けにソケットとファイルとプロセスのシステムコールを直接維持する保守コストは高いが、[ADR 0007](0007-standard-library-and-independent-runtime.md) の「外部 libc 非依存の自己完結ランタイム」を名実ともに満たせる。
- macOS ではシステム公式フレームワーク ABI を利用するため動的共有キャッシュ経由のシステム依存がわずかに残るが、Apple の公式サポート境界とシステムキーチェーン信頼設定の尊重を両立できる。

## 参考文献

- [2026-12-08 セキュリティ監査記録](../audits/2026-12-08-security-audit.md)
- [2026-12-08 適合監査記録](../audits/2026-12-08-conformance-audit.md)
- [standard-library-specification.md](../research/standard-library-specification.md)
- [ADR 0007](0007-standard-library-and-independent-runtime.md)
