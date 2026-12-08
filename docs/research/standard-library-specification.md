# 標準ライブラリの仕様調査

本資料は、`emet` の標準ライブラリおよびランタイム基盤を設計するための調査と方針案である。
言語 API の設計は Haskell 標準ライブラリ（GHC 9.14.1 同梱の `base-4.22.0.0` およびブートパッケージ群から確認）に準拠し、下位のシステム境界、ネットワーク、暗号、TLS、および証明書検証は Go 標準ライブラリ（Go 1.27.4 のソースおよびテストから確認）の libc 非依存および OpenSSL 非依存の方針とテストをもとに Rust で自前実装する。
本資料の内容は調査および提案であり、確定した仕様は今後の ADR（`docs/adr/`）および仕様書（`docs/specifications.md`）で定める。

## 基本方針と層の分離

`emet` の標準ライブラリは、次の二層に分けて設計する。

1. **言語側標準ライブラリ（Haskell 準拠の API 層）**: `Prelude`、`Data.*`、`Control.*`、`System.*` などのモジュール体系、型クラス階層、および高階関数の命名と型を Haskell 標準ライブラリに合わせる。
2. **ランタイムおよび OS 境界層（Go 準拠の非依存実装層）**: ファイル操作、プロセス、時刻、DNS 解決、暗号プリミティブ、TLS、および X.509 検証を、外部 C ライブラリ（`libc` や `openssl` 等）やそれらを包む外部クレートに頼らず、Go 標準ライブラリの実装とテストを手本にして Rust で実装する。

## Haskell 標準ライブラリに基づく言語側標準ライブラリ

GHC 9.14.1 で確認した `base-4.22.0.0` の公開モジュールと、ブートパッケージ群（`bytestring`, `containers`, `directory`, `filepath`, `process`, `stm`, `text`, `time`, `transformers`, `unix` 等）をもとに、`emet` に取り込むモジュール群と型クラスを整理する。

### `Prelude` と基本型クラス

`Prelude` は暗黙または明示的な取り込みの基本単位とし、GHC 9.14.1 の `Prelude` が公開する中核的な型、型クラス、および演算を採用する。

- **値と変換のクラス**: `Eq`（`==`, `/=`）、`Ord`（`compare`, `<`, `<=`, `>`, `>=`, `max`, `min`, `Ordering`）、`Show`、`Read`、`Enum`、`Bounded`。
- **数値のクラス**: `Num`、`Real`、`Integral`（`quot`, `rem`, `div`, `mod`, `quotRem`, `divMod`, `toInteger`）、`Fractional`（`/`, `recip`, `fromRational`）、`RealFrac`（`properFraction`, `truncate`, `round`, `ceiling`, `floor`）。
- **代数と制御のクラス**: `Semigroup`（`<>`）、`Monoid`（`mempty`, `mconcat`）、`Functor`（`fmap`, `<$`）、`Applicative`（`pure`, `<*>`, `liftA2`）、`Monad`（`>>=`, `>>`、および必要に応じた `pure` 相当または文脈キーワード整理後の `return`）、`MonadFail`、`Foldable`（`foldMap`, `foldr`, `foldl'`, `null`, `length`, `elem`, `sum`, `product`）、`Traversable`（`traverse`, `sequenceA`, `mapM`, `sequence`）。
- **基本データ型**: `Bool`（`False`, `True`）、`Unit`（`()`）、`Char`、`String`、`Maybe a`（`Nothing`, `Just a`）、`Either a b`（`Left a`, `Right b`）、`List`、タプル、`Ordering`（`LT`, `EQ`, `GT`）。

### モジュール体系の対応

`base` および GHC ブートパッケージのモジュール群を、Emet の言語仕様に合わせて次のように写像する。

| Haskell 標準モジュール群 | `emet` での採用方針 | Emet の言語仕様との調整点 |
| --- | --- | --- |
| `Prelude` | `Prelude`（または暗黙基本語彙）として採用 | `Float`, `Double`, `Floating`, `RealFloat` は持たない |
| `Data.List`, `Data.List.NonEmpty`, `Data.Maybe`, `Data.Either`, `Data.Tuple`, `Data.Function` | `List`, `NonEmpty`, `Maybe`, `Either`, `Tuple`, `Function` として採用 | `filter` は Emet で予約語衝突のため `List.select` を維持するか予約語から外すか決定が必要 |
| `Data.Char`, `Data.String` | `Char`, `String` として採用 | Emet の `String` は `List Char` ではなく単一の Unicode スカラー値列（`text` 相当）とする |
| （Emet 固有） | `Symbol` として維持 | Golem 版由来の一級記号型と `Symbol.name` をコア標準として引き継ぐ |
| `Data.Int`, `Data.Word`, `Data.Bits`, `Data.Ratio` | `Int`, `Word`, `Bits`, `Ratio` として採用 | Emet の `Nat <: Int <: Rat` 任意精度階層との関係を整理する |
| `Data.Semigroup`, `Data.Monoid`, `Data.Functor`, `Data.Foldable`, `Data.Traversable` | 同名または統合モジュールとして採用 | 高階カインド（HKT）を採用するため、エフェクト行の明示記法と合わせて導入する |
| `containers` (`Data.Map`, `Data.Set`), `bytestring` | `Map`, `Set`, `Bytes` として標準同梱を検討 | バイナリ I/O や TLS 実装のために不変バイト列 `Bytes` が必要になる |
| `Control.Concurrent`, `stm` | 将来的な並行モジュールとして設計 | マルチスレッド安全性の Lean 4 または TLA+ による証明計画と連携する |
| `System.IO`, `System.Environment`, `System.Exit`, `System.Timeout`, `directory`, `filepath`, `process`, `time` | `File`, `Env`, `Exit`, `Timeout`, `Dir`, `Path`, `Process`, `Time` 等として採用 | `IO` 型と `unsafePerformIO` は廃止し、Koka 風エフェクト行と未処理ハンドラのコンパイル時検査で扱う |

### Haskell 仕様から Emet 仕様への調整点

Haskell の API をそのまま取り込む場合でも、Emet 固有の言語規則との間で次の 4 点を調整する必要がある。

1. **正格評価への適合と明示的 `lazy` の扱い**: Haskell は非正格評価を前提として無限リスト（`cycle`, `repeat`, 遅延 `foldr`）を多用するが、Emet は正格評価を基本としつつ遅延評価したい箇所に `lazy` キーワードを明示する言語設計であるため、標準集合は有限リストや末尾再帰ベースの `foldl'` 主体で安全な関数群として設計し、必要な遅延構造は明示的 `lazy` で扱う。
2. **数値型クラスの再構成**: Emet は決定性のために浮動小数点数（`Float`, `Double`）を持たず、`Nat <: Int <: Rat` を持つ。したがって Haskell の `Floating` と `RealFloat` は省き、`Nat`, `Int`, `Rat` および固定幅整数（システム境界や暗号計算向けの `Word8` や `Word64` 等）に合う数値型クラス階層を定義する。
3. **高階カインド（HKT）の採用とエフェクト行表記**: 本言語では高階カインド（HKT）を採用するため、`Functor`、`Applicative`、`Monad`、`Foldable`、`Traversable` を導入する。型構築子変数 `f a` との衝突を避けるべく、エフェクト行変数は先頭縦棒による開放明示記法（`<|e>` および `<E1 | e>`、閉鎖行は `<E1>`、詳細は [Emet 言語仕様の提案](language-specification-proposal.md)）へ統一する方針とし、パース細部を ADR で決める。また、`handle ... with { return x -> ... }` 構文の `return` と `Monad` のメソッド名 `return` が衝突するため、`handle` 節内の `return` を文脈キーワードにするか `Monad` では `pure` を用いて `return` を持たないかを ADR で定める。
4. **`IO` と `unsafePerformIO` の廃止および Algebraic Effect への統一**: Emet では Haskell の `IO` モナド（`System.IO` の `IO a`）および `unsafePerformIO`（`System.IO.Unsafe`）を廃止し、すべての外部作用を Algebraic Effect に寄せる。Golem 版の仕様と同様にエフェクトの型は関数シグネチャの矢印に明示的に現れ、かつ対応するハンドラが定義されていないエフェクトはコンパイル時エラーとして検出する。

## Go 標準ライブラリに基づく libc 非依存および OpenSSL 非依存の実装方針

ランタイムおよび低水準標準ライブラリは、Go 1.27.4 の標準ライブラリ `src/` 配下の実装手法とテストスイートを調査して設計の根拠とする。
ライセンスに問題がなく再実装が容易な要素は外部クレートへ依存せずに再実装する方針に従い、BSD-3-Clause で公開されている Go のコードとテストを参考にして、必要な機能から順に厚いテストとともに Rust で実装する。

### 1. libc 非依存の OS 境界（`syscall` と `os`）

Go は OS ごとのカーネル境界を厳密に切り分けている。

- **Linux における直接システムコールと vDSO**: `syscall/syscall_linux.go:51-100` では、C の libc を一切経由せず `internal/runtime/syscall/linux` の `Syscall6`（x86-64 では `SYSCALL` 命令、aarch64 では `SVC` 命令と `CMN $4095, R0` による errno 判定、`asm_linux_amd64.s:11-47`, `asm_linux_arm64.s:7-29`）を直接呼び出している。また、`gettimeofday` はランタイムが解決した `vdsoGettimeofdaySym` が利用可能なら vDSO（virtual Dynamic Shared Object、カーネルがユーザ空間へ配置する共有オブジェクト）を呼び、利用できない場合のみシステムコール `96` へフォールバックする（`syscall/asm_linux_amd64.s:12,49-72`）。アーキテクチャ間のシステムコール差異（例：arm64 に存在しないレガシー syscall を `fstatat`, `SYS_EPOLL_PWAIT`, `SYS_PSELECT6`, `utimensat` へ写像する処理、`syscall/syscall_linux_arm64.go:16-85,132-142`）も吸収している。
- **macOS (Darwin) における `libSystem` 境界**: Darwin では Apple のカーネル ABI 安定性ポリシーにより直接の `syscall` 命令を使わず、`//go:cgo_import_dynamic` で `/usr/lib/libSystem.B.dylib` のシンボルを参照し（`syscall/syscall_darwin.go:114`、`syscall/zsyscall_darwin_arm64.s:25`）、アセンブリのトランポリン経由で C 呼び出し規約に変換して実行している（`runtime/sys_darwin.go:26-51`）。加えて、macOS 特有の問題として `pthread_mutex` と `pthread_cond` が async-signal-safe でないため `pipe` によるシグナル通知機構 `sigNote` を実装している点（`runtime/os_darwin.go:93-140`）や、arm64 のシグナルスタック未フォルト対策の `mlock`（`runtime/os_darwin.go:327-332`）が一次ソースから確認できた。
- **`os` 層の直接実装**: ファイル記述子（FD）はノンブロッキング設定とランタイムポーラへ統合され、`chmod`, `chown`, `rename`, `Wait4`（`pidfd` 優先）および環境変数操作が `EINTR` 再試行付きでシステムコール層へ直結している（`os/file_unix.go:46-145`, `os/file_posix.go:77-186`, `os/exec_unix.go:21-112`, `os/env.go:101-141`）。
- **Rust 実装での採用方針**: Linux 向けには外部 `libc` クレートに依存せず Rust のインラインアセンブリによる直接システムコール（および vDSO 解決）を実装し、macOS 向けには Go と同様に `libSystem.B.dylib` への最小限の動的リンク境界のみを置く構成を採る。
- **参考にするテスト**: `syscall/syscall_unix_test.go:63-126` の `TestFcntlFlock`（glibc による定数書き換えを回避するため、カーネル実値と `Flock_t` 構造体レイアウトの一致を子プロセスで検証）、同 `:135-281` の Unix ドメインソケット FD 受け渡しテスト `TestPassFD`、および `os/os_test.go:59-132,181-295` の実システムファイルを用いた `Stat` と `Lstat` テストを手本にする。

### 2. libc 非依存のネットワークと DNS 解決（`net`）

Go の `net` パッケージは、`getaddrinfo` などの libc リゾルバに依存せず通信できる pure Go 実装を備えている（`net/netgo_on.go:5-9`, `net/cgo_stub.go:12-20`）。

- **`/etc/resolv.conf` と `/etc/hosts` の直接解釈**: `net/dnsconfig_unix.go:19-145` は `/etc/resolv.conf` を直接読み取り、既定値 `ndots=1`、`timeout=5s`、`attempts=2`、`nameserver` 最大 3 件、ポート `53`、`rotate`、`single-request`、`use-vc` / `tcp`、および `trust-ad` を処理する。
- **UDP と TCP のフォールバックと並列クエリ**: `net/dnsclient_unix.go:39,72-83,206-215,672-709` は EDNS0 最大パケットサイズ `maxDNSPacketSize = 1232` を用いて UDP 送信し、`Truncated`（TC）フラグ受信時は TCP へ切り替えて再試行する。また `singleRequest` でない場合は A と AAAA レコードのクエリを並列に送信する。
- **OS 固有設定との境界**: `net/conf.go:167-215,395-442` では macOS のシステム設定や `nsswitch.conf` の `mdns` や `.local` との整合判定ロジックが実装されている。Rust 実装でも基本の DNS 解決を `/etc/hosts` と `/etc/resolv.conf` 直読みの pure Rust リゾルバで実装し、必要時のみ OS 固有の境界を検討する。

### 3. OpenSSL 非依存の暗号、TLS、および X.509 証明書検証（`crypto`）

Go の暗号スタックは外部の OpenSSL や BoringSSL の動的リンクに頼らず、すべて Go（および FIPS/最適化アセンブリなしの `purego` 構成）で自己完結している。

- **Pure 実装の保証と暗号プリミティブ**: `crypto/purego_test.go:20-67` の `TestPureGoTag` は、ビルドタグ `purego` 時にアセンブリ（`.s`）を含まず純粋実装のみで動くことを検証し、`crypto/crypto_test.go:100-145` は禁止命令の混入を防いでいる。`crypto/sha256/sha256.go:34-74` の実装は、OpenSSL を呼ばない純粋実装と、非プリエンプション抑止のための `maxAsmSize = 64KiB` チャンク分割（`crypto/internal/fips140/sha256/sha256.go:25-28`）を持つ。
- **Pure Rust TLS 1.2 と TLS 1.3**: `crypto/tls/common.go:35-73,151-168,413-440` および `handshake_client_tls13.go` では、最大平文長 `maxPlaintext = 16384`、TLS 1.3 最大暗号文長 `16384 + 256`、ハンドシェイク最大長 `65536`、証明書メッセージ最大長 `262144`、無用レコード連続上限 `maxUselessRecords = 16`、および RSA 鍵検証上限 `defaultMaxRSAKeySize = 8192` bits（`handshake_client.go:1085-1101`）を定めて実装している。鍵交換は `X25519` や `P256` に加えポスト量子ハイブリッド（`X25519MLKEM768` 等）にも対応している。
- **X.509 パス検証とルート証明書**:
  - `crypto/x509/verify.go:686-749,946-1046,1193-1438` は OpenSSL の `X509_verify_cert` を使わず、`maxChainSignatureChecks = 100` による検証計算量制限、循環チェーン検出 `alreadyInChain`、ネストした EKU（Extended Key Usage、拡張鍵用途）検証、RFC 9618 準拠ポリシーグラフ検証、`distrustedSPKIHashes`（SPKI: Subject Public Key Info、公開鍵情報のハッシュ）拒否リスト、およびレガシー CN（Common Name）を無視して SAN（Subject Alternative Name、サブジェクトの別名）のみ検査する `VerifyHostname` を自前実装している。
  - ルート証明書の取得について、Linux では環境変数 `SSL_CERT_FILE` と `SSL_CERT_DIR` および代表パス 6 箇所（`/etc/ssl/certs/ca-certificates.crt` 等）とディレクトリ 2 箇所から symlink 重複を除きつつ PEM を直接読み込む（`crypto/x509/root.go:124-230`、`root_linux.go:10-31`）。一方 macOS では Apple のキーチェーン設計に合わせて `Security.framework` の `SecTrustEvaluateWithError` を呼び出しつつ、Go 側の追加検証（`containsDistrustedSPKIHash`、`VerifyHostname`、`checkChainForKeyUsage`）を重ねている（`crypto/x509/root_darwin.go:16-126`）。
- **参考にするテストスイート**:
  - **プリミティブ単体テスト**: `crypto/sha256/sha256_test.go:25-487` の NIST ベクタ検証、状態シリアライズ境界テスト（4 GiB 超の 32 ビット符号境界バグ回帰等）、10 KiB と 100 KiB 分割入力テスト、ゼロアロケーション検証。
  - **TLS 適合テスト**: `crypto/tls/tls_test.go:44-57,308-450` のローカルリスナー結合テストに加え、`crypto/tls/bogo_shim_test.go:182-671` および `bogo_config.json` が実践している BoringSSL `BoGo` テストハーネス接続（テスト対象自身を shim として駆動し、非対象機能を明示リストで管理）。
  - **X.509 適合テスト**: `crypto/x509/verify_test.go` の単体検証に加え、`crypto/x509/x509limbo_test.go:27-323` が採用している `x509-limbo` コーパス（`limbo.json`）による網羅的検証と、意図的設計選択（CABF: CA/Browser Forum の鍵長制限、CN 無視、pathlen 厳格化等）の明示的ドキュメント化。

## 今後 ADR で確定すべき論点

1. **Haskell 標準ライブラリの初期導入と段階調整**: 基本的に Haskell 標準ライブラリ（`base` 等）をそのまま踏襲して取り込み、実際の利用を通じて収録範囲を調整する（`IO` および `unsafePerformIO` の廃止と浮動小数点数の除外は維持する）。
また、標準テストライブラリの統合設計については [標準テストライブラリの仕様調査](testing-library-specification.md) で別途整理している。
2. **純粋標準モジュールと Algebraic Effect の統合設計**: `IO` モナドと `unsafePerformIO` を廃止した前提で、ホストエフェクト（`File`, `Net`, `Console` 等）の型体系、標準ハンドラ、およびハンドラ未定義時のコンパイル時エラー規則をどう定めるか。
3. **システム境界のターゲット優先順位**: Linux（`x86_64` / `aarch64` 直接システムコール）、macOS（`libSystem` / `Security.framework`）、および WebAssembly（WASI）ごとの実装順序と `std` クレート分離構成。
4. **暗号と TLS の外部テストハーネス導入**: Go 由来の単体テストベクタに加え、BoGo および `x509-limbo` の適合テストを CI のどの段階に組み込むか。
