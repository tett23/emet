# ADR 0042: コンパイラプラグマ構文の禁止と診断コード E01015 の定義

Status: accepted-pending

## 文脈

`emet` は [ADR 0001](0001-language-core-syntax-and-evaluation.md) で `--` から行末までの単一行コメントのみを採用してブロックコメントを廃止し、[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) でホスト向けメタデータ専用の宣言注釈 `@ident(...)`（言語の意味論、型検査、および評価挙動を変えない）を定めた。
一方で、Haskell の `{-# LANGUAGE ... #-}` や `{-# INLINE ... #-}`、あるいは `#pragma ...` のようなコンパイラプラグマ（ファイルや宣言単位で言語拡張、最適化規則、または検査挙動を切り替えるディレクティブ）を持たず禁止する規定は、[docs/specifications.md](../specifications.md) にまだ明記されていない。

さらに現行字句解析器 `lex`（[src/syntax.rs](../../src/syntax.rs) `731-1022` 行）は `{-# LANGUAGE GADTs #-}` のような入力を受けると `{`、`-`、`#` に対する `E01009`（`unexpected character`）、内部識別子列、および後続パーサの構文エラーを重ねて発生させてしまい、[ADR 0005](0005-diagnostic-principles-and-explain.md) が定める「一つの原因に一つのエラーコード」および「派生エラーで件数を水増ししない（もぐら叩き防止）」原則と噛み合わない。
本 ADR は、言語仕様としてのプラグマ全面禁止を明文化するとともに、字句解析器および `emet explain` に専用の単一診断コード `E01015` を導入する仕様を定める。

## 調査した事項

現行 `emet`（`b65b407`）の字句解析、エラーカタログ、仕様書、および既存テストを調べ、次の一次事実を確かめた。

- **字句解析器の現状（[src/syntax.rs](../../src/syntax.rs) `731-1022` 行）**：
  - `lex` は `--` 一行コメントの読み飛ばし（`753-760` 行）のあと、`{`（`979` 行）と `-`（`982` 行）を別々の記号トークンとして出力し、未定義文字 `#` に対して `1010-1018` 行で `E01009`（`unexpected character '#'`）を報告する。
  - そのため `{-# LANGUAGE Foo #-}` では `{`、`-`、`E01009`（先頭 `#`）、`LANGUAGE`、`Foo`、`E01009`（末尾 `#`）、`-`、`}` が生成され、1 件のプラグマ記述から複数件の診断が連鎖する。また `#pragma once` 等でも `#` に対する `E01009` と `pragma` の宣言解釈失敗が連鎖する。
- **診断コード体系と既存テスト（[src/explain.rs](../../src/explain.rs)、[docs/specifications.md](../specifications.md)）**：
  - [src/explain.rs](../../src/explain.rs)（`202-300` 行）には字句および構文カテゴリのコードとして `E01001` から `E01014` が登録されており、`E01015` は未使用である。
  - リポジトリ全体（`src/`、`tests/`、`stdlib/`）において `{-#` または `#pragma` を利用するコードおよびテストは `0` 件である。
  - [docs/specifications.md](../specifications.md)（`51-65` 行）には単一行コメントおよび予約語の規定はあるが、プラグマ構文を禁止する明文記述はまだない。

## 実装すること

### 1. 言語仕様および README へのプラグマ禁止明文化（[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)）

[docs/specifications.md](../specifications.md) の「文字コード、コメント、識別子、および予約語」節へ **プラグマの禁止** を追加し、`emet` が言語拡張切り替えやコンパイラ指示を行うプラグマ構文（`{-# ... #-}`、`#pragma` 等）を一切持たずコンパイル時エラーとして拒否することを明記する。
ホスト環境向けの宣言メタデータには意味論非干渉の宣言注釈 `@ident(...)`（[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md)）のみを用いることを対比として記し、[README.md](../../README.md) と [README.ja.md](../../README.ja.md) へも同期する。

### 2. 字句解析器におけるプラグマ検出と単一診断 `E01015`（[src/syntax.rs](../../src/syntax.rs)）

`lex`（`731-1022` 行）において、空白やコメント、リテラルの外で次のいずれかのプラグマ構文が現れた場合、断片トークンを一切生成せず単一の `E01015` エラーだけを報告して読み飛ばす。

1. **Haskell 形式プラグマ `{-# ... #-}`**：先頭 `{-#` から後方に終端 `#-}` が存在する場合は `#-}` の直後（`end + 3`）までを 1 つのプラグマ範囲として消費し、終端 `#-}` がファイル末尾まで存在しない（閉じ忘れの）場合は後続宣言を巻き込まないよう現在行の改行 `\n` の直前までを消費して `E01015` を 1 件記録する。なお、複数行にまたがる閉鎖済み `{-# ... #-}` を消費した場合も、終端位置までスキップしつつ `Span::from_source` により正確な開始行およびバイト範囲を記録し、`prev_was_ws_or_open = true` に戻して後続の宣言を独立に解析継続する。
2. **ディレクティブ形式 `#pragma`**：`#pragma` に続いて識別子継続文字（`is_ident_cont`）でない境界（空白、タブ、改行、`EOF`、`{`、`(` 等）が来る場合、現在行の改行 `\n` の直前までを消費して `E01015` を 1 件記録する。

なお、`--` 単一行コメント内、文字列および文字リテラル内（`"{-# ... #-}"`、`"#pragma"`）、シンボルリテラル内、単独の `#`（従来どおり `E01009`）、ならびに通常識別子や宣言注釈の `pragma` と `@pragma` は対象外とし既存挙動を維持する。

### 3. 診断カタログ `DiagnosticRegistry` への `E01015` 登録（[src/explain.rs](../../src/explain.rs)）

`BUILTIN_ENTRIES`（`202-300` 行付近）へ `E01015`（`title`: `"Disallowed compiler pragma directive"` 相当）を追加し、`emet explain E01015` および `emet_explain_cbor`（[ADR 0034](0034-c-abi-host-module-data-origin-and-explain.md)）から原因、解説（プラグマ禁止方針と `@ident` 注釈の案内）、および修復例を取得できるようにする。

## 実装しないこと

- 単語 `pragma` 自体の予約語化（識別子 `pragma` や注釈 `@pragma` を禁止しない）。
- ブロックコメント `{- ... -}` の導入（単一行コメント `--` のみを保つ）。
- `#!` シェバン行など新たなファイル先頭特殊構文の導入。

## 不変条件

- I1（プラグマ構文に対する単一 `E01015` 診断と連鎖抑止）：`{-# LANGUAGE Foo #-}`、複数行の `{-# OPTIONS_GHC ... #-}`、未閉鎖 `{-# BAR`、および `#pragma once` の各プラグマ記述に対し、そのプラグマ箇所から複数の `E01009` や構文派生エラーを連鎖させず、対応範囲スパンを持つ `E01015` をちょうど `1` 件だけ報告する。
- I2（非プラグマ、コメント、リテラル、および識別子との境界保持）：`-- {-# ... #-}` や `-- #pragma` のコメント、`"{-# ... #-}"` や `"#pragma"` の文字列、単独の `#`（`E01009`）、通常の識別子 `pragma`、および宣言注釈 `@pragma` は誤って `E01015` と判定されない。
- I3（後続宣言の独立エラー収集とツール群整合）：プラグマの後ろの行に有効な宣言または別の独立エラー（例：型不一致）がある場合は後続行を通常どおり解析および検査して報告し、また `emet fmt` はプラグマを含む不正ファイルを書き換えず `E01015` で失敗し、`emet explain E01015` は終了コード `0` で解説を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `{-# LANGUAGE GADTs #-}` に続く有効な関数定義 | `E01015` を 1 件だけ報告し、`E01009` を連鎖させない | I1, I3 |
| 複数行の `{-# INLINE f\n#-}`、閉じ忘れ `{-# OPEN`、および行頭 `#pragma inline` | それぞれ `E01015` を 1 件ずつ報告し、次行の独立エラーも落とさない | I1, I3 |
| コメント `-- {-# x #-}`、文字列 `"#pragma"`、識別子 `pragma = 1`、注釈 `@pragma("a")`、および単独 `#` | 最初の 4 つは `E01015` を出さず受理され、単独 `#` は従来どおり `E01009` のみを出す | I2 |
| プラグマを含むソースへの `emet fmt` 実行および `emet explain E01015` | `fmt` は整形せず `E01015` エラーで失敗し、`explain` は `E01015` の解説を出力する | I3 |

## 受けいれ条件

- A1：`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings`、および `cargo build --target wasm32-wasip1 --lib --locked` がすべて通過する。
- A2：先行作成する `tests/adr0042.rs` と `adr0001` から `adr0041` までの全ユニットおよび結合テスト、ならびに `validate-budgets.sh` がすべて通過する。
- A3：[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) にプラグマ禁止規定が同期し、`adr-guard` とリンク検査および精読を通過する。

## テスト設計

- 実装前に `tests/adr0042.rs` を先行作成し、初期の失敗（`E01015` の未発行および未登録による失敗）を確認してから実装する。
  - `adr0042_i1_pragma_forms_emit_single_e01015_without_cascade`（単一行、複数行、未閉鎖 `{-#`、および `#pragma` が `E01009` 連鎖なしで単一 `E01015` を返すことを検証）
  - `adr0042_i2_comments_strings_pragma_ident_annotations_and_bare_hash`（コメント、文字列、識別子 `pragma`、`@pragma` 注釈、および単独 `#` の `E01009` 境界を検証）
  - `adr0042_i3_following_decls_fmt_reject_and_explain_e01015`（プラグマ後続行の独立エラー収集、`emet fmt` 拒否、および `emet explain E01015` と C ABI `emet_explain_cbor` を検証）
  - `adr0042_a3_docs_specs_readme_and_adr0042_synced`（`docs/specifications.md`、`README.md`、`README.ja.md`、および本 ADR の整合を検証）

## トレードオフ

- `lex` 内の既存 `E01009` に任せるのではなく `E01015` として独立認識することで、複数トークンへの分解による「`unexpected character` と後続構文エラーの連鎖」を防いで診断の一意性を保てる一方、今後もし言語外のメタ情報を受けたい構文が必要になった場合でもコンパイラディレクティブ型のプラグマではなく宣言注釈 `@ident(...)`（[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md)）側を使う方針がより明確になる。

## 参考文献

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](0005-diagnostic-principles-and-explain.md)
- [ADR 0033: 汎用宣言注釈構文 `@name(...)`、公開シグネチャ構造、および取り込み一覧の IDE 問い合わせ拡張](0033-declaration-annotations-and-structured-ide-queries.md)
- [ADR 0034](0034-c-abi-host-module-data-origin-and-explain.md)
