# ADR 0007: Haskell 準拠の標準ライブラリと libc および OpenSSL 非依存のランタイム基盤

Status: superseded [{"part":"実装すること","by":["docs/adr/0010-linux-syscall-vdso-and-macos-trust.md","docs/adr/0011-dns-resolver-dos-and-spoofing-hardening.md","docs/adr/0012-constant-time-crypto-and-kat-vectors.md","docs/adr/0013-tls-x509-security-fixes-and-corpus-verification.md","docs/adr/0022-repl-completion-imports-and-missing-host-effects.md","docs/adr/0025-mimoid-library-backend-and-mcor-v2.md"],"kind":"supplement","note":"監査で検出された OS、DNS、暗号、TLS、および X.509 の修正と形式検証、Console.readLine と Exit.exitWith の補完、ならびに [dependencies] における外部依存ゼロの mimoid クレート統合を追加"},{"part":"実装すること、実装しないこと、I1","by":["docs/adr/0146-add-float-and-double-types.md"],"kind":"replace","note":"浮動小数点数を除く部分を置き換える。IO と unsafePerformIO を除く部分は保つ"}]

## 文脈

`emet` の標準ライブラリは Haskell に親しんだ開発者にとって自然な API（Application Programming Interface）体系を備える一方、実行バイナリの可搬性、再現性、およびセキュリティ監査性を高めるため、外部の C 標準ライブラリ（`libc`）および `openssl` への動的または静的依存を持たない自己完結ランタイムを志向する。
あわせて、言語仕様から `IO` モナド、`unsafePerformIO`、および浮動小数点数（`Float`, `Double`）を廃止している点と整合させる必要がある。

## 調査した事項

- [standard-library-specification.md](../research/standard-library-specification.md) にて GHC 9.14.1（`base-4.22.0.0` およびブートパッケージ群）を調査し、`Prelude`、`Eq`、`Ord`、`Show`、`Read`、`Enum`、`Bounded`、`Num`、`Real`、`Integral`、`Fractional`、`RealFrac`、`Semigroup`、`Monoid`、`Functor`、`Applicative`、`Monad`、`MonadFail`、`Foldable`、`Traversable`、`List`、`String`、`Symbol`、`Bytes`、`Map`、`Set`、ならびにエフェクト表現へ写像するホストモジュール（`File`, `Env`, `Exit`, `Timeout`, `Dir`, `Path`, `Process`, `Time`, `Net`）への構成を整理した。
- 同文書にて Go 1.27.4 の標準ライブラリ（BSD-3-Clause）を調査し、以下を確認した。
  - **libc 非依存の OS 境界**：Linux では `Syscall6`（x86-64 の `SYSCALL` 命令、aarch64 の `SVC` 命令）と vDSO（`vdsoGettimeofdaySym`）による直接カーネル呼出しを行い、macOS（Darwin）では Apple のカーネル ABI 安定性ポリシーに合わせて `/usr/lib/libSystem.B.dylib` シンボル呼び出しと async-signal-safe な `pipe` 通知（`sigNote`）を用いる。
  - **DNS リゾルバ**：`/etc/hosts` と `/etc/resolv.conf`（`ndots=1`, `timeout=5s`, `attempts=2` 等）の直接解釈、EDNS0 最大パケットサイズ `1232` を用いた UDP 送信、`Truncated` フラグ受信時の TCP フォールバック、および A と AAAA の並列クエリ。
  - **OpenSSL 非依存の暗号、TLS、および X.509**：純粋実装暗号プリミティブ（`maxAsmSize = 64KiB` チャンク分割等）、TLS 1.2 と TLS 1.3（`maxPlaintext = 16384`、TLS 1.3 最大暗号文長 `16384 + 256`、`X25519` と `P256` およびハイブリッド鍵交換）、ならびに X.509 パス検証（`maxChainSignatureChecks = 100`、`alreadyInChain` 循環検出、SAN のみ検証する `VerifyHostname`、ネストした EKU 検証、Linux `/etc/ssl/certs/` 等からの PEM 直接読込みと macOS `Security.framework` 境界および自前追加検証）。
- 指示者の判断により、標準ライブラリは基本的に Haskell 標準ライブラリを踏襲して取り込み、実際の利用を通じて収録範囲を調整し（`IO`、`unsafePerformIO`、および浮動小数点数の除外は維持）、下位の非依存基盤は Go のコードとテストを手本に再実装する方針を確定した。

## 実装すること

1. **Haskell 準拠の言語側標準ライブラリ**：
   - `Prelude`、`Data` 系、`Control` 系、`Containers`（`Map`, `Set`, `Bytes`）、および `System` 系エフェクトモジュール群を Haskell 標準ライブラリ体系にならって定義し、使用経験に応じて段階的に収録範囲を調整する。
   - 正格評価モデルに合わせて、`foldl'` 主体で安全な有限データ操作を優先し、数値階層から `Floating` と `RealFloat` を除き、外部作用はすべて [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) のエフェクト行で公開する。
2. **libc 非依存の OS 境界層**：
   - Linux（`x86_64` および `aarch64`）では C ランタイムおよび libc をリンクせず、システムコール命令と vDSO を直接利用する純粋 Rust システム境界を実装する。
   - macOS（Darwin）では `libSystem.B.dylib` の公式 ABI 境界のみを薄く利用し、シグナル安全性を含む独自ランタイムを実装する。
3. **pure Rust の DNS と OpenSSL 非依存の暗号、TLS、および X.509 検証**：
   - `/etc/hosts` と `/etc/resolv.conf` を直接読む DNS リゾルバ（UDP `1232` バイトと TCP フォールバック）、pure Rust の暗号プリミティブ（OpenSSL および外部 FFI 不使用）、TLS 1.2 と TLS 1.3、ならびに X.509 証明書チェーン検証とホスト名検証（SAN 優先、CN 無視）を実装する。
4. **Go 由来の適合テスト群**：暗号プリミティブの NIST テストベクタ、4 GiB 超境界、TLS ローカル接続テスト、BoringSSL `BoGo` シム連携、および `x509-limbo` コーパス検証を段階的に組み込む。

## 実装しないこと

- Haskell の `IO` モナド、`unsafePerformIO`、`Float`、`Double`、`Floating`、`RealFloat`。
- `openssl`、`boringssl`、`libresolv`、または C 言語製外部クレート（libc ラッパを除く純粋依存外の C ライブラリ）への依存。
- v1 段階における汎用 FFI（Foreign Function Interface、他言語関数インタフェース）の導入（[ロードマップ](../roadmap.md) に従い v2 で対応する）。

## 不変条件

- I1: 標準ライブラリのどの公開関数シグネチャも `IO` 型および浮動小数点数型を含まず、すべての外部作用はエフェクト行に現れる。
- I2: Linux ターゲット向けにビルドされた `emet` ランタイムおよび成果物は、動的リンク検査において `libc` や `libssl` や `libcrypto` へ依存しない。
- I3: DNS クエリが UDP 応答で `Truncated`（TC）フラグを受け取った場合、リゾルバは必ず TCP へフォールバックして応答を完遂する。
- I4: X.509 証明書検証は最大署名検証回数（`maxChainSignatureChecks = 100`）および循環検出を守り、CN のみに一致して SAN に一致しないホスト名は必ず拒否する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 標準ライブラリ公開モジュールの型シグネチャ全体検査 | `IO` と浮動小数点数が 0 件であり作用付き関数はエフェクト行を持つ | I1 |
| Linux バイナリおよびテスト実行物のリンク検査 | 外部 `libc` や OpenSSL 動的シンボルを持たない | I2 |
| `TC=1` フラグを返す DNS モックサーバへのクエリ | 自動的に TCP 再試行へ切り替わり回答を得る | I3 |
| 循環証明書チェーンまたは 101 署名超過チェーン、および CN のみ一致の証明書 | すべて検証失敗として拒否される | I4 |
| Empty バイト列から 4 GiB 境界および 10 KiB 分割入力の SHA-256 計算 | NIST 公式テストベクタと全件一致する | I2 |

## 受けいれ条件

- A1: `Prelude`、`List`、`String`、`Symbol`、`Bytes`、`Map`、`Set`、およびエフェクト化された `File` 等の初期標準モジュールが木構造評価器上で動作する。
- A2: Linux 直接システムコール境界と pure Rust DNS リゾルバの単体および結合テストが外部ライブラリなしで通過する。
- A3: pure Rust SHA-256 等暗号プリミティブ、TLS 1.2 と TLS 1.3 ハンドシェイク、および `x509-limbo` を含む X.509 検証テストが通過する。

## テスト設計

- 単体テスト、適合テスト、および結合テストを以下の命名で実装する。
  - `ADR 0007 I1: 標準ライブラリ全公開APIにIOと浮動小数点数が存在しない`
  - `ADR 0007 I2: LinuxランタイムがlibcとOpenSSLに非依存である`
  - `ADR 0007 I3: DNSリゾルバがTCフラグ受信時にTCPへフォールバックする`
  - `ADR 0007 I4: X509検証が循環チェーンと100回超署名とCNのみの証明書を拒否する`
  - `ADR 0007 A1: Haskell準拠標準モジュールのコア関数群が評価器で動作する`
  - `ADR 0007 A2: 直接システムコールOS境界とDNSテストが外部依存なしで通る`
  - `ADR 0007 A3: NISTベクタとBoGoおよびx509limbo適合テストが通る`

## トレードオフ

- 外部クレートや OpenSSL に頼らずシステムコール境界、DNS、暗号、TLS、および X.509 を再実装するため初期実装コストは大きいが、サプライチェーンリスクの排除、決定論的挙動、完全静的実行ファイルの生成、および Go 標準ライブラリの豊富なテスト群を活用した堅牢な検証を実現できる。
- Haskell 標準ライブラリから一度に全モジュールを移植せず使いながら範囲を調整するため、初期段階では未収録の補助関数が存在し得る。

## 参考文献

- [standard-library-specification.md](../research/standard-library-specification.md)
- [ADR 0003](0003-type-system-hkt-dependent-refinements.md)
- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)
