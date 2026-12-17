# Emet の libc と OpenSSL 非依存における責任分界と Go ランタイムの実装方式

## 概要

本調査は、Emet を libc および OpenSSL に依存させない方針について、Emet 側とコンパイラバックエンド `mimoid` 側のどちらで対応すべきか、および先行実装である Go（`go1.27.4`）がどのように OS 境界と TLS と証明書検証を実現しているかを整理する。

結論として、OpenSSL 非依存および OS 境界のランタイム機能（TLS、暗号、X.509 検証、DNS、Linux 直接システムコールと vDSO）は **Emet 側**、`mimoid` が生成するネイティブオブジェクト（`.o` と `.a`）から `libc`（`calloc` と `free`）への外部シンボル参照を排除する場合は **mimoid 側** で担う分担が適切である [P1][P2][P3][P4][P5]。
一方、Go 1.27.4 は Linux では `syscall` / `SVC` 命令と vDSO（仮想動的共有オブジェクト）により libc を使わずに静的バイナリを生成し、macOS では `//go:cgo_import_dynamic` で `/usr/lib/libSystem.B.dylib` と `Security.framework` / `CoreFoundation.framework` を呼び出し、`crypto/tls` により OpenSSL に依存しない TLS 実装を備えている [P6][P7][P8]。

未確認事項として、Windows（`kernel32.dll` や `Crypt32.dll` 等）の詳細行番号、Linux 動的リンク時の `CGO_ENABLED=1` 経路、および `x86_64-unknown-linux-musl` における最終バイナリの `nm` / `ldd` 実測は本調査の対象外とし、手元環境で確認していない。

## 範囲と方法

調査対象は次の 3 つである。

- Emet リポジトリ（`09d804ec24d854619d2552bc9f7b13305d5aa419`）の `Cargo.toml`、`build.rs`、`src/runtime/`（`mod.rs`、`os.rs`、`crypto.rs`、`tls.rs`、`dns.rs`、`x509.rs`）、および関連 ADR（[ADR 0010](../adr/0010-linux-syscall-vdso-and-macos-trust.md)〜[ADR 0013](../adr/0013-tls-x509-security-fixes-and-corpus-verification.md)、[ADR 0025](../adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0071](../adr/0071-embed-the-parser-compiled-by-mimoid.md)）。
- mimoid リポジトリ（`bd58e5299905920d31942425c2497320c3ed3622`）の `Cargo.toml` およびネイティブコード生成器（`src/native/mod.rs`、`src/native/aarch64.rs`、`src/native/x86_64.rs`）。
- Go 1.27.4（`darwin/arm64` に導入済みの `GOROOT=/Users/tett23/.local/share/mise/installs/go/1.27.4`）の標準ライブラリソース（`runtime/`、`crypto/x509/`、`crypto/tls/`、`net/`）。

対象外として、Windows 向けランタイムソース、GHC ランタイム（GHC RTS、Haskell プログラムの実行時システム）内部の C 依存、およびベンチマーク計測は除外した。
検索にはローカルで `rg` を用い、検索語として `libSystem.B.dylib`、`cgo_import_dynamic`、`SecTrust`、`SYSCALL`、`let as_exe`、`extern_imports`、`calloc`、`free`、`vdso` を使用した。

## 詳細

### 1. Go（go1.27.4）が libc と OpenSSL 非依存を実現する仕組み

Go は OS ごとにシステムコール経路を切り替え、暗号と TLS は標準ライブラリ内で完結させている。

| 観点 | Linux（Go 1.27.4） | macOS（Go 1.27.4） | 根拠 | 限界 |
| --- | --- | --- | --- | --- |
| システムコール経路 | アセンブリから `SVC` / `SYSCALL` 命令を直接発行し libc を呼ばない | `//go:cgo_import_dynamic` と `libcCall` で `/usr/lib/libSystem.B.dylib` を呼ぶ | [P6] | Windows 実装は未読 |
| 高速時刻取得 | メモリ上の ELF64 vDSO（`vdso_linux*.go`）を解決して呼び出す | `libSystem` のトランポリン（`nanotime_trampoline`）経由で呼ぶ | [P6] | vDSO 非搭載カーネル時のフォールバック細部は未読 |
| TLS 実装 | `src/crypto/tls/` 配下の Go ソースで実装され OpenSSL に依存しない | 同左（`src/crypto/tls/` 配下の Go ソースで実装） | [P8] | 個別暗号スイートやハンドシェイクの細部行番号は未確認 |
| ルート証明書検証 | `crypto/x509/root.go` が PEM バンドルファイル（`/etc/ssl/certs/ca-certificates.crt` 等）を直接読む | `//go:cgo_import_dynamic` で `Security.framework`（`SecTrustEvaluateWithError` 等）を呼ぶ | [P7] | `crypto/x509/root.go` 全体の網羅読解は未実施 |
| 名前解決（DNS） | `CGO_ENABLED`（cgo 有効化フラグ）が `0` のとき純粋 Go リゾルバを使用 | `net/conf.go` の判定に従い純粋 Go またはシステム経路を選択 | [P6] | `net/conf.go` 257 行目以降の分岐全体は未読 |

観察事実として、macOS 版の Go は `cgo` を無効化（`CGO_ENABLED=0`）しても `/usr/lib/libSystem.B.dylib` とシステムフレームワーク（`Security.framework` および `CoreFoundation.framework`）への動的リンク宣言を伴う実装になっている一方、Linux 版の Go はシステムコール命令の直接発行とファイルベースの証明書読み込みを行っている [P6][P7]。
この違いの背景には、Apple が macOS で生システムコール番号の互換性を保証しないのに対し Linux はカーネル ABI の後方互換性を維持しているという OS 側の設計方針がある（本段落の背景解釈は OS 側の性質に基づく一般的解釈であり、Go のソースファイル内の記載ではない）。

### 2. Emet と mimoid の現状と責任分界

Emet と mimoid は、どちらも外部 Rust クレート依存を持たない構成で設計されているが、生成バイナリレベルでの `libc` シンボル依存は層ごとに分かれている。
なお、Emet の [ADR 0010](../adr/0010-linux-syscall-vdso-and-macos-trust.md) は `ADR 0025` により一部置き換え（`superseded`）となり、`Cargo.toml` での `mimoid` 依存を許可する契約へ更新されている [P3]。

| 層と項目 | 現状の実装 | 根拠 | 担当すべき側 |
| --- | --- | --- | --- |
| Rust クレート依存 | `emet/Cargo.toml`（`mimoid` のみ）および `mimoid/Cargo.toml`（依存なし）ともに `libc` / `openssl` クレート非依存 | [P1][P4] | 双方（現状維持） |
| OS 境界と時刻取得 | Linux `x86_64` と `aarch64` で `syscall` / `svc #0` 直接発行と ELF64 vDSO 解決（`src/runtime/os.rs`） | [P2][P3] | Emet 側 |
| 暗号と TLS と DNS | OpenSSL 非依存の純粋 Rust 暗号（`src/runtime/crypto.rs`）、TLS（`src/runtime/tls.rs`）、X.509（`src/runtime/x509.rs`）、DNS（`src/runtime/dns.rs`） | [P2][P3] | Emet 側 |
| `mimoid` 実行ファイル生成（`Exe`） | `as_exe == true` の Linux 出力では `calloc` / `free` をインポートせず、`__NR_mmap` 直接システムコールとバンプアロケータを使用（macOS では `_exit`、`_mmap`、`_write` を参照） | [P5] | mimoid 側（対応済み） |
| `mimoid` ライブラリ生成（`.o` と `.a`） | `!as_exe` の場合のみ `aarch64.rs`（684–685 行）と `x86_64.rs`（668–669 行）が `calloc` と `free` を `extern_imports` に追加 | [P5] | mimoid 側 |
| `staticlib` と `musl` 結合（計画） | [ADR 0071](../adr/0071-embed-the-parser-compiled-by-mimoid.md)（`Status: accepted-pending`）により `mimoid` 生成の `staticlib` を Emet へ静的リンクする場合、Linux `musl` 環境では Rust `std` がリンクする musl libc 経由で `calloc` と `free` を解決する見込み | [P1][P5] | Rust ツールチェインまたは mimoid 側 |

現行の `emet/Cargo.toml`（`default` と `peghs` の 2 機能のみ）では、`--features peghs` を指定したビルドのみ `build.rs` が GHC RTS 依存の `libpeghs` と `iconv`/`ffi`/`gmp` 等をリンクする例外となる [P1]。
この制約を解消し、`mimoid` がコンパイルした `staticlib` を利用する計画が `Status: accepted-pending` の [ADR 0071](../adr/0071-embed-the-parser-compiled-by-mimoid.md) である [P1]。

### 3. どちら側で進めるべきかの判断

OpenSSL 非依存および言語ランタイムの OS 抽象（TLS、X.509 検証、DNS、Linux 直接システムコール、macOS `libSystem` とトラストストア連携）は **Emet 側** で維持・拡張すべきであり、すでに Go と同等の設計（Linux 直接システムコールと vDSO、macOS `libSystem` 境界、OpenSSL 非依存 TLS）が実装されている [P2][P3]。

一方で、`mimoid` が生成するネイティブオブジェクト（`.o` と `.a` のライブラリ出力）から `libc`（`calloc` と `free`）へのシンボル参照を無くす場合は、コード生成を担う **mimoid 側** で対応する必要がある [P5]。
`mimoid` は実行ファイル生成（`Exe`）ではすでに Linux の `__NR_mmap` 直接システムコールを使用しているため、ライブラリ生成（`!as_exe`）でも同様にシステムコールまたはホスト非依存のアロケータを使う設計を mimoid 側に置くことになる（ただし macOS では Go と同じく `libSystem.B.dylib` 境界が残る） [P5][P6]。

## 再現と残る問い

ローカル環境（`go1.27.4 darwin/arm64`）で次のコマンドを実行し、記載した行番号と一致することを確認した。

- Go バージョン確認：`go version` -> `go version go1.27.4 darwin/arm64`
- Go Darwin 動的リンク確認：`rg -n "cgo_import_dynamic" "$(go env GOROOT)/src/runtime/sys_darwin.go"` -> `579–595` 行目に `/usr/lib/libSystem.B.dylib` の定義、`rg -n "SecTrust|Security\.framework" "$(go env GOROOT)/src/crypto/x509/root_darwin.go"` -> `46–79` 行目に `SecTrustCreateWithCertificates` 等の呼び出しを確認
- Go Linux 直接システムコール確認：`rg -n "TEXT runtime·(write1|sysMmap|exit)" "$(go env GOROOT)/src/runtime/sys_linux_arm64.s"` -> `53`（`exit`）、`95`（`write1`）、`587`（`sysMmap`）行目、および `rg -n "SYSCALL" "$(go env GOROOT)/src/runtime/sys_linux_amd64.s"` -> `54` 行目以降を確認
- Go 証明書読み込みと DNS 確認：`rg -n "files := certFiles" -C 3 "$(go env GOROOT)/src/crypto/x509/root.go"` -> `153–159` 行目、`sed -n '240,256p' "$(go env GOROOT)/src/net/conf.go"` -> `245` 行目に `mustUseGoResolver` 分岐を確認
- mimoid シンボル参照確認：`rg -n "extern_imports|push_import|\"calloc\"|\"free\"|let as_exe" /Users/tett23/repositories/src/github.com/tett23/mimoid/src/native/` -> `mod.rs:1092`（`as_exe`）、`aarch64.rs:672–687`、`x86_64.rs:655–673` を確認

残る問いとして、Emet を `x86_64-unknown-linux-musl` で静的リンクした最終バイナリにおける `nm` と `ldd` の実測、および `mimoid` のライブラリ出力から `calloc` と `free` を除く場合の性能とコードサイズ影響は未計測である。

## 参考文献

- [P1] tett23、Emet リポジトリ（`/Users/tett23/repositories/src/github.com/tett23/emet`、コミット `09d804ec24d854619d2552bc9f7b13305d5aa419`）、`Cargo.toml`（1–21 行）、`build.rs`（1–93 行）、`docs/adr/0071-embed-the-parser-compiled-by-mimoid.md`（1–174 行）、参照日: 2026-12-17。
- [P2] tett23、Emet リポジトリ（コミット `09d804ec24d854619d2552bc9f7b13305d5aa419`）、`src/runtime/mod.rs`（1–10 行）、`src/runtime/os.rs`（1–40、695–757、821–880 行）、`src/runtime/crypto.rs`（1–10 行）、`src/runtime/tls.rs`（1–10 行）、`src/runtime/dns.rs`（1–15 行）、`src/runtime/x509.rs`（1–15 行）、参照日: 2026-12-17。
- [P3] tett23、Emet リポジトリ（コミット `09d804ec24d854619d2552bc9f7b13305d5aa419`）、`docs/adr/0010-linux-syscall-vdso-and-macos-trust.md`、`docs/adr/0011-dns-resolver-dos-and-spoofing-hardening.md`、`docs/adr/0012-constant-time-crypto-and-kat-vectors.md`、`docs/adr/0013-tls-x509-security-fixes-and-corpus-verification.md`、`docs/adr/0025-mimoid-library-backend-and-mcor-v2.md`、参照日: 2026-12-17。
- [P4] tett23、mimoid リポジトリ（`/Users/tett23/repositories/src/github.com/tett23/mimoid`、コミット `bd58e5299905920d31942425c2497320c3ed3622`）、`Cargo.toml`（1–14 行）、参照日: 2026-12-17。
- [P5] tett23、mimoid リポジトリ（コミット `bd58e5299905920d31942425c2497320c3ed3622`）、`src/native/mod.rs`（1092 行）、`src/native/aarch64.rs`（660–705、852–900 行）、`src/native/x86_64.rs`（655–690、817–857 行）、参照日: 2026-12-17。
- [P6] The Go Authors、Go `go1.27.4` ソースコード（`/Users/tett23/.local/share/mise/installs/go/1.27.4`）、`src/runtime/sys_linux_arm64.s`（53–102、587 行）、`src/runtime/sys_linux_amd64.s`（54 行）、`src/runtime/sys_darwin.go`（13–304、579–605 行）、`src/runtime/sys_darwin_arm64.s`（145 行）、`src/runtime/vdso_linux*.go`、`src/net/conf.go`（232、240–256 行）、参照日: 2026-12-17。
- [P7] The Go Authors、Go `go1.27.4` ソースコード（`/Users/tett23/.local/share/mise/installs/go/1.27.4`）、`src/crypto/x509/root.go`（153–159 行）、`src/crypto/x509/root_darwin.go`（46–79 行）、`src/crypto/x509/root_linux.go`（1–30 行）、`src/crypto/x509/internal/macos/security.go`（16–138 行）、`src/crypto/x509/internal/macos/corefoundation.go`（8–111 行）、参照日: 2026-12-17。
- [P8] The Go Authors、Go `go1.27.4` ソースコード（`/Users/tett23/.local/share/mise/installs/go/1.27.4`）、`src/crypto/tls/`（`auth.go`、`cache.go` 等）、参照日: 2026-12-17。
