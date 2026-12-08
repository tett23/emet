# セキュリティ監査および Go 由来実装の乖離調査の記録

- **日付**: `2026-12-08`
- **読んだコミット**: `a9fb6e57762db160c73be7be709978ec948c891c`
- **範囲**: リポジトリ全体（Go 1.27.4 準拠の `src/runtime/{mod,os,dns,crypto,tls,x509}.rs` および `tests/adr0007.rs` を重点調査）
- **使ったモデル**: メイン Gemini 4 Carbon / `auditor`（モデル名非開示、本人報告「不明」）
- **指定した推論の強さ**: 指定なし
- **`auditor` の推論の強さ**: `EFFORT LEVEL: 1.00`
- **作業ツリー比較**: 監査の前後で作業ツリーは変わらなかった。

## 実行環境と検証出力

- 実行環境 OS: `Darwin dione4.local 27.0.0 Darwin Kernel Version 27.0.0: Tue Aug 11 21:22:49 PDT 2026; root:xnu-13432.1.9~1/RELEASE_ARM64_T6000 arm64`（`uname -a`）
- `cargo fmt --check` -> 終了コード `0`
- `cargo clippy --all-targets --locked -- -D warnings` -> 終了コード `0`（`Finished dev profile ... in 6.46s`）
- `cargo test --locked --all-targets` -> 終了コード `0`（unit `5 passed`, `adr0001` `7 passed`, `adr0002` `7 passed`, `adr0003` `7 passed`, `adr0004` `7 passed`, `adr0005` `7 passed`, `adr0007` `7 passed` [29.13s], `adr0008` `7 passed`, 計 54 件すべて成功・0 skipped）
- `otool -L target/debug/emet` -> `/usr/lib/libSystem.B.dylib` のみ

## Section 1: Go-derived Implementation & Test Gap Analysis

### 1. `src/runtime/os.rs` / `src/runtime/mod.rs`

1. 観点: Linux vDSO の未接続・形式不一致 / 重大度: 高
   根拠: `src/runtime/os.rs:34-97, 348-368`, `tests/adr0007.rs:998-1001`, `docs/adr/0007-standard-library-and-independent-runtime.md:14, 25`, `docs/research/standard-library-specification.md:61`; Go `/Users/tett23/.local/share/mise/installs/go/1.27.4/src/runtime/vdso_linux.go:104-158`, `syscall/asm_linux_amd64.s:49-72`; `rg -n 'parse_elf64_vdso_gettimeofday' src tests` で `src/` 内の呼び出し `0` 件を確認。
   何が問題か: `os::linux::wall_time_secs` (`src/runtime/os.rs:348-368`) は `AT_SYSINFO_EHDR` の探索も vDSO 関数呼び出しも実装しておらず、`parse_elf64_vdso_gettimeofday` (`src/runtime/os.rs:34-97`) は `tests/adr0007.rs:1001` の合成 ELF バイト列テストからしか呼ばれない死んだコードである。また Go (`vdso_linux.go:108-158`) がメモリ上の `PT_LOAD`/`PT_DYNAMIC` から解決するのに対し、本実装はファイル前提のセクションヘッダ (`e_shoff`, `SHT_DYNSYM`) を読んでいる。

2. 観点: ランタイム全体の `std` (`libc`) 依存残存 / 重大度: 高
   根拠: `src/runtime/mod.rs:17-20, 178-271, 307-309`, `src/runtime/dns.rs:9-11, 57, 137, 685, 710`, `src/runtime/x509.rs:13, 426, 454-476`, `tests/adr0007.rs:245-258`, `docs/adr/0007-standard-library-and-independent-runtime.md:25, 40`。
   何が問題か: `os.rs` 経由なのは時刻・スリープ・乱数のみで、`RuntimeHostHandler` (`File`, `Dir`, `Path`, `Env`, `Process`)、`DnsResolver` (`UdpSocket`, `TcpStream`, `/etc/*` 読込)、`CertPool` はすべて Rust `std` を呼んでおり、Linux GNU 環境では `libc` を経由・リンクする。`os::linux` にはソケット/stat/getdents/exec/wait 系 syscall が無く、`tests/adr0007.rs:251` の `ldd` 検査も `["libssl", "libcrypto", "libresolv"]` のみ確認し `"libc"` 検査を抜けている。

3. 観点: macOS `SigNote` の非ブロッキング乖離と未使用・`getrandom` 0 返却ループ / 重大度: 低
   根拠: `src/runtime/os.rs:455-470, 547-604, 371-388`; Go `runtime/os_darwin.go:116-140`；`rg -n 'SigNote' src tests`。
   何が問題か: Go の `sigNoteSetup` は書き込み側のみ `O_NONBLOCK` にし読み込み側をブロッキングにして `sigNoteSleep` で待機するが、`SigNote::new` (`src/runtime/os.rs:565`) は `read_fd` も `O_NONBLOCK` にして `try_wait` のみを持ち、かつ `src/` 全体で一度も使われていない。また `os::linux::getrandom` (`src/runtime/os.rs:385`) は戻り値 `n == 0` 時に進捗せず無限ループになる。
   確認済み（問題なし）: macOS 実環境において `os::pid()`, `os::monotonic_nanos()`, `os::wall_time_secs()`, `os::random_bytes()`, `SigNote` は `libSystem.B.dylib` (`otool -L target/debug/emet`) 経由で動作し `adr0007_a2` を通過。Linux arm64 の `O_NONBLOCK = 0x800`, `O_CLOEXEC = 0x80000` は Go `syscall/zerrors_linux_arm64.go:777, 789` と一致。

### 2. `src/runtime/dns.rs`

1. 観点: DNS 名前圧縮展開のメモリ消費 DoS・ラベル内 `.` 未検証・長さ上限欠如 / 重大度: 高
   根拠: `src/runtime/dns.rs:448-499`; Go `/Users/tett23/.local/share/mise/installs/go/1.27.4/src/vendor/golang.org/x/net/dns/dnsmessage/message.go:1929, 2081-2108`。
   何が問題か: `read_name` (`src/runtime/dns.rs:465-483`) は後方ジャンプを許容しつつジャンプ上限を `jumps > 64` としており、かつドメイン名総長上限（Go `nonEncodedNameMax = 254`、`message.go:2090-2092`）およびラベル内 `.` 禁止（Go #56246、`message.go:2083-2087`）が欠落している。TCP 応答（最大 64 KiB）で 64 回後方ポインタを連鎖させると 1 つの名前あたり数 MB を確保でき、リソースレコード数と乗じてメモリ枯渇を起こす。またルートラベル (`len == 0`) が `"."` でなく `""` を返す (`src/runtime/dns.rs:498`)。

2. 観点: UDP 応答検証欠如・スプーフィング耐性欠如・乱数失敗無視 / 重大度: 高
   根拠: `src/runtime/dns.rs:639-641, 678-702`; Go `net/dnsclient_unix.go:60, 96-134`。
   何が問題か: `exchange_udp` (`src/runtime/dns.rs:693-701`) は `msg.header.qr == true`（応答フラグ）も Question セクション一致も検査せず、さらに取引 ID 不一致パケットを受信すると Go (`dnsPacketRoundTrip`, `dnsclient_unix.go:115-133`) のようにタイムアウトまで待機継続せず即座に `Err` で失敗するため、不正 UDP パケット 1 通で名前解決を妨害できる。また `query` (`src/runtime/dns.rs:640`) は `random_bytes(&mut rnd)` のエラーを `let _ =` で握り潰し、失敗時は取引 ID `0` を使用する。

3. 観点: `trust-ad` オプションの無視 / 重大度: 中
   根拠: `src/runtime/dns.rs:111, 200, 333`; Go `net/dnsconfig_unix.go:116-117`, `net/dnsclient_unix.go:61`; `rg -n 'trust_ad' src tests`。
   何が問題か: `parse_resolv_conf` は `options trust-ad` で `cfg.trust_ad = true` を設定するが、`encode_query` (`src/runtime/dns.rs:333`) はヘッダフラグを `0x0100u16` に固定しており `AD` ビット (`0x0020`) を一度も立てず、`trust_ad` はどこからも参照されていない。また Go (`dnsconfig_unix.go:108`) の `usevc` 別名や `search` 内 `"."` 除外・`dnsDefaultSearch()` も未実装である。

4. 観点: 並列 `A`/`AAAA`・CNAME・`NODATA` の挙動不備およびテスト網羅の虚偽/不足 / 重大度: 中
   根拠: `src/runtime/dns.rs:583-631`, `tests/adr0007.rs:357, 1019-1048`。
   何が問題か: `resolve` (`src/runtime/dns.rs:583-631`) は `A`/`AAAA` とも NOERROR で回答 0 件のとき `last_err = None` のまま `Err(DnsError::NoNameservers)` (`630` 行) を返し、CNAME のみの応答も辿れない。テストでは `tests/adr0007.rs:357` が `cfg.single_request = true` 固定であり、`tests/adr0007.rs:1019` のコメントは並列 A/AAAA 解決を謳いながら実際には `/etc/hosts` (`db.internal`) のみを引き (`1044-1047` 行)、並列 A/AAAA 通信、`rotate`、`use_vc`、`trust_ad`、圧縮ポインタ循環保護、`ndots` 検索展開の結合テストが存在しない。
   確認済み（問題なし）: `EDNS0` 最大サイズ `1232` 広告と `TC=1` 時 UDP->TCP フォールバック (`src/runtime/dns.rs:15, 351-355, 658-661`, `tests/adr0007.rs:322-368`)、および `nameserver` 最大 3 件・`ndots`/`timeout`/`attempts` の設定パース (`tests/adr0007.rs:1033-1041`) は動作確認済み。

### 3. `src/runtime/crypto.rs`

1. 観点: ECDSA P-256 署名・AES-128-GCM・GHASH のタイミングサイドチャネル / 重大度: 高
   根拠: `src/runtime/crypto.rs:857-860, 880, 906-920, 1074-1098, 1312, 1324, 1392-1459`。
   何が問題か: (a) `ecdsa_p256_sha256_sign` (`1424-1459` 行) が秘密鍵 `d` および秘密ナンス `k` を使って `P256Point::G.scalar_mul(k)` (`1396` 行 `if k.bit(i)`)、`P256Jac::add` (`1312, 1324` 行の分岐)、`k.inv_mod_prime` (`1092` 行 `if exp.bit(i)` と `1081` 行 `if self.bit(i)`) をすべて秘密ビット依存分岐で実行しており、秘密鍵復元可能なタイミング漏洩を持つ。またナンス導出 (`1432-1438` 行) は RFC 6979 準拠ではない独自 HMAC 構成である。(b) `aes128_expand_key` / `aes128_encrypt_block` (`857-860, 880` 行) は可変添字の `AES_SBOX` ルックアップを行い、`gf128_mul` (`910, 915` 行) は秘密ハッシュ副鍵 `h` に依存する条件分岐を含む。

2. 観点: DER 署名正規性不足・`rsa_pkcs1v15_sha256_verify` の未テスト・AEAD/4 GiB/TLS 導出の既知ベクタ欠如 / 重大度: 中
   根拠: `src/runtime/crypto.rs:1544-1565, 1568-1608`, `tests/adr0007.rs:1091-1164`; `rg -n 'rsa_pkcs1v15_sha256_verify' src tests`。
   何が問題か: (a) `parse_der_uint` (`src/runtime/crypto.rs:1556`) は冗長な先頭 `0x00` バイト（複数 `0x00` 含む）を許容し ECDSA DER 署名の非正規表現を許す。(b) `rsa_pkcs1v15_sha256_verify` (`src/runtime/crypto.rs:1568-1608`) を呼ぶテストがリポジトリ全体で `0` 件である。(c) `tests/adr0007.rs:1146-1164` の ChaCha20-Poly1305 と AES-128-GCM は自己 `seal`/`open` 往復のみで RFC 8439 / NIST SP 800-38D の外部既知ベクタ検証が無い。(d) `tests/adr0007.rs:1091-1102` の 4 GiB 境界テストはシリアライズ末尾の 64 ビット長更新のみ確認し、4 GiB 境界を跨いだ実際のハッシュ値（Go `sha256_test.go` 相当）は検証していない。また `hmac_sha256` の `key.len() > 64` 分岐、`hkdf_expand_label`、`tls12_prf_sha256` の外部既知ベクタテストも無い。
   確認済み（問題なし）: SHA-256 の NIST 3 ベクタ・100 万 `'a'`（10 KiB 分割）・`MAX_ASM_SIZE = 65536` 境界、HMAC-SHA256 RFC 4231 TC2、HKDF-SHA256 RFC 5869 TC1、X25519 RFC 7748 §6.1 ベクタ、ECDSA P-256 自己往復は `tests/adr0007.rs:1053-1144` と `src/runtime/crypto.rs:1777-1829` で確認済み。

### 4. `src/runtime/tls.rs`

1. 観点: TLS 1.2 平文 `CloseNotify` による無認証切断（切り捨て攻撃） / 重大度: 高
   根拠: `src/runtime/tls.rs:830-833`。
   何が問題か: TLS 1.2 の暗号化確立後データ受信関数 `pull_app_data` が `open_tls12(&rec)` で復号・MAC 検証する前に `if rec.content_type == 21 && rec.payload.len() >= 2 && rec.payload[1] == 0 { return Ok(false); }` として平文 `Alert(CloseNotify)` を受理するため、中間者攻撃者が認証なしの 2 バイト偽造レコードで通信を正当終了として切断できる。

2. 観点: TLS 1.3 ハンドシェイク中の `CCS` 無限ループ DoS と `MAX_USELESS_RECORDS` 未検査 / 重大度: 高
   根拠: `src/runtime/tls.rs:946-984` vs `35, 793-799`; Go `crypto/tls/common.go:73`。
   何が問題か: `read_tls13_hs` (`955-957, 974-976` 行) は `content_type == 20`（ChangeCipherSpec）を無制限に `continue` しており、`MAX_USELESS_RECORDS = 16` の上限検査を持たないため、ハンドシェイク中の無限 CCS 送出でスレッドをハングさせられる。さらに `MAX_USELESS_RECORDS` はどのテストでも発火させていない。

3. 観点: X25519 低位数点（オールゼロ共有鍵）未拒否・暗号スイート/署名アルゴリズム未検証・RSA TLS 非対応・シークエンス番号ラップ / 重大度: 高
   根拠: `src/runtime/tls.rs:184, 358, 449-453, 471, 584, 722, 1155-1200, 1278-1299, 1378-1402`; Go `crypto/ecdh/x25519.go:85-87`, `crypto/tls/handshake_client.go:1087-1120`。
   何が問題か: (a) X25519 出力が全ゼロ `[0u8; 32]` になっても拒否しない（Go `ecdh/x25519.go:85-87` 違反）。(b) `parse_server_hello` (`1162` 行) は選択暗号スイート値を一切検証せず素通りし、`verify_tls13_cert_verify` (`1283-1290` 行) と `parse_and_verify_tls12_ske` (`1384-1394` 行) も `SignatureScheme` 2 バイトを無視し、`PublicKey::EcP256` 以外（RSA サーバ証明書を含む）をすべて拒否する。そのためハンドシェイク時の `defaultMaxRSAKeySize = 8192` 制限も TLS 層では機能していない。(c) RFC 8446 §4.1.3 ダウングレードセンチネルは `\x01` のみ確認し `\x00`（TLS <=1.1 へのダウングレード）を確認せず、`accept` 側 (`666` 行) はセンチネルを付与しない。(d) `TrafficKey::nonce` (`184` 行) が `seq.wrapping_add(1)` でナンス再利用防止上限を持たない。(e) エラー時にピアへ TLS Alert レコードを送出しない。

4. 観点: BoGo シム欠如・負系ハンドシェイクテスト欠如・`Net.tlsGet` 未配線 / 重大度: 高
   根拠: `tests/adr0007.rs:1166-1231`, `src/stdlib.rs:1884-1906`, `src/runtime/mod.rs:285-295, 319`, `docs/adr/0007-standard-library-and-independent-runtime.md:29, 56, 67`; Go `crypto/tls/bogo_shim_test.go:182-240`。
   何が問題か: ループバックテスト (`tests/adr0007.rs:1179-1218`) 自体は実暗号ハンドシェイク（X25519 + HKDF/PRF + ECDSA P-256 + ChaCha20-Poly1305 + X.509 検証）を実行しているが、`BoGo` シムおよび `bogo_config.json` は存在せず（`1220-1231` 行の `TlsRecord::decode_with_limit` 2 行のみ）、ダウングレード拒否、Finished MAC 不正、証明書検証失敗、CertificateVerify 署名不正をハンドシェイク上で試す負系テストが無い。また `stdlib.rs` が宣言する `Net.tlsGet` / `Net.fetch` は `RuntimeHostHandler` に実装されていない。

### 5. `src/runtime/x509.rs`

1. 観点: `SSL_CERT_FILE` / `SSL_CERT_DIR` がシステム標準ルートを上書きしない信頼ストア不備 / 重大度: 高
   根拠: `src/runtime/x509.rs:425-445`; Go `crypto/x509/root.go:156-181`。
   何が問題か: Go では環境変数 `SSL_CERT_FILE` または `SSL_CERT_DIR` が指定された場合、既定の OS パス列を置き換える (`root.go:157-159, 174-181`)。しかし `CertPool::load_linux_roots` (`src/runtime/x509.rs:429-442`) は環境変数の後ろに `LINUX_CERT_FILES` / `LINUX_CERT_DIRS` を追記するため、検証環境やサンドボックスで `SSL_CERT_FILE` を限定しても Linux 既定ルート CA が常に追加で信頼される。

2. 観点: macOS `Security.framework` 境界欠如・RFC 9618 ポリシー検証欠如・`distrustedSPKIHashes` 既定リスト欠如・未知 Critical 拡張無視 / 重大度: 高
   根拠: `src/runtime/x509.rs:488-495, 506, 886-975`, `src/runtime/tls.rs:1413`, `docs/adr/0007-standard-library-and-independent-runtime.md:16`, `docs/research/standard-library-specification.md:82-83`; Go `crypto/x509/root_darwin.go:16-126`, `crypto/x509/verify.go:1193-1438`; `rg -n -i 'policy|SecTrust|Security\.framework' src`。
   何が問題か: (a) macOS で `Security.framework` (`SecTrustEvaluateWithError`) を一切呼ばず、`/etc/ssl/cert.pem` の固定読込のみを行っている。(b) Go 1.27.4 が実装する RFC 9618 ポリシーグラフ (`CertificatePolicies` / `PolicyMappings` / `PolicyConstraints`) が存在しない。(c) Go の `distrustedSPKIHashes` 既定ブロックリスト（8 ハッシュ）が存在せず、`tls.rs:1413` も空スライス `&[]` を渡している。(d) `parse_extension` (`src/runtime/x509.rs:886-975`) は拡張の `critical` フラグを無視し未知拡張を素通りするため、`NameConstraints` (`2.5.29.30`) 等の制約が付いた CA も検証をすり抜ける。

3. 観点: ASN.1 時刻パースでのパニック DoS・整数ラップ・`alreadyInChain` 欠陥・ネスト EKU / 複数チェーン / 鍵長判定の乖離 / 重大度: 高
   根拠: `src/runtime/x509.rs:214, 323, 352, 551-680, 703-715, 755, 804-843, 910-918, 997-1025`; Go `crypto/x509/verify.go:686-726, 950-952, 994-1046`。
   何が問題か: (a) `parse_asn1_time` (`808-821` 行) が ASCII 確認前に `&s[0..2]` / `&s[2..12]` / `rest[8..10]` をバイトスライスするため、非 ASCII UTF-8 を含む不正証明書でパニックする。(b) `pathLenConstraint` (`915` 行) で `(plen << 8)` が 8 バイト超で桁落ちラップし、負値整数も拒否しない。(c) `build_chains` (`662` 行) の循環検出が `raw_der` 完全一致のみで、Go の `alreadyInChain` (`Subject` + `SPKI` + `SAN` 一致による相互クロス署名循環検出、`verify.go:686-726`) になっておらず、しかも最初に署名一致した 1 チェーンだけ返して `validate_chain_constraints` (`556-558` 行) を行うため、別経路に有効チェーンがあっても期限切れ別経路で失敗する。(d) `check_eku` (`576-595` 行) が各証明書独立で `any` 判定するため、複数用途指定時に Leaf=`ServerAuth` / Inter=`ClientAuth` のような空交差を通す（Go `checkChainForKeyUsage` `verify.go:994-1046` と不一致）。(e) `verify_hostname` (`323` 行) が `[::1]` 形式の IPv6 ブラケットを剥がさず、`check_key_size` (`352, 568` 行) がビット長を `bytes * 8` で丸め（1017-bit RSA 鍵を 1024-bit として許容）、ECDSA P-384 / Ed25519 / SHA-384 / SHA-512 に非対応で実在ルート CA 群を検証できない。

4. 観点: `x509-limbo` コーパス未導入 / 重大度: 中
   根拠: `tests/adr0007.rs:1233-1304`, `docs/adr/0007-standard-library-and-independent-runtime.md:29, 56, 67`; Go `crypto/x509/x509limbo_test.go:1-60`。
   何が問題か: テスト名に `x509_limbo` を含むが `limbo.json` コーパスは未導入であり、独自ビルダー `build_test_cert_and_key` で生成した少数（4 件＋前の 5 件）の合成 ECDSA 証明書しか検証していない（RSA 署名検証テストも皆無）。
   確認済み（問題なし）: ECDSA P-256 署名検証は実計算であり（スタブではない）、`MAX_CHAIN_SIGNATURE_CHECKS = 100` 超拒否・直接循環拒否・CN のみ一致の拒否・`pathlen=0` 拒否・SPKI ブロック・期限切れ拒否は `tests/adr0007.rs:417-642, 1234-1304` で通過を確認。

## Section 2: Security Audit

### 秘密情報の混入
- 確認済み（問題なし）: `rg` および `git log --all --stat -- '.env*' '*.pem' '*.key' '*.p12' '*.pfx' '*secret*' '*token*'` により全追跡ファイルおよび履歴を走査し、秘密鍵・API トークン・認証情報の混入が無いことを確認（`tests/adr0007.rs:385-386` 等の `[0x11; 32]` はテスト用ダミースカラー）。

### 外から来る入力の扱い
1. 観点: サンドボックスおよびマニフェスト・テスト境界でのパス越境・ファイル操作 / 重大度: 高
   根拠: `src/runtime/mod.rs:60-83, 178-248`, `src/manifest.rs:166-169`, `src/testing/emet_bridge.rs:603-658, 709-746`。
   何が問題か: (a) `RuntimeHostHandler::resolve_path` (`src/runtime/mod.rs:60-83`) は `is_absolute()` と `ParentDir` のみ弾き、`fs::canonicalize` によるシンボリックリンク解決先が `sandbox_root` 内に留まるかを検査しないため、サンドボックス内の symlink を通じてホスト側の任意ファイルを読み書き・`remove_dir_all` で削除できる。(b) `EmetManifest::resolve_entry_file` (`src/manifest.rs:166-169`) は `emet.toml` の `[package].entry` に対し `..` や絶対パス (`/etc/passwd`) を検証せず `root_dir.join(entry)` する。(c) `DocFile` (`src/testing/emet_bridge.rs:709-711`) および `GoldenString` (`635-658` 行) は純粋 `TestTree` 生成・純粋テスト区分 (`TestEffectClass::PureDeterministic`) でありながら `.emet` が与えた任意ホストパスへ `fs::read_to_string` やゴールデンファイル作成を実行する。

2. 観点: 信頼できない入力に対する再帰スタックオーバーフロー・パニック・OOM / 重大度: 高
   根拠: `src/manifest.rs:642-741`, `src/syntax.rs:2385-2631, 2958-3379`, `src/runtime/x509.rs:804-843`, `src/runtime/dns.rs:448-499`, `src/runtime/tls.rs:946-984, 1016, 1046`, `src/testing/emet_bridge.rs:582`。
   何が問題か: `src/json.rs:9, 292, 329` には `DEFAULT_MAX_JSON_DEPTH = 256` がある一方、`TomlParser` (`src/manifest.rs:642-741` の `parse_array` / `parse_inline_table`) と Emet 構文パーサ (`src/syntax.rs:2385-3379` の括弧/式/型再帰) には再帰深度上限が無く、深いネスト入力でスタックオーバーフローする。さらに Section 1 で挙げた `x509::parse_asn1_time` パニック、`dns::read_name` 圧縮展開メモリ枯渇、`tls::read_tls13_hs` 無限 CCS ループ、`tls::build_client_hello` の `server_name` / `exts` 長 `u16` 切り捨て、`emet_bridge.rs:582` の `depth + 1`（`usize::MAX` 時パニック）が存在する。また `src/testing/runner.rs:518-521` の `timeout_ms` はテスト終了後の事後計測であり、ハングするテストを中断しない。

3. 観点: `unsafe` ブロックの妥当性 / 重大度: 低
   根拠: `src/runtime/os.rs:178-235, 259-407, 432-543`。
   何が問題か（確認結果）: すべての `unsafe` は `src/runtime/os.rs` 内に閉じ込められており、`linux::syscall6` のレジスタ制約・`options(nostack)`（`nomem` なし）および `darwin` の `libSystem.B.dylib` (`__error`, `fcntl`, `Timespec`) の型レイアウトは妥当だが、前述の `linux::getrandom` `n == 0` 無限ループと `monotonic_nanos` (`344, 511` 行) の未検査整数乗算、`mod.rs:278` の `ns as i64` 符号ラップが残る。

### 権限
- 確認済み（問題なし）: `.github/workflows/ci.yml:8-9, 24, 38` と `.github/workflows/docs.yml:8-9, 22, 35` は最小権限 `permissions: contents: read` と全チェックアウトでの `persist-credentials: false` を設定し、`BASE_SHA`/`HEAD_SHA` を `env:` 経由で渡しておりスクリプトインジェクションはない。`.githooks/*`・`scripts/**/*.sh` は `0755`、その他ファイルも world-writable なし。

### 依存の取り込みと固定
1. 観点: CI ワークフローでの Rust ツールチェーン未固定 / 重大度: 中
   根拠: `.github/workflows/ci.yml:34-41`, `Cargo.toml:1-9`, `Cargo.lock:1-7`, `.github/workflows/docs.yml:19, 23, 33`。
   何が問題か: `Cargo.toml` の `[dependencies]` は空、`Cargo.lock` も外部クレート `0` 件、`--locked` 付き実行、`actions/checkout` (`3d3c42e5aac5ba805825da76410c181273ba90b1`) と `tett23/adr-guard` (`ab55769152ed0f8a3465ee3435a2df43ab9d067f`) の SHA 固定は満たされている。しかし `ci.yml:34-41` には `rust-toolchain.toml` もアクションによるツールチェーン版固定も無く、`ubuntu-24.04` のプリインストール `rustc`/`clippy` に依存するため将来のランナー更新で `-D warnings` やビルド再現性が壊れる。

## 未確認事項

- **Linux (`x86_64` / `aarch64`) 上でのビルド・実動**: 本監査は macOS `arm64`（`Darwin 27.0.0`）上で実施したため、`src/runtime/os.rs:115-410` の `#[cfg(target_os = "linux")]`（`syscall6`, `getpid`, `pipe2`, `read_fd`, `write_fd`, `close_fd`, `openat`, `fcntl`, `clock_gettime_monotonic`, `wall_time_secs`, `getrandom`, `nanosleep_ms`）、`CertPool::load_linux_roots`、および `tests/adr0007.rs:245-258` (`ldd`) と `:1004-1017` の実行結果は **未確認**（特に `linux::openat` と `linux::fcntl` は `tests/adr0007.rs:1004-1017` にもテストが無い）。
- **外部実ネットワークに対する DNS / TLS 接続**: 外部 DNS サーバおよびインターネット上の実 TLS サーバへの接続検証は未実施（`tests/adr0007.rs` のローカルループバックのみ実行確認）。
