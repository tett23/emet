# ADR 0001: 言語核と構文および数値と評価モデルの確定

Status: superseded [{"part":"実装すること","by":["docs/adr/0009-sandbox-path-containment-and-recursion-bounds.md","docs/adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md","docs/adr/0028-empty-import-syntax-and-semantics.md"],"kind":"supplement","note":"パーサ再帰深度上限 MAX_SYNTAX_DEPTH、Lean 4 停止性検証、peg-hs rc8 CBOR 復号、および空の取り込み構文 import M () を追加"},{"part":"実装すること","by":["docs/adr/0031-complete-stdlib-and-unreserve-golem-types.md"],"kind":"replace","note":"Golem固有修飾語および組版IR型E01013除外の撤廃"},{"part":"実装しないこと","by":["docs/adr/0079-lambda-expressions.md"],"kind":"replace","note":"無名ラムダ式を実装しないことから外し、式のラムダを足す"},{"part":"実装すること 4 と実装しないこと","by":["docs/adr/0146-add-float-and-double-types.md"],"kind":"replace","note":"浮動小数点数を言語仕様から除く部分を置き換え、Float と Double を加える。Nat <: Int <: Rat の階層と正確さは変えない"}]

## 文脈

`emet` は、`tett23/golem` の内部で設計された純粋関数型言語 Emet を母体とし、`tett23/mimoid` で試作された拡張仕様を統合して独立した汎用プログラミング言語として実装するプロジェクトである。
実装に先立ち、字句規則、オフサイドルールに依存しない改行区切り構文、数値階層、評価戦略、末尾呼び出し最適化（TCO: Tail Call Optimization）、およびパーサ入力境界を言語核として確定する必要がある。

## 調査した事項

- `tett23/golem` の言語仕様（[golem-emet-specification.md](../research/golem-emet-specification.md)）では、1 ファイル 1 モジュール（`module` 宣言なし）、UTF-8（BOM なし）、LF 改行、`--` 一行コメント、小文字および `_` 始まり識別子と大文字始まり型コンストラクタの区別を採用している。
- 同仕様の構文ではオフサイドルールとセミコロンを持たず、括弧入れ子および継続トークンによる `SepNl` と `Nl` の判定を採用し、`if`、`let`、ラムダ式、およびループ構文（`for`, `while`）を非採用予約語として禁止する。
- 同仕様の数値型は浮動小数点数を持たず、`Nat <: Int <: Rat` の暗黙拡大階層（任意精度整数および有理数、分子分母の表現上限あり）を持つ。
- 同仕様の評価モデルは関数引数の左から右への正格評価（`&&` と `||` のみ短絡評価）、`where` 内 0 引数束縛の呼び出し単位遅延メモ化と自己循環検出、相互再帰を含む TCO 保証、ならびに Maranget アルゴリズムによるパターン網羅性検査と末尾 `otherwise` 必須ガードからなる。
- 構文解析の入力について、先行方針として `tett23/peg-hs`（rc7 リリース準備中、`tett23/peg-hs ADR 0105` にて `accepted-pending`）が出力する AST（Abstract Syntax Tree、抽象構文木）および CST（Concrete Syntax Tree、具象構文木）の JSON を用いることを決定している。
- `tett23/mimoid` の拡張案（[mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)）では、エフェクトの引数および戻り値で必須となる単位型 `Unit`（リテラルおよびパターン `()`）を追加している。
- 指示者の判断により、既定の正格評価に加えて、明示的に遅延評価したい箇所には `lazy` キーワードを付けて遅延評価（call-by-need）とする方針を追加した。

## 実装すること

1. **パーサフロントエンド境界**：`tett23/peg-hs` rc7 が出力する AST JSON を初期実装のフロントエンド入力として受理し、CST JSON を整形およびドキュメント抽出用入力として位置づける。
2. **字句およびレイアウト規則**：UTF-8（BOM なし）および LF のみを受理し、`--` 一行コメント、ASCII 英数字と `_` による識別子規則、単位型 `Unit`（`()`）、`Symbol` リテラル（`:name`、`: "text"`）、および `SepNl` と `Nl` による改行区切り規則を実装する。
3. **非採用予約語と Golem 固有要素の分離**：`as`, `if`, `then`, `else`, `for`, `while`, `let`（および `assume ... in` 以外の単独 `in`）を使用不可予約語として専用診断の対象とし、`lazy` は明示的遅延評価用の構文キーワードとして正式採用する。
また、`tett23/golem` 固有の公開種別語（`inline`, `block`, `filter`, `fn`）と組版 IR 型（`Inline.*`, `Block.*`, `Layout.Drawing`, `Host`）を言語核から除外する。
4. **数値階層と基本データ型**：浮動小数点数を言語仕様から除外し、`Nat <: Int <: Rat` の任意精度数値階層（共変位置を含む暗黙拡大、単項 `-`、演算子順位と非結合比較演算子の連鎖禁止）および `Bool`, `Unit`, `Char`, `String`（`List Char` と別型）, `Symbol`, `List a`, `Maybe a`, 2 要素以上タプル, `data`（レコード含む）, `type` を実装する。
5. **評価戦略、明示的 `lazy`、TCO、および網羅性検査**：関数引数の左から右への正格評価、`&&` と `||` の短絡評価、`where` の最後の等式末尾配置規則（引数パターン変数不可視）と 0 引数束縛の遅延メモ化、明示的に `lazy` キーワードを付けた対象の call-by-need 遅延評価（未参照時は評価せず、複数回参照時も初回のみ評価し、自己循環時は停止エラー）、相互再帰を含むスタック非増加の TCO 保証、ならびに Maranget 網羅性検査と末尾 `otherwise` 必須ガードを実装する。

## 実装しないこと

- 浮動小数点数型（`Float`, `Double`）および非決定的な数値丸め演算。
- 字下げに依存するオフサイドルール、ブロックコメント、無名ラムダ式、および `for` や `while` などのループ文。
- Haskell のようなすべての式に対する暗黙の全面遅延評価（遅延評価は `where` の 0 引数束縛と `lazy` キーワードを明示した対象に限る）。
- Golem 組版システム固有の IR 型および組み込み関数群。

## 不変条件

- I1: 任意の妥当な改行区切り構文入力に対し、インデント空白の増減（トークン種別と括弧入れ子および改行位置を保つ変形）前後で AST は同一になる。
- I2: 任意の関数等式の呼び出しにおいて、実引数の評価副作用（またはトレース順序）は既定で左から右の順になり、`where` 内の 0 引数束縛および `lazy` キーワード付きの遅延対象は未参照なら評価されず、複数回参照されても初回のみ評価され、自己循環時は停止エラーになる。
- I3: 相互再帰を含む末尾呼び出しのみの再帰計算は、呼び出し回数を増やしても非末尾呼び出し深さ上限に達せず定数フレームで実行される。
- I4: ガード列の末尾が `otherwise` でなく後続の無条件等式もない関数定義、およびパターン網羅性を欠く定義は、実行前に静的エラーとして拒否される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 同一トークン列で字下げ空白数だけを変えた 2 つのソース | 同一の AST と評価結果になる | I1 |
| `()`（単位型リテラルおよびパターン）を含む宣言 | `Unit` 型として受理される | I1 |
| BOM 先頭または CRLF 改行を含む入力ファイル | 読み込み段階で構文前のエラーとして拒否される | I1 |
| `where { loop = loop }` の 0 引数自己循環参照、または `lazy` 遅延対象の自己循環参照 | 即座に循環評価エラーになる | I2 |
| 参照されない `lazy` 遅延式または遅延引数（未参照時は失敗や高コストとなる式） | 評価されず不要な失敗やコストを発生させない | I2 |
| 100,000 回以上の相互末尾再帰呼び出し | スタックオーバーフローも深さ上限エラーも起こさず完了する | I3 |
| パターン網羅性を欠く `case` または `otherwise` を欠くガード | 静的検査で網羅性エラーまたはガードエラーになる | I4 |

## 受けいれ条件

- A1: `peg-hs` rc7 互換の AST JSON を入力として、基本型、レコード、`data`、`type`、`where`、`case`、三項演算子 `? :` の構文と静的検査が動作する。
- A2: `Nat <: Int <: Rat` の暗黙拡大および非結合比較演算子の連鎖拒否（`1 < x < 3` 拒否）を含む型検査が通る。
- A3: 非採用予約語（`if`, `let`, `for` 等）および不正位置の `where` を書いた入力に対し、専用エラーで拒否される。

## テスト設計

- 単体およびプロパティテストを以下の命名で実装する。
  - `ADR 0001 I1: 改行位置と括弧を保った字下げ変更で AST が一致する`
  - `ADR 0001 I2: where 0引数束縛と lazy 明示遅延評価が初回のみ評価され自己循環を検出する`
  - `ADR 0001 I3: 相互再帰の末尾呼び出しが深さ上限を増やさず完走する`
  - `ADR 0001 I4: パターン不足と otherwise 欠落ガードを静的に拒否する`
  - `ADR 0001 A1: AST JSON から基本構文と Unit とレコードを評価できる`
  - `ADR 0001 A2: Nat と Int と Rat の拡大と非結合比較禁止を検査する`
  - `ADR 0001 A3: 非採用予約語と不正位置 where を拒否する`

## トレードオフ

- `if` や無名ラムダ式を持たず三項演算子と `where` へ機能を絞ることで、構文と AST の構造が単純になり最適化および整形器の実装が容易になる一方、Haskell に慣れた利用者には記法の制約が生じる。
- `peg-hs` rc7 の AST JSON を先行入力に採用することで、独自パーサの二重開発を避けて早期に型検査器と評価器へ着手できる一方、`peg-hs` rc7 の JSON スキーマ確定への依存を持つ。

## 参考文献

- [golem-emet-specification.md](../research/golem-emet-specification.md)
- [mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)
- [language-specification-proposal.md](../research/language-specification-proposal.md)
