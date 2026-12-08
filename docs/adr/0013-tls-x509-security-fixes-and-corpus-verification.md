# ADR 0013: TLS 1.2/1.3 および X.509 脆弱性修正、コーパス適合検証統合、ならびに状態遷移形式検証

Status: accepted-pending

## 文脈

2026-12-08 の[セキュリティ監査記録](../audits/2026-12-08-security-audit.md)および[適合監査記録](../audits/2026-12-08-conformance-audit.md)により、`src/runtime/tls.rs` と `src/runtime/x509.rs` に多数の高重大度欠陥が検出された。
主な問題は平文 `CloseNotify` 受理による切り捨て攻撃、TLS 1.3 ハンドシェイク中の無制限 `CCS` による無限ループ DoS、X25519 全ゼロ共有鍵と暗号スイートおよび署名アルゴリズム検証の欠落、`SSL_CERT_FILE` 上書き違反、未知 `critical` 拡張の素通り、ASN.1 時刻パースでのパニック、ならびに `BoGo` シムと `x509-limbo` コーパスおよび `Net.tlsGet` 配線の欠如である。
これらは状態機械の安全性や再帰停止性に直結するため、実装修正とともに TLA+ と Lean 4 による形式検証を導入する。

## 調査した事項

- `src/runtime/tls.rs`（830〜833 行）の `pull_app_data` は暗号化確立後のレコードに対し `open_tls12(&rec)` で復号と認証を行う前に平文 `Alert(CloseNotify)` を受理している。
- `src/runtime/tls.rs`（35 行、946〜984 行）の `read_tls13_hs` は `MAX_USELESS_RECORDS = 16` を検査せず `content_type == 20`（ChangeCipherSpec）を無制限に継続し、どのテストも上限発火を検証していない。
- `src/runtime/tls.rs`（184 行、358 行、449〜453 行、471 行、584 行、666 行、722 行、1155〜1200 行、1278〜1299 行、1378〜1402 行）において、X25519 全ゼロ `[0u8; 32]` 共有鍵の未拒否、`parse_server_hello` の選択暗号スイート無検査、`SignatureScheme` 無視と RSA 証明書非対応（`defaultMaxRSAKeySize = 8192` 未機能）、RFC 8446 §4.1.3 `\x00` ダウングレードセンチネル見落としとサーバ側付与欠如、`TrafficKey::nonce` の `wrapping_add` ラップ、TLS Alert 送出欠如、`build_client_hello` の `u16` 切り捨て、および `src/runtime/mod.rs` での `Net.tlsGet` / `Net.fetch` 未配線を確認した。
- `src/runtime/x509.rs`（214 行、323 行、352 行、425〜445 行、488〜506 行、551〜755 行、804〜843 行、886〜975 行、997〜1025 行）および `src/runtime/tls.rs`（1413 行）において、`SSL_CERT_FILE` / `SSL_CERT_DIR` が標準ルートを上書きせず追記する問題、Go 既定の `distrustedSPKIHashes`（8 ハッシュ）と RFC 9618 ポリシー検証欠如、未知 `critical` 拡張（`NameConstraints` 等）の素通り、`parse_asn1_time` の非 ASCII バイトスライスパニック、`pathLenConstraint` の負値受理とシフト桁落ち、`build_chains` の `alreadyInChain`（Subject + SPKI + SAN）および多経路バックトラック欠如、単一ノード独立の `check_eku`、`[::1]` IPv6 ブラケット未除去、`bytes * 8` 鍵長丸め、P-384 / Ed25519 / SHA-384 / SHA-512 未対応を確認した。
- `tests/adr0007.rs`（1166〜1304 行）には `BoGo` シム、`bogo_config.json`、負系ハンドシェイクテスト、および `x509-limbo`（`limbo.json`）テストハーネスが存在しなかった。

## 実装すること

1. **TLS 1.2 / 1.3 プロトコルおよび暗号境界の修正**：
   - `pull_app_data` における暗号化後レコードはすべて AEAD 復号とタグ検証（`open_tls12`）を通過した後にのみ内包平文の Alert やデータとして処理し、認証前平文 `CloseNotify` を即エラーで拒否する。
   - `read_tls13_hs` を含む全ハンドシェイクループで連続 `ChangeCipherSpec` 等の無効レコード回数を `MAX_USELESS_RECORDS = 16` に制限する。
   - X25519 共有秘密 `[0u8; 32]` を必須拒否し、`parse_server_hello` で提示暗号スイート集合との一致を検証し、TLS 1.2 と TLS 1.3 の双方で `SignatureScheme` を厳密検証して ECDSA P-256 / P-384、Ed25519、および RSA（`defaultMaxRSAKeySize = 8192` 上限検査付き）を正しく検証する。
   - RFC 8446 §4.1.3 のダウングレードセンチネル `\x01`（TLS 1.2）と `\x00`（TLS 1.1 以下）の双方をクライアントで検査し、`accept` サーバ側も正しいセンチネルを書き込む。
   - `TrafficKey::nonce` の `wrapping_add` を廃し、最大レコード番号到達時にナンス再利用エラーを返して接続を終了し、致命的失敗時はピアへ適切な TLS Alert を送出する。
   - `build_client_hello` の SNI と拡張長に明示的長さ検査を入れて `u16` 切り捨てを防ぎ、`RuntimeHostHandler` で `Net.tlsGet` と `Net.fetch` を実ネットワークまたはモック TLS 境界へ接続する。
2. **X.509 ストア、未知 `critical` 拡張、ポリシー、およびパス構築の修正**：
   - `SSL_CERT_FILE` および `SSL_CERT_DIR` が指定された場合は `LINUX_CERT_FILES` および `LINUX_CERT_DIRS` を追記せず上書きに統一する（Go `root.go:156-181` 準拠）。
   - Go 標準ライブラリの既定 `distrustedSPKIHashes`（8 ハッシュ）を標準組み込みし、`tls.rs` からも必ず適用する。
   - すべての未実装拡張で `critical == true` の場合は証明書検証を無条件で失敗させ、`NameConstraints`（`2.5.29.30`）、RFC 9618 の `CertificatePolicies` / `PolicyMappings` / `PolicyConstraints` ポリシーグラフ検証を実装する。
   - `parse_asn1_time` のバイトスライス前に `is_ascii()` を検証し、`pathLenConstraint` は負数と `usize`/64 ビット上限超過をエラーにする。
   - `build_chains` に `Subject + SPKI + SAN` に基づく Go 準拠 `alreadyInChain` と有効経路探索バックトラック（`MAX_CHAIN_SIGNATURE_CHECKS = 100` 上限下）を導入し、チェーン全体で EKU 交差が非空になる検証（`checkChainForKeyUsage`）を行う。
   - `verify_hostname` で `[::1]` 等の IPv6 ブラケットを剥離し、`check_key_size` で最上位ビット基準の正確なビット長を計算し、P-384、Ed25519、SHA-384、SHA-512 署名を実装する。
3. **`BoGo` シムと `x509-limbo` コーパス検証の統合**：
   - 実行可能な `BoGo` シムバイナリと `bogo_config.json`、およびダウングレード拒否、Finished 不正、CertificateVerify 不正、平文 CloseNotify 拒否、`MAX_USELESS_RECORDS` 超過、および全ゼロ X25519 を含む負系 TLS ハンドシェイクテストを実装する。
   - `x509-limbo` テストベクタ（`limbo.json` 形式ハーネスと RSA / EKU 交差 / 複数チェーン / 未知 critical / 非 ASCII 時刻 / ブロック SPKI 群）を組み込んで実行する。
4. **TLA+ および Lean 4 による状態遷移とパス検証の形式検証**：
   - `formal/TlsHandshake.tla` を追加し、クライアントとサーバの状態遷移において暗号鍵確立後の平文 `CloseNotify` 非受理（`NoPlaintextCloseNotifyAfterKeys`）、無用レコード数上限（`UselessRecordsBounded`）、シーケンス番号非ラップ（`NoSequenceWrap`）、およびダウングレードセンチネル拒否（`NoDowngradeBypass`）の不変条件を記述し検証可能にする。
   - `formal/X509Verify.lean` を追加し、未知 `critical` 拡張を 1 つでも含むチェーンが必ず拒否される定理（`criticalUnknownRejected`）、`alreadyInChain` 関係に対する探索非循環および `MAX_CHAIN_SIGNATURE_CHECKS = 100` 下での有限停止性定理、ならびにポリシーグラフ判定の停止性を証明する。

## 実装しないこと

- TLS 1.0 や TLS 1.1 の平文ダウングレード受け入れ、および 0-RTT Early Data。
- `NameConstraints` の X.400 ディレクトリ名など実利用のないレガシー一般名形式の解釈（存在時に `critical` なら安全側で拒否する）。

## 不変条件

- I1: TLS 1.2 と TLS 1.3 において暗号確立後は未認証平文 `Alert(CloseNotify)` を絶対に受理せず、連続 `CCS` は 16 回超過時に接続を中断し、ナンス番号ラップおよび X25519 全ゼロ共有鍵は必ず拒否される。
- I2: TLS 交渉の暗号スイート、署名スキーム、および RFC 8446 `\x00`/`\x01` ダウングレードセンチネルが常に検証され、RSA 8192 ビット超過鍵はハンドシェイク時に拒否される。
- I3: X.509 検証は `SSL_CERT_FILE` 上書き、既定 `distrustedSPKIHashes`、未知 `critical` 拡張拒否、RFC 9618 ポリシー検証、チェーン全体 EKU 交差、`alreadyInChain`、および正確な鍵ビット長検査を満たし、不正 UTF-8 等でパニックしない。
- I4: `TlsHandshake.tla` の全安全性不変条件と `lean formal/X509Verify.lean` の未知 `critical` 拡張拒否および有限停止定理が成立する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 暗号確立後に送信される平文 `Alert(CloseNotify)`、X25519 全ゼロ共有鍵、または 17 連続の TLS 1.3 `CCS` | 即座にエラーおよび Alert で切断し、切り捨てや無限ループを起こさない | I1 |
| `ServerHello.random` に `\x00` または `\x01` を含むダウングレード、未交渉暗号スイート、不一致 `SignatureScheme` | ハンドシェイク失敗として拒否される | I2 |
| `SSL_CERT_FILE` 限定環境、未知 `critical` 拡張証明書、非 ASCII ASN.1 時刻、交差空 EKU チェーン、期限切れ経路と正常経路が混在する複数チェーン | 限定ルートのみ信頼し、未知拡張と空交差 EKU を拒否し、非 ASCII を安全エラーとし、有効別チェーンを発見する | I3 |
| 形式モデル `formal/TlsHandshake.tla` および `formal/X509Verify.lean` | 状態遷移不変条件を満たし `lean formal/X509Verify.lean` が終了コード 0 で通る | I4 |

## 受けいれ条件

- A1: TLS 1.2 と TLS 1.3 の負系ハンドシェイクテスト、`BoGo` シム整合、および `Net.tlsGet` / `Net.fetch` 結合テストが通過する。
- A2: `x509-limbo` コーパスハーネスと、RSA 証明書、P-384、Ed25519、`SSL_CERT_FILE` 上書き、`distrustedSPKIHashes`、RFC 9618 ポリシー、および未知 `critical` 拒否の全テストが通過する。
- A3: `lean formal/X509Verify.lean` が `sorry` なしで通過し、`formal/TlsHandshake.tla` が `docs/research/formal-verification-models.md` と対応づけられる。

## テスト設計

- 単体テスト、適合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0013 I1: 平文CloseNotify拒否とCCS上限16とX25519ゼロ鍵拒否とナンス非ラップを守る`
  - `ADR 0013 I2: ダウングレードセンチネルと暗号スイートとSignatureSchemeとRSA上限を検証する`
  - `ADR 0013 I3: SSL_CERT_FILE上書きと未知critical拡張拒否とEKU交差および複数経路探索が通る`
  - `ADR 0013 I4: Lean4のX509VerifyモデルとTlsHandshake仕様が検証条件を満たす`
  - `ADR 0013 A1: BoGoシム負系テストとNet_tlsGet配線が動作する`
  - `ADR 0013 A2: x509limboコーパスと既定distrustedSPKIHashes8件とP384とEd25519および非ASCII時刻が通る`
  - `ADR 0013 A3: Lean4のX509Verifyモデルがsorryなしで通りTlsHandshakeのモデル対応が検証される`

## トレードオフ

- 複数チェーンのバックトラック探索と RFC 9618 ポリシーグラフ導入により X.509 検証のコード量と探索コストが増えるが、`MAX_CHAIN_SIGNATURE_CHECKS = 100` 上限によって計算量を抑えつつ実在 PKI のクロス署名チェーンを正しく検証できる。
- 未知の `critical` 拡張を例外なく失敗とする方針は非標準の実験証明書を拒否するが、RFC 5280 と Go 準拠の安全側原則を厳守できる。

## 参考文献

- [2026-12-08 セキュリティ監査記録](../audits/2026-12-08-security-audit.md)
- [2026-12-08 適合監査記録](../audits/2026-12-08-conformance-audit.md)
- [standard-library-specification.md](../research/standard-library-specification.md)
- [ADR 0007](0007-standard-library-and-independent-runtime.md)
