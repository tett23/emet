# ADR 0018: `peg-hs` rc8 の CBOR 形式 CST と AST の復号および外部パーサ連携

Status: superseded [{"part":"実装すること","by":["docs/adr/0026-peg-hs-rc10-libpeghs-integration.md"],"kind":"supplement","note":"peg-hs rc10 の libpeghs C ABI 統合およびインプロセス解析経路を追加"},{"part":"外部 peg-hs CLI の標準出力の受信と CBOR 復号","by":["docs/adr/0056-read-peg-cbor-as-stream.md"],"kind":"replace"},{"part":"不変条件","by":["docs/adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md"],"kind":"replace","note":"I2 のうち peg-hs の構文解析の結果を深さ 257 以上で拒否する部分を置き換える"}]

## 文脈

[ADR 0001](0001-language-core-syntax-and-evaluation.md)、[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md)、および [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) は、`tett23/peg-hs` rc7 が出力する JSON 表現の CST（Concrete Syntax Tree、具象構文木）と AST（Abstract Syntax Tree、抽象構文木）を入力契約として設計され、[src/peg_json.rs](../../src/peg_json.rs) に JSON デコーダを実装した。
今回リリースされた `tett23/peg-hs` rc8（`tett23/peg-hs ADR 0107` および `tett23/peg-hs ADR 0108`）は、`peg-hs parse --format cbor` によって `{ cst, ast, errors }` と同等の木構造を末尾改行なしの単一 CBOR（RFC 8949）データ項目として出力できるようになった。
JSON テキストの構築と文字列パースを経由する代わりに、外部クレート依存ゼロの純粋 Rust CBOR デコーダを実装して `peg-hs` rc8 CLI の `--format cbor` 出力と接続することで、大規模ソースの受け渡し性能とパース安全性を向上させる（採択時に [ADR 0001](0001-language-core-syntax-and-evaluation.md) と [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) への補足関係を記録する）。

## 調査した事項

- `tett23/peg-hs` `v0.1.0-rc8` の `tett23/peg-hs ADR 0107`（`Peg.Runtime.Cbor`）を調査し、`peg-hs parse --format cbor` が以下の厳格な RFC 8949 サブセットのみを出力することを確認した。
  - 主の型 `0`（符号なし整数）と `1`（負の整数 `-1 - n`）、`3`（バイト長付きの有効な UTF-8 テキスト文字列）、`4`（長さを前に書く配列）、`5`（長さを前に書き UTF-8 テキスト文字列を鍵として JSON メンバ順を保持する写像）、および単純値 `20`（`0xf4`：`false`）、`21`（`0xf5`：`true`）、`22`（`0xf6`：`null`）のみを使用する。
  - すべての整数と長さ引数は RFC 8949 第 4.1 節（Preferred Serialization）に従う最短形式（`0..=23`、`24` 後続 1 バイト、`25` 後続 2 バイト、`26` 後続 4 バイト、`27` 後続 8 バイト）で符号化され、長さを後から決める形式（indefinite length）、タグ（主の型 `6`）、浮動小数点数（`0xf9`、`0xfa`、`0xfb`）、バイト列（主の型 `2`）、および `20` から `22` 以外の単純値は一切出力しない。
- `tett23/peg-hs ADR 0108` により、開始規則が成功した後に解釈不能な文字が残る入力では、`cst` の根は開始規則の `rule` ノードとなり最後の子として `ERROR` ノードを持ち、開始規則が全体として失敗したときのみ `cst` の根が `ERROR` ノードになる仕様を確認した。
- 現行の [src/peg_json.rs](../../src/peg_json.rs)（97〜240 行）は `parse_json` 結果を `decode_root` へ渡して `PegParseOutput`（`CstNode`、`AstValue`、`PegSyntaxError`）へ変換する構造になっており、RFC 8949 CBOR デコーダから同一の木構造型または `JsonValue` を返せば、`peg_ast_to_module` と [src/testing/doc.rs](../../src/testing/doc.rs) の `extract_doctests_from_cst` をそのまま再利用できることを確認した。

## 実装すること

1. **純粋 Rust RFC 8949 CBOR デコーダ（`src/cbor.rs`）**：
   - [Cargo.toml](../../Cargo.toml) の外部依存ゼロを維持したまま、RFC 8949 サブセット用の純粋 Rust デコーダ `parse_cbor(bytes: &[u8]) -> Result<JsonValue, CborError>` を実装する。
   - RFC 8949 第 4.1 節の最短形式規則を厳密に検査し、非最短の整数または長さ符号化（例：`23` 以下への追加情報 `24` の使用等）、不定長（追加情報 `31`）、タグ（主の型 `6`）、バイト列（主の型 `2`）、浮動小数点数、単純値 `20..=22` 以外の拡張単純値や予約値（追加情報 `28..=30`）、テキスト文字列内の不正 UTF-8、非文字列の写像鍵、途中切れ EOF、および単一データ項目後の未消費末尾バイトをすべて構造化エラーとして拒否する。
   - 整数については `u64` / `i64`（`tett23/peg-hs` が生成する `Int` の範囲）をオーバーフロー検査付きで復元し、再帰深度上限 `DEFAULT_MAX_CBOR_DEPTH = 256` を設けて深いネスト入力でのスタックオーバーフローを防ぐ。
2. **`peg-hs` rc8 CBOR デコーダおよびエラー処理（[src/peg_json.rs](../../src/peg_json.rs)、[src/explain.rs](../../src/explain.rs)）**：
   - `decode_peg_cbor(bytes: &[u8]) -> Result<PegParseOutput, DiagnosticBag>`（および先頭フォーマットまたは明示判定で振り分ける公開補助）を追加し、`decode_root` を共有して `CstNode`、`AstValue`、`PegSyntaxError`、および `peg_ast_to_module` による `Module` 構築へ接続する。
   - 無効な CBOR バイト列および `peg-hs` rc8 CBOR スキーマ違反に対応する専用診断コード `E01014`（1 原因 1 コード原則）を [src/explain.rs](../../src/explain.rs) へ 1 対 1 登録する。
   - `tett23/peg-hs ADR 0108` の `ERROR` 子ノード配置を含む部分エラー CST と `errors` 配列に対して、既存の `extract_doctests_from_cst` および位置変換 `PegRange::to_span` が破綻せず動作することを確認する。
3. **`peg-hs` rc8 CLI 外部起動連携（`--format cbor`）**：
   - 外部 `peg-hs` CLI を起動して `peg-hs parse --format cbor` でソースまたは文法ファイルを解析し、その標準出力バイト列を `decode_peg_cbor` で復号する連携関数および解決設定（`--peg-hs <PATH>`、環境変数 `PEG_HS`、および `PATH` 探索）を整備する（文法およびファイル不在や非ゼロ終了時の標準エラー伝播を含む）。
4. **Lean 4 による CBOR 最短符号化一意性と深度境界の形式検証（`formal/Cbor.lean`）**：
   - `formal/Cbor.lean`（Lean 4 v4.7.0、`sorry`/`admit` ゼロ）を追加し、RFC 8949 第 4.1 節の最短ヘッダ符号化および復号関数の往復一意性定理（非最短符号化を必ず拒否し、最短符号化のみ受理して元値を復元する性質）、ならびに深度上限 `256` におけるデコーダ有限停止性定理を証明する。

## 実装しないこと

- 外部 CBOR クレート（`ciborium`、`serde_cbor` 等）の [Cargo.toml](../../Cargo.toml) への追加。
- 既存の `decode_peg_json` の削除（既存の [tests/adr0001.rs](../../tests/adr0001.rs)、[tests/adr0003.rs](../../tests/adr0003.rs)、および [tests/adr0004.rs](../../tests/adr0004.rs) のテスト契約互換を維持し、段階移行完了後に整理する）。
- RFC 8949 タグ、浮動小数点数、不定長エンコーディング、または CBOR Sequences（RFC 8742）の受理。

## 不変条件

- I1: RFC 8949 第 4.1 節に適合する `tett23/peg-hs ADR 0107` サブセットの任意の CBOR バイト列に対し、`parse_cbor` と `decode_peg_cbor` は同じ内容の `--format json` を `decode_peg_json` で復号した結果と完全一致する `PegParseOutput`（`cst`、`ast`、`errors`）を返す。
- I2: 非最短整数符号化（例：`0x18 0x05`）、不定長項目、浮動小数点数、CBOR タグ、バイト列（主の型 `2`）、非文字列写像鍵、不正 UTF-8、未消費末尾バイト、および深度 `257` 以上の入れ子に対し、`parse_cbor` と `decode_peg_cbor` はパニックせず登録診断コード `E01014` 付きエラーで拒否する。
- I3: `tett23/peg-hs ADR 0108` 準拠の部分エラー CST（開始規則配下に `ERROR` 子を持つ構文木および `ast: null`）と正常木について、`decode_peg_cbor` および `extract_doctests_from_cst` が構造を損なわず復号する。
- I4: RFC 8949 最短ヘッダ往復一意性と深度上限 `256` 停止性の定理が `lean formal/Cbor.lean` によって `sorry` なしで証明され、`peg-hs` rc8 が利用可能な環境では実プロセスの `--format cbor` 出力と `--format json` 出力が `decode_peg_cbor` 経由で一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `0`, `23`, `24`, `255`, `256`, `65536`, `4294967296`, `-1`, `-1000`, `i64::MIN..=i64::MAX`, UTF-8 文字列, `{ cst, ast, errors }` | 正確に復号され、`decode_peg_json` 結果と完全一致する | I1 |
| 非最短表現（`0x18 0x17` や `0x38 0x00`）、不定長（`0x9f`）、タグ（`0xc1`）、浮動小数（`0xfb...`）、末尾 1 バイト余剰、深度 `257` | いずれもパニックせず `E01014` エラーとして拒否される | I2 |
| 開始規則配下に `ERROR` 子を持ち `ast` が `null` (`0xf6`) の CBOR | 構文木と `errors` を失わずに復号し、`doctest` 抽出も動作する | I3 |
| `peg-hs` rc8 CLI 模擬および実バイナリの `--format cbor` 出力と `formal/Cbor.lean` | `decode_peg_cbor` で完全一致し、`lean formal/Cbor.lean` が終了コード 0 で通る | I4 |

## 受けいれ条件

- A1: `src/cbor.rs` の RFC 8949 サブセットデコーダおよび `src/peg_json.rs` の `decode_peg_cbor` が実装され、最短表現、異常系、深度上限、および `E01014` の `explain` 1 対 1 整合テストが通る。
- A2: `peg-hs` rc8 の `{ cst, ast, errors }` CBOR と JSON の構造同値テスト、`tett23/peg-hs ADR 0108` の部分エラー CST テスト、および外部 `peg-hs` CLI `--format cbor` 連携テストが通る。
- A3: `lean formal/Cbor.lean` が `sorry` なしで通り、[formal-verification-models.md](../research/formal-verification-models.md) が更新される。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0018 I1: peg_hsのCBOR出力とJSON出力が同一のPegParseOutputへ復号される`
  - `ADR 0018 I2: 非最短符号化と不定長と浮動小数と末尾余剰と深度257をE01014で拒否する`
  - `ADR 0018 I3: ADR0108準拠の部分エラーCSTとnullのASTを含むCBORを正しく復号する`
  - `ADR 0018 I4: Lean4のCborモデルが最短符号化と深度境界をsorryなしで証明する`
  - `ADR 0018 A1: RFC8949境界ベクタとE01014のexplain1対1登録が通過する`
  - `ADR 0018 A2: 外部peg_hsのformat_cbor起動とASTからModule変換結合が通過する`
  - `ADR 0018 A3: 形式検証モデル対応表更新とpeg_hs_rc8互換検査が通過する`

## トレードオフ

- 既存 JSON デコード互換のために `JsonValue` を共通中間木または共通変換対象として維持するため CBOR 復号時に一時的な値の詰め替えが生じるが、既存の [decode_root](../../src/peg_json.rs) と `peg_ast_to_module` を二重実装せず安全に共用できる。
- RFC 8949 のうち `peg-hs ADR 0107` が定めた厳格サブセット以外（浮動小数点数や不定長やタグ）をすべてエラーとすることで汎用 CBOR パーサとしては制約されるが、パーサ攻撃面とコード量を最小に抑えられる。

## 参考文献

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](0005-diagnostic-principles-and-explain.md)
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0008: 本体統合の標準テストライブラリ、`emet test`、およびバイナリ実行履歴最適化](0008-integrated-testing-library-and-parallel-runner.md)
- [formal-verification-models.md](../research/formal-verification-models.md)
