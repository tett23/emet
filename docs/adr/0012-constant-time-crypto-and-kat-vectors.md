# ADR 0012: 暗号プリミティブの定数時間実装、正規 DER 検証、および外部既知ベクタ完全検証

Status: accepted-pending

## 文脈

[ADR 0007](0007-standard-library-and-independent-runtime.md) は `openssl` 等の外部暗号ライブラリに依存しない pure Rust 暗号プリミティブを採択した。
しかし 2026-12-08 の[セキュリティ監査記録](../audits/2026-12-08-security-audit.md)によって、ECDSA P-256 署名と AES-128 および GHASH の秘密値依存分岐およびテーブル索引によるタイミングサイドチャネル、独自ナンス導出、非正規 DER 整数受理、ならびに既知ベクタと境界テストの重大な欠落が判明した。

## 調査した事項

- `src/runtime/crypto.rs`（1074〜1098 行、1312 行、1324 行、1392〜1459 行）の `ecdsa_p256_sha256_sign` が秘密鍵 `d` とナンス `k` のビット値を `if k.bit(i)`、`P256Jac::add` の条件分岐、および `inv_mod_prime` の可変長分岐で処理しており、タイミング差異から秘密鍵を復元できる危険性があることを確認した。
- 同署名のナンス生成（1432〜1438 行）が標準 RFC 6979 ではなく独自 HMAC 構成であり、`parse_der_uint`（1556 行）が冗長な先頭 `0x00` バイトを許容して ECDSA 署名の非正規表現を許していることを確認した。
- `aes128_expand_key` と `aes128_encrypt_block`（857〜860 行、880 行）が可変添字 `AES_SBOX[idx]` ルックアップを行い、`gf128_mul`（910 行、915 行）が秘密副鍵 `h` のビットで分岐していることを確認した。
- `tests/adr0007.rs`（1053〜1164 行）およびリポジトリ全体において、`src/runtime/crypto.rs`（1568〜1608 行）の `rsa_pkcs1v15_sha256_verify` を呼ぶテストが 0 件であり、RFC 8439 ChaCha20-Poly1305、NIST SP 800-38D AES-128-GCM、実際の 4 GiB 境界を跨ぐ SHA-256 ダイジェスト、`hmac_sha256` の `key.len() > 64` 分岐、`hkdf_expand_label`、および `tls12_prf_sha256` の外部既知ベクタテストが欠落していることを確認した。

## 実装すること

1. **P-256 ECDSA の定数時間化と RFC 6979 準拠**：
   - `P256Jac::add` とスカラー倍算を完全加法公式および固定テーブル定数時間選択（ビットマスク `ct_select` / Montgomery ラダー）へ置き換え、`U256::mul_mod`、`U256::pow_mod`、および `inv_mod_prime` を秘密ビット依存分岐のない固定長定数時間演算（フェルマーの小定理に基づくべき乗等）へ置換する。
   - 秘密ナンス `k` の生成を RFC 6979 準拠の決定的 HMAC-DRBG へ置き換える。
2. **定数時間 AES-128 および定数時間 GHASH**：
   - `aes128_expand_key` と `aes128_encrypt_block` の `AES_SBOX` 配列索引を定数時間ビットスライス演算またはマスク選択に置換し、データ依存のキャッシュアクセスを完全に排除する。
   - `gf128_mul` の秘密ビット条件分岐をビットマスク演算（`0u128.wrapping_sub(bit)`）へ置換する。
3. **正規 DER 整数検証の厳格化**：
   - `parse_der_uint` で先頭冗長 `0x00`（次バイト最上位ビットが `0` の場合）と不必要な多バイトゼロ表現を拒否し、DER 符号化の一意性を保証する。
4. **外部既知ベクタ（KAT）と 4 GiB 境界実測の完備**：
   - `rsa_pkcs1v15_sha256_verify` の単体テスト（正常署名、改竄署名、不正パディング、先頭ゼロ欠落等の拒否）を追加する。
   - RFC 8439（ChaCha20-Poly1305）、NIST SP 800-38D（AES-128-GCM）、`hmac_sha256`（`key.len() > 64`）、`hkdf_expand_label`、および `tls12_prf_sha256` の外部既知ベクタ検証を追加する。
   - 固定チャンク再利用により `4 GiB + k` バイトの実データを `Sha256::update` へ入力し、Go `sha256_test.go` 相当の 32 ビット長境界越え実ハッシュ値を検証する。
5. **Lean 4 による定数時間置換と正規 DER 一意性の形式検証**：
   - `formal/CryptoConstTime.lean` を追加し、ビットスライス版 AES S-box 演算の全 256 入力に対する参照 `AES_SBOX` テーブルとの完全一致（`decide` による全探索証明）、ビットマスク `gf128_mul` の代数等価性、および正規 `parse_der_uint` の整数値との単射性定理を証明する。

## 実装しないこと

- インラインアセンブリ（AES-NI や SHA 命令群）の導入（純粋 Rust 定数時間実装の監査可能性を優先し、ハードウェア拡張は将来の最適化課題に留める）。
- 非決定的な乱数乱用を許す ECDSA 非標準変種。

## 不変条件

- I1: 秘密鍵 `d`、ナンス `k`、AES 鍵と平文ブロック、および GHASH 副鍵 `h` に依存した条件分岐および可変配列添字参照が存在しない。
- I2: `ecdsa_p256_sha256_sign` の出力署名は RFC 6979 テストベクタと一致し、`parse_der_uint` は冗長な先頭 `0x00` バイトを持つ非正規 DER 整数を受理しない。
- I3: SHA-256、HMAC-SHA256、HKDF-SHA256、TLS 1.2 PRF、ChaCha20-Poly1305、AES-128-GCM、および RSA PKCS#1 v1.5 の各プリミティブが公式外部既知ベクタおよび 4 GiB 境界入力と一致する。
- I4: 定数時間 S-box の機能等価性と正規 DER 符号化の単射性は `lean formal/CryptoConstTime.lean` により `sorry` なしで証明される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 全 0 と全 1 を含む秘密鍵およびテストメッセージに対する RFC 6979 P-256 署名と AES-128-GCM 演算 | 秘密値依存分岐とテーブル索引を経由せず RFC 6979 および NIST ベクタと一致する | I1, I2 |
| 先頭 `0x00 0x01` の冗長 DER 整数を含む署名データ | `parse_der_uint` が非正規符号化としてエラーを返す | I2 |
| RFC 8439、SP 800-38D、長鍵 HMAC、RSA PKCS#1 v1.5、および実 `4 GiB + 1` B の SHA-256 | 全件公式期待値と一致し不正パディング署名を拒否する | I3 |
| ビットスライス AES S-box の全 256 通りと正規 DER 定理 | `lean formal/CryptoConstTime.lean` が終了コード 0 で証明を通す | I4 |

## 受けいれ条件

- A1: 暗号モジュールから秘密値依存分岐と可変 `AES_SBOX` 索引が除去され、RFC 6979 と正規 DER 検証のテストが通過する。
- A2: `rsa_pkcs1v15_sha256_verify`、AEAD KAT、長鍵 HMAC、TLS 鍵導出、および 4 GiB 超 SHA-256 の全テストが通過する。
- A3: `lean formal/CryptoConstTime.lean` が `sorry` なしで通過する。

## テスト設計

- 単体テスト、適合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0012 I1: P256署名とAES128とGHASHが秘密値依存分岐とSBOX索引を持たない`
  - `ADR 0012 I2: RFC6979決定的署名の一致と冗長ゼロDER整数の拒否を検証する`
  - `ADR 0012 I3: AEADとRSAとHKDFとPRFと4GiB超SHA256が外部既知ベクタに一致する`
  - `ADR 0012 I4: Lean4のCryptoConstTimeモデルがsorryなしで検証される`
  - `ADR 0012 A1: 定数時間プリミティブで既存の暗号およびTLS往復テストが通る`
  - `ADR 0012 A2: RSA_PKCS1v15不正パディング拒否と長鍵HMAC_SHA256境界が通る`
  - `ADR 0012 A3: ビットスライスAESの256入力網羅同値検証がRustとLean4で通る`

## トレードオフ

- ビットスライスまたは固定走査ベースの定数時間 AES と P-256 実装はテーブル索引より CPU サイクル数が増えるが、同一ホストや共有コンテナからのキャッシュタイミング攻撃を構造的に遮断できる。
- 実 `4 GiB` SHA-256 境界テストは数秒の計算時間を要するが、64 ビット長カウンタ結合バグを末尾細工なしに実測で検出できる。

## 参考文献

- [2026-12-08 セキュリティ監査記録](../audits/2026-12-08-security-audit.md)
- [ADR 0007](0007-standard-library-and-independent-runtime.md)
