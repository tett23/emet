# ADR 0011: Go 準拠 DNS リゾルバの DoS およびスプーフィング対策と解決網羅テスト

Status: accepted-pending

## 文脈

2026-12-08 の[セキュリティ監査記録](../audits/2026-12-08-security-audit.md)は、`src/runtime/dns.rs` に DNS 名前圧縮展開によるメモリ枯渇 DoS、UDP 応答ヘッダと質問一致の検証欠如による 1 パケット妨害、`random_bytes` 失敗時の取引 ID `0` フォールバック、および `trust-ad` 等 `resolv.conf` オプション無視が残存していることを指摘した。
また `tests/adr0007.rs` が実際には `/etc/hosts` しか引いていない箇所があり、並列 A と AAAA 解決やエラー処理の結合テストが不足している。

## 調査した事項

- `src/runtime/dns.rs`（448〜499 行）の `read_name` はジャンプ回数上限 `jumps > 64` のみ検査しており、Go の `golang.org/x/net/dns/dnsmessage/message.go`（1929 行、2081〜2108 行）が持つ非圧縮ドメイン名総長上限 `nonEncodedNameMax = 254` とラベル内のドット `.` 禁止（Go #56246）を欠く。
- このため 64 KiB の単一 TCP パケットで 64 段の後方ポインタを連鎖させると 1 つの名前あたり数 MB を確保でき、さらにルートラベル（`len == 0`）が `"."` ではなく `""` を返す乖離がある。
- `src/runtime/dns.rs`（639〜641 行、678〜702 行）と Go `net/dnsclient_unix.go`（60 行、96〜134 行）を比較し、`exchange_udp` が `qr == true` と Question 一致を検査せず、取引 ID 不一致パケットを受信した際にタイムアウトまで待機継続せず即座に失敗するため偽パケット 1 通で名前解決を妨害できることを確認した。
- 同 `query`（640 行）が `random_bytes` のエラーを `let _ =` で握り潰し取引 ID `0` を使用すること、`encode_query`（333 行）が `trust_ad` フラグを参照せず `0x0100u16` 固定であること、`usevc` と `search` 内 `"."` 除外と `dnsDefaultSearch()` が未実装であること、`NOERROR` 回答 0 件と CNAME のみの応答を `NoNameservers` として扱うこと、および `tests/adr0007.rs`（357 行、1019〜1048 行）のテスト不足を確認した。

## 実装すること

1. **DNS 名前圧縮展開の有限保証と正規化**：
   - `read_name` に非圧縮表現の最大長 `NON_ENCODED_NAME_MAX = 254` バイト制限と単一ラベル内 `.` 文字拒否（Go #56246 準拠）を導入し、上限超過または不正文字検出時は即座に `DnsError` で失敗する。
   - ルートラベル（長さ `0`）の復号結果を空文字列ではなく `"."` として返す。
   - 圧縮ポインタ追跡の最大遷移回数 `MAX_POINTER_JUMPS = 64` と非圧縮名前長上限 `NON_ENCODED_NAME_MAX = 254` バイトの双方を逐次検査し、固定上限を超えるメモリ割り当てを防止する。
2. **UDP 応答検証、乱数失敗伝播、および `resolv.conf` 準拠**：
   - `query` で `random_bytes` のエラーを呼び出し元へ `?` で返し、予測可能な取引 ID `0` へのフォールバックを禁止する。
   - `exchange_udp` で受信パケットの `qr == true` と Question セクション一致（名前、型、クラス）を検査し、取引 ID または Question が不一致のパケットは破棄してリトライタイムアウト期限まで次の受信を待つ。
   - `cfg.trust_ad` が真のとき `encode_query` のフラグへ `AD` ビット（`0x0020`）を立て、`resolv.conf` の `usevc` 別名、`search` 行の `"."` 除外、および `dnsDefaultSearch()` の既定ドメイン導出を実装する。
3. **NODATA 区別と CNAME 追跡**：
   - `NOERROR` かつ回答 0 件の応答を名前サーバ不在（`NoNameservers`）と混同せず正当な空結果（`NODATA`）として返し、CNAME 連鎖に対して有界ホップ（`MAX_CNAME_HOPS = 8`）で解決を完了する。
4. **並列および異常系テストの全面整備**：
   - モック UDP および TCP サーバ上で `single_request = false` の真の並列 A と AAAA クエリ、`rotate`、`use-vc` / `usevc`、`trust-ad`、圧縮ループ、254 バイト超過、ラベル内 `.`、偽 TXID パケット混入後の正規応答受信、CNAME 追跡、および `ndots` 展開を検証する。
5. **Lean 4 による名前復号停止性とメモリ上限の形式検証**：
   - `formal/DnsName.lean` を作成し、状態 `(offset, hops, decoded_len)` に基づく DNS 圧縮名前デコーダが任意の悪意あるバイト列に対して必ず `hops <= 64` かつ `decoded_len <= 254` で有限停止する定理を証明する。

## 実装しないこと

- 独自の DNSSEC 署名検証エンジン（`trust-ad` ビット伝播とローカルリゾルバ信頼の Go 準拠境界に留める）。
- 非標準のマルチキャスト DNS（mDNS）や独自拡張プロトコル。

## 不変条件

- I1: 任意の入力パケットに対して `read_name` が確保する復号ドメイン名長は 254 バイトを超えず、ポインタ循環時は最大 64 ジャンプ以内でエラー終了し、ルートラベルは `"."` を返す。
- I2: `exchange_udp` は `qr == false`、Question 不一致、または取引 ID 不一致の偽応答を受理せず、正規応答がタイムアウト内に届けば名前解決に成功する。
- I3: CSPRNG 失敗時に予測可能な取引 ID `0` で UDP クエリを送信せず、直ちにエラーを返す。
- I4: `trust-ad` 指定時はクエリヘッダの `AD` ビット（`0x0020`）が設定され、`NOERROR` 空応答と有界 CNAME 連鎖は `NoNameservers` として誤判定されない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 64 段圧縮ポインタで展開結果が 255 バイト以上になる応答およびラベル内に `.` を含む応答 | メモリ展開前にエラーとして拒否され `formal/DnsName.lean` で上限が証明される | I1 |
| 正規応答の直前に別の取引 ID または `qr = false` の偽 UDP パケットを送信 | 偽パケットを破棄して待機を継続し後続の正規応答を受理する | I2 |
| 乱数生成が失敗を返すテストモック下での `DnsResolver::query` | UDP 送信を行わず即座にエラーを返す | I3 |
| `options trust-ad` と `usevc` を持つ `resolv.conf` および CNAME のみから A へ解決される応答 | AD ビット付き TCP でクエリし CNAME 先のレコードを返却する | I4 |

## 受けいれ条件

- A1: `read_name` の 254 バイト上限、ラベル内 `.` 拒否、`"."` ルート返却、および不正圧縮拒否が単体テストで通る。
- A2: モック DNS サーバに対する並列 A と AAAA クエリ、TXID スプーフィング耐性、`trust-ad`、`usevc`、`rotate`、CNAME、および `ndots` の全結合テストが通る。
- A3: `lean formal/DnsName.lean` が `sorry` なしで通過する。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0011 I1: DNS名前展開が254バイト上限とドット禁止および循環拒否を守る`
  - `ADR 0011 I2: UDPリゾルバがQRとQuestion検証を行い不正IDパケットで妨害されない`
  - `ADR 0011 I3: 乱数取得失敗時に取引IDゼロで送信せずエラーを返す`
  - `ADR 0011 I4: trust_adとusevcおよびCNAMEとNODATAを正しく処理する`
  - `ADR 0011 A1: 圧縮境界とルートラベルの単体適合テストが通る`
  - `ADR 0011 A2: モックDNSサーバへの並列AとAAAAおよびrotateとndots結合テストが通る`
  - `ADR 0011 A3: Lean4のDnsNameモデルがsorryなしで検証される`

## トレードオフ

- 取引 ID 不一致時にタイムアウトまでソケット待機を続けることで正規応答救済と引き換えに遅延パケットの受信機会が増えるが、1 パケットによる容易なサービス不能化を防げる。
- `read_name` で 254 バイト超過とラベル内 `.` を即拒否する厳格化により非標準の異常ゾーン応答は失敗するが、Go 本体と同じ CVE 対策水準を確保できる。

## 参考文献

- [2026-12-08 セキュリティ監査記録](../audits/2026-12-08-security-audit.md)
- [2026-12-08 適合監査記録](../audits/2026-12-08-conformance-audit.md)
- [ADR 0007](0007-standard-library-and-independent-runtime.md)
