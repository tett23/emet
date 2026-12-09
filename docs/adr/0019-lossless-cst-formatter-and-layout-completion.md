# ADR 0019: ロスレス CST フォーマッタの完全化と構造改行およびレイアウト整合

Status: superseded [{"part":"実装すること","by":["docs/adr/0028-empty-import-syntax-and-semantics.md"],"kind":"supplement","note":"空の取り込み import M () および import \"<path>\" () の空白整形を追加"}]

## 文脈

[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) の不変条件 I2 および [CLI 仕様提案](../research/cli-specification-proposal.md) は、`emet fmt` をロスレス具象構文木（CST: Concrete Syntax Tree）に基づくフォーマッタとして規定し、コメントや作者の改行を保持しながら `SepNl` と `Nl` に基づく 2 スペース字下げ、ブロックおよびガード周辺の構造改行、要求列の整列、ならびに冪等性を要求している。
しかし、現行の [src/fmt.rs](../../src/fmt.rs) は組み込みの簡易スキャナによる再字句解析と場当たり的な状態スタックだけで実装されており、構文木の境界や非 ASCII トークンおよびブロック改行の一部を取りこぼしている。
また、[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) により `peg-hs` rc8 が出力するロスレス `CstNode` への接続基盤が整ったため、[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) のフォーマッタ未実装部分と不具合を解消し、採択時に [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) への補足関係を記録する。

## 調査した事項

- [src/fmt.rs](../../src/fmt.rs#L102-L298) の `scan_fmt_tokens` は [src/syntax.rs](../../src/syntax.rs) と独立した簡易字句スキャナを持ち、未知の文字や非 ASCII 識別子および演算子に到達した [src/fmt.rs](../../src/fmt.rs#L293-L295) でトークンを生成せず 1 文字読み飛ばすため、文字が欠落する。
- [src/fmt.rs](../../src/fmt.rs#L755-L760) の `needs_space` は行頭が `import` のときだけ `::` の前後空白を抑制するため、式や型注釈に現れる `Foo::bar` や `std::List` に不要な空白を挿入して `Foo :: bar` へ崩す。
- [src/fmt.rs](../../src/fmt.rs#L544-L585) の `sort_effect_rows` は直前のトークンが `->`、`::`、または `=>` の `<` しか要求列と見なさないため、`type` 別名の右辺（`=` の直後）などに書かれた `<File, Console>` が整列されない。
- [src/fmt.rs](../../src/fmt.rs#L320-L542) の `format_normalized` は `tett23/golem` の `Golem.Emet.Fmt` が持つ `{` 直後および `}` 直前とガード `|` 直前での構造改行を行わず、`case_indent_stack` の解除条件も [src/fmt.rs](../../src/fmt.rs#L430-L442) で `::` の有無だけを見るため型シグネチャを持たない関数等式が続いた場合に字下げが戻る契機を誤る。
- [src/fmt.rs](../../src/fmt.rs#L39-L49) の `format_source` は入力側を `parse_module` で検証するものの、整形後の出力に対して正規化済みトークン列および AST（Abstract Syntax Tree、抽象構文木）の一致を検査せずそのままファイルへ書き戻している。

## 実装すること

1. **ロスレス CST および非欠落トークン表現への統一（[src/fmt.rs](../../src/fmt.rs)、[src/syntax.rs](../../src/syntax.rs)）**：
   - `scan_fmt_tokens` での読み飛ばしを廃し、すべてのコード文字、非 ASCII 識別子、`--` コメント、文字列、文字リテラル、および `:sym` や `:"text"` シンボルリテラルを元のバイト列のまま保持するロスレスな字句と空白のモデルへ置き換える。
   - [ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) の `peg-hs` rc8 経路から `CstNode` が得られた場合と内蔵パーサ経路の双方が同一の `SepNl` および `Nl` 判定とレイアウト規則を共有するようにし、[src/syntax.rs](../../src/syntax.rs) の `classify_newlines` と `fmt` 側の継続行判定が食い違わない構造にする。
   - `::` は前後が空白なしのモジュールまたは修飾子区切りとして文脈によらず緊密に整形し、`import` だけでなく `Expr::Qualified`、`TypeExpr::QualifiedCon`、および `visibility` 指定の修飾パスも正しく保つ。
2. **構造改行と字下げおよび効果行整列の完全化（`Golem.Emet.Fmt` 準拠）**：
   - ブロックの `{`（`where`、`of`、`with`、`class`、`instance`、`effect`）の直後、ブロックの `}` の直前、およびガードの `|` の直前に、意味を変えない正規改行（`ItemLine` または `ContLine`）を挿入する（空ブロック `{}` とレコード `{ x = 1 }` は除く）。
   - インデントは 2 スペース単位とし、項目行（`SepNl` 起点）をブロック基準段、継続行（`Nl` 起点およびガード）を一段深い段、閉じ波括弧を対応する開き括弧行の段へ揃える。
   - `case_indent_stack` は `::` の有無ではなくブロック終了および最上位宣言境界で正しく解除し、複数等式や型シグネチャなしの関数定義でも誤字下げを起こさない。
   - 効果行の整列（`sort_effect_rows`）は、`->`、`::`、`=>` の後に加えて `=` の後の型別名および効果付き型位置にも適用し、行内にコメントや改行が無い場合だけ具象効果の項目列を種類とパスの辞書順で整列する。
3. **整形後不変検査と Lean 4 形式検証（`formal/Fmt.lean`）**：
   - `format_source` が結果を返す前に、整形後文字列を `parse_module` で再解析し、コメントと空白を除く正規化トークン列および解析済み AST が入力と一致することを確認する自己検査を組み込む。
   - 自己検査に失敗した場合はファイルを書き換えずに診断エラー（終了コード 1）を返す。
   - `formal/Fmt.lean`（Lean 4 v4.7.0、`sorry` および `admit` ゼロ）を追加し、連続空行圧縮（`squeeze`）と 2 スペース字下げ計算と効果行整列の停止性および冪等性（`fmt (fmt x) = fmt x`）の抽象モデルを証明する。

## 実装しないこと

- 80 桁などの指定幅による式の自動折り返し（作者が書いた改行の意図を保持する）。
- 複数の空白設定やフォーマッタ設定ファイル（`.emetfmt.toml` 等）の導入。
- 構文エラーを含む破損ファイルの部分上書き整形（検査エラーのままファイル変更を拒否する）。

## 不変条件

- I1: 有効な任意 Emet ソース `x` に対し、`format_source` の出力 `y` は元の非空白コメント付きトークン、コメント文字列、文字リテラル、`Foo::bar` 修飾パス、および AST を欠落や意味変化なく保持する。
- I2: 有効な任意 Emet ソース `x` に対し、BOM 除去、CRLF から LF への正規化、行末空白除去、効果行整列、連続空行の 1 行圧縮、およびブロック構造改行を含む整形は厳密に冪等（`format_source(format_source(x)) == format_source(x)`）である。
- I3: 構文エラーを含む入力に対して `format_source` はエラーを返して元ファイルを一切変更せず、`emet fmt --check` は未整形検出時に標準出力へ書かずに終了コード `1` を返す。
- I4: `formal/Fmt.lean` の抽象フォーマッタモデルについて、連続空行圧縮、レイアウト計算、および整列関数の冪等性と停止性定理が `lean` で `sorry` なしに通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 式と型注釈の `Foo::bar` および非 ASCII コメントや識別子を含むコード | トークンが欠落せず `Foo::bar` の間に空白が入らず AST が一致する | I1 |
| 1 行の `where { a = 1 }`、ガード、BOM、CRLF、連続空行、および `type Eff = <File, Console>` | 構造改行、2 スペース字下げ、および `<Console, File>` 整列が行われ 2 回目と完全一致する | I1, I2 |
| 括弧閉じ忘れなどの構文エラーファイルへの `emet fmt` および未整形ファイルへの `emet fmt --check` | 元ファイルを壊さず終了コード `1` を返し `--check` 時は標準出力が空になる | I3 |
| 空リスト、1 項目、連続複数空行、および既整列行に対する `formal/Fmt.lean` の検証 | すべての境界で停止性と冪等性定理が通る | I4 |

## 受けいれ条件

- A1: `format_source` が文字読み飛ばし、非 `import` 行での `::` 分断、`type` 別名内の効果行未整列、および型シグネチャなし関数の後続字下げ崩れをすべて解消した回帰テストを通過する。
- A2: `Golem.Emet.Fmt` 準拠の `{`、`}`、およびガード `|` の構造改行、冪等性、および整形後の自己再解析ガードのテストを通過する。
- A3: `lean formal/Fmt.lean` が `sorry` および `admit` なしで通過し、[formal-verification-models.md](../research/formal-verification-models.md) が更新される。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0019 I1: 修飾子コロン二つと非ASCIIトークンとコメントとASTが整形後も完全保持される`
  - `ADR 0019 I2: 構造改行と型別名効果行整列と連続空行圧縮が2回適用で完全一致する`
  - `ADR 0019 I3: 構文エラー入力とcheckモードでファイル保全と終了コード1が守られる`
  - `ADR 0019 I4: Lean4のFmtモデルが圧縮と整列の停止性と冪等性をsorryなしで証明する`
  - `ADR 0019 A1: 既知のトークン欠落とコロン空白と字下げ崩れの回帰テストが通過する`
  - `ADR 0019 A2: 出力AST自己検証ガードとGolem互換レイアウト結合テストが通過する`
  - `ADR 0019 A3: formal_verification_models表とCIでのformal_Fmt検証が通過する`

## トレードオフ

- 出力側で `parse_module` とトークン比較の自己検証を毎回走らせるため整形コストはわずかに増えるが、フォーマッタの不具合によるユーザーコードのサイレント破壊を構造的に防げる。
- 外部 `peg-hs` `CstNode` と内蔵構文木の双方に対応するトークン抽象を挟む設計は直接の文字列結合より段階が増えるが、パーサの進化に対してレイアウト規則を二重管理せずに済む。

## 参考文献

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0018: peg-hs rc8 の CBOR 形式 CST と AST の復号および外部パーサ連携](0018-peg-hs-rc8-cbor-cst-ast-decoding.md)
- [cli-specification-proposal.md](../research/cli-specification-proposal.md)
- [golem-emet-specification.md](../research/golem-emet-specification.md)
- [formal-verification-models.md](../research/formal-verification-models.md)
