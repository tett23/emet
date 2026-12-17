# ADR 0096: peg-hs を HEAD（5d4e8fc）へ更新し highlight 生成機能に追従する

Status: accepted-pending

## 文脈

指示者は、`emet` で使用する `tett23/peg-hs` の固定リビジョンを現在の上流 HEAD へ更新し、上流で追加された機能に追従するよう求めた。
現在の `emet` は [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5) で `5c9e7040092eca6a0a7844a957aa81eaf4e2c44d` を固定しているが、上流の `origin/main`（`5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24`）では `peg-hs highlight` コマンドおよび `%highlight` ディレクティブ（`tett23/peg-hs ADR 0124` / `ADR 0130` / `ADR 0143`）、純粋 CBOR ビルダー分離（`tett23/peg-hs ADR 0147`）、ならびに証明検査の nightly 分離（`tett23/peg-hs ADR 0148`）が取り込まれている。

本 ADR は、`peg-hs` の固定リビジョンを `5d4e8fc` へ引き上げるとともに、[grammar/Emet.hpeg](../../grammar/Emet.hpeg) へ `%highlight` 注釈を導入し、`peg-hs highlight` を用いて TextMate および tree-sitter のシンタックスハイライト定義を生成・維持する仕様を定める。

## 調査した事項

`tett23/peg-hs` の `5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24` をローカルでビルドして [grammar/Emet.hpeg](../../grammar/Emet.hpeg) に対して実行し、次の一次事実を確認した。

- 現在の [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [docs/specifications.md](../specifications.md) は `5c9e7040092eca6a0a7844a957aa81eaf4e2c44d` を参照している。
- 現行の [grammar/Emet.hpeg](../../grammar/Emet.hpeg) には `%highlight` ディレクティブが存在せず、`peg-hs highlight` をそのまま実行すると `"no rules to highlight"` で終了コード `1` となる。
- `peg-hs`（`packages/peg-grammar/src/Peg/Grammar/HighlightDefinition.hs:94-106`）が提供するカテゴリは `keyword`、`string`、`comment`、`number`、`constant`、`operator`、`punctuation`、`type`、`function`、`variable`、および `embed:<lang>` である。
- `HighlightTextMate.hs:125` は TextMate 変換時に正規表現が改行境界を越える可能性（`readsAcrossLine`）を検査するため、`Comment`（[grammar/Emet.hpeg](../../grammar/Emet.hpeg#L776)）、`StrChar`（[L846-L847](../../grammar/Emet.hpeg#L846-L847)）、および `CharChar`（[L851-L852](../../grammar/Emet.hpeg#L851-L852)）の否定文字クラスが `\r` を除外していないと `"match may read across a line boundary"` エラーになる。
- 一方、[src/cst.rs](../../src/cst.rs#L3547) はパース前に `\r\n` および `\r` を `\n` へ正規化してから `peg-hs` へ渡しているため、`![\r\n]` へ改行除外を揃えても正規化済みソースに対するパーサーおよび CST の振る舞いは変わらない。
- 実際に `Comment`、`StrChar`、`CharChar` を `![\r\n]` に揃えて `%highlight` を付与したコピーに対し `peg-hs highlight --format textmate`、`--format tree-sitter`、および `--format ranges` を実行したところ、いずれもエラーおよび警告なしで完了した。

## 実装すること

### 1. `peg-hs` 固定リビジョンの `5d4e8fc` への更新

- [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5) の `peg_hs_rev` を `5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24` へ更新する。
- [README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [docs/specifications.md](../specifications.md) の `peg-hs` リビジョン記載を `5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24`（短縮 `5d4e8fc`）へ更新する。
- [tests/adr0089.rs](../../tests/adr0089.rs) の固定リビジョン文字列検証が新リビジョンと整合するよう更新する。

### 2. `grammar/Emet.hpeg` への `%highlight` 注釈追加

[grammar/Emet.hpeg](../../grammar/Emet.hpeg) の `Comment`、`StrChar`、および `CharChar` を `![\r\n]` ベースへ揃え、以下の字句規則に `%highlight` 注釈を追加する。

- `comment`: `Comment`
- `string`: `StrLit`、`CharLit`、`SymQ`
- `number`: `Num`
- `keyword`: `Reserved`、`KwVia`
- `constant`: `SymId`、`Unit`
- `type`: `Upper`
- `operator`: `Arrow`、`FatArrow`、`Pow`、`Concat`、`EqEq`、`Neq`、`Le`、`Ge`、`AndAnd`、`OrOr`、`Plus`、`Minus`、`Star`、`Slash`、`Percent`、`Lt`、`Gt`、`Eq`、`Pipe`、`ColonEq`、`At`、`Question`、`Backslash`、`Dot`
- `punctuation`: `LParen`、`RParen`、`LBracket`、`RBracket`、`LBrace`、`RBrace`、`ColonColon`、`Colon`、`Comma`、`Semi`、`RowOpen`、`RowClose`

### 3. エディタ用ハイライト定義の生成と同期検査

- `scripts/gen-highlight.sh` を追加し、`PEG_HS` を用いて以下を生成する。
  - TextMate 文法: `editors/textmate/emet.tmLanguage.json`（`peg-hs highlight --format textmate --name emet -o editors/textmate/emet.tmLanguage.json grammar/Emet.hpeg`）
  - tree-sitter 文法・クエリ一式: `editors/tree-sitter-emet/`（`peg-hs highlight --format tree-sitter --name emet -o editors/tree-sitter-emet grammar/Emet.hpeg` により `grammar.js`、`src/scanner.c`、`queries/highlights.scm`、`queries/injections.scm`、`tree-sitter.json` を出力）
- 生成された `editors/textmate/emet.tmLanguage.json` および `editors/tree-sitter-emet/` をリポジトリへ配置し、[docs/specifications.md](../specifications.md) にエディタ用ハイライト定義の生成手順を記載する。

## 実装しないこと

- `tett23/mimoid` 側の固定リビジョンの同時変更。
- `tree-sitter generate` による `src/parser.c` の生成およびコミット（`peg-hs` が生成する `grammar.js`・`src/scanner.c`・`queries/` までを管理対象とする）。
- `src/lsp.rs` の LSP `semantic_tokens` 実装の `peg-hs` ハイライトへの置き換え（既存の型情報ベース LSP トークンを維持する）。

## 不変条件

- I1: [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh) と文書群が `5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24` を参照し、新 `libpeghs` および `peg-hs` CLI で既存の `adr0063`、`adr0068`、`adr0074`、および `adr0075` テストがすべて通過する。
- I2: `peg-hs highlight --format textmate` および `--format tree-sitter` が [grammar/Emet.hpeg](../../grammar/Emet.hpeg) をエラー・警告なしで変換でき、出力がリポジトリ内の `editors/textmate/emet.tmLanguage.json` および `editors/tree-sitter-emet/` と一致する。
- I3: `peg-hs highlight --format ranges` が Emet 標準ライブラリおよび代表的なソース（コメント・文字列・文字・数値・キーワード・シンボル・型名・演算子）に対して空でない妥当なバイト範囲列を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `scripts/setup-peg-hs.sh` の固定ハッシュ | `5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24` | I1 |
| `adr0063`・`adr0068`・`adr0074`・`adr0075` テスト群 | 既存の正常入力と回復入力がすべて通過する | I1 |
| `peg-hs highlight --format textmate` / `--format tree-sitter` | 終了コード `0`、リポジトリ内生成物とバイト一致 | I2 |
| `peg-hs highlight --format ranges --input stdlib/Function.emet` | 終了コード `0`、有効な `start end category` 行を出力する | I3 |

## 受けいれ条件

- A1: `5d4e8fc` の `peg-hs` を用いた全単体・統合テスト、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、および PR CI が通過する。
- A2: `tests/adr0096.rs` が生成済み TextMate・tree-sitter 定義と `peg-hs highlight` 出力の一致および `ranges` 出力を検証して通過する。

## テスト設計

- `tests/adr0096.rs` に以下の結合テストを追加する。
  - `adr0096_i1_setup_script_and_docs_pin_5d4e8fc`: `scripts/setup-peg-hs.sh`、`README.md`、`README.ja.md`、および `docs/specifications.md` が `5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24`（または `5d4e8fc`）を参照することを検証する。
  - `adr0096_i2_generated_highlight_definitions_match_peg_hs`: `peg-hs highlight --format textmate` および `--format tree-sitter` を一時ディレクトリへ実行し、`editors/textmate/emet.tmLanguage.json` と `editors/tree-sitter-emet/` の全ファイルが一致することを検証する。
  - `adr0096_i3_highlight_ranges_cover_emet_tokens`: コメント・文字列・数値・キーワード・シンボル・型コンストラクタを含む入力に対して `peg-hs highlight --format ranges` が期待カテゴリを返すことを検証する。

## トレードオフ

- `Comment`、`StrChar`、`CharChar` を `![\r\n]` に揃えることで `peg-hs` 側の警告や回避用二重ルールをなくし、`grammar/Emet.hpeg` を単一の信頼できる情報源として維持できる。
- `editors/` の生成物をリポジトリへコミットすることで、`peg-hs` CLI を持たない利用者も TextMate / tree-sitter 定義をそのまま利用できる。

## 参考文献

- [ADR 0089: peg-hs を上流の現在 HEAD（cd37a7c）へ更新する](0089-sync-peg-hs-head.md)
- `tett23/peg-hs` `docs/adr/0124-generate-highlighting-definitions.md`
- `tett23/peg-hs` `docs/adr/0130-limit-textmate-equivalence-to-supported-inputs.md`
- `tett23/peg-hs` `docs/adr/0143-extend-highlighting-for-self-hosted-grammar.md`
