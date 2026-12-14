# ADR 0074: 構文エラーからの回復が、モジュールの全体の失敗にならないようにする

Status: accepted-pending

## 文脈

`grammar/Emet.hpeg` は、構文エラーのある最上位の宣言を `SkipDecl` で読み飛ばし、次の宣言から解析を続ける（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
この回復が働けば、構文エラーは宣言ごとに閉じ込められ、ほかの宣言の構文木は残る。
しかし、回復の規則が読み飛ばせない入力が残ると、開始の規則 `Module` が失敗し、peg-hs は入力の全体を一つの誤りの節にする。
このとき、診断は文書の先頭 `1:1` に一つだけ出て、その文言は誤りの場所と関係のない期待の一覧（`1:1: expected '"', '(', '--', ...`）になる。

壊れた入力を言語サーバーに食わせる調査（[docs/research/2026-12-14-lsp-syntax-error-recovery.md](../research/2026-12-14-lsp-syntax-error-recovery.md)）で、構文エラーのある変異の約 6% がこの全体の失敗になった。
今の言語サーバーは、最上位の宣言の境界で先頭部分を二分探索して解析し直すので、全体の失敗でも誤りより前の宣言を拾う。
[ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) は、この二分探索をやめ、文書の全体の構文木から誤りより前の要素を取る。
そのため、[ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) を入れると、全体の失敗では文書のシンボルがすべて消える。

この ADR は、回復の規則が読み飛ばせない入力を無くし、`Module` が全体として失敗しないようにする。

## 調査した事項

調べたのは emet `2e72fd9` の `grammar/Emet.hpeg` と、peg-hs `6643a4119444992d3e0ea0818041db06abeb0fe6` の CLI（`peg-hs parse --interpret --format json`）と libpeghs である。

### 回復の規則

最上位の要素と、構文エラーの後に読み飛ばす規則は次のとおりである。

```
Module <- Seps? (Item (Seps Item)*)? Seps? Sp !.
Item <- TopDecl DeclEnd
      / BadDecl
DeclEnd <- Sp (&SepNl / &RBrace / !.)
         / ...
SkipDecl <- SkipItem*
SkipItem <- !(Sp SepNl) !(Sp RBrace) !(Sp !.) Sp (SkipGroup / StrLit / CharLit / SkipAny)
SkipGroup <- '(' SkipInner* (')' / !.)
           / '[' SkipInner* (']' / !.)
           / '{' SkipInner* ('}' / !.)
SkipInner <- SkipGroup / StrLit / CharLit / Comment / ![)\]}] .
SkipAny <- ![([{] .
Seps <- (Sp SepNl)+
```

`SkipItem` は `}` の前で止まる。
クラスの本体 `{ ... }` の中で読み飛ばすときに、本体の閉じ括弧を読まないためである。
`SkipGroup` は、開き括弧に対応する閉じ括弧か、入力の終わりで閉じる。
`SkipAny` は開き括弧を読まない。

### 全体の失敗が起きる入力

調査の文書で全体の失敗になった変異のうち 52 個（調査の文書の参考文献 [R1]）を読むと、原因は次の二つに分かれた。

- **最上位に残った `}`。** `import std::String::append}` のように宣言の後ろに `}` が付く、クラスの `where {` の `{` が消えて本体の `}` だけが残る、などの入力である。`DeclEnd` は `&RBrace` を宣言の終わりとして受け入れ、`SkipItem` は `}` の前で止まる。最上位には `}` を読む規則が無いので、`Module` の `Seps` も `Sp !.` も合わず、`Module` が失敗する。
- **対応しない閉じ括弧で終わる括弧。** `(int ({linear (-10) 10)))` の `{` のように、開き括弧の中に別の種類の閉じ括弧が来る入力である。この例では、宣言の式が `(int (` までを読み、`{` で `e01009_trailing` の誤りになり、`{` から `SkipDecl` で読み飛ばす。`SkipInner` は閉じ括弧を読まないので、`SkipGroup` は `)` で止まり、`}` も入力の終わりも来ないので失敗する。`SkipAny` は開き括弧を読まないので、`SkipItem` は `{` の前で止まり、`Module` が失敗する。

閉じていない文字列も、全体の失敗の入力に含まれていた（`"pub class ... where {` など）。
`BadStr` が行の終わりまでを一つの字句として読むので、行末の `{` が消え、本体の `}` が最上位に残る。
これは一つ目の原因に含まれる。

### 試作した規則

次の二つを変えた文法を、手元で試作した（コミットしていない）。

```
SkipGroup <- '(' SkipInner* (')' / &[\]}] / !.)
           / '[' SkipInner* (']' / &[)}] / !.)
           / '{' SkipInner* ('}' / &[)\]] / !.)
Seps <- (Sp (SepNl / StrayBrace))+
StrayBrace <- &RBrace (Never ^e01009) RBrace
```

`SkipGroup` は、対応しない閉じ括弧の前で閉じ、その閉じ括弧を外側に残す。
外側では、`)` と `]` を `SkipAny` が読み、`}` は最上位の `Seps` の `StrayBrace` が `e01009` の誤りとして読む。
`StrayBrace` を `Item` に置かず `Seps` に置いたのは、`DeclEnd` が `&RBrace` で宣言を終えた後、`}` が要素の区切りの位置に来るためである。

試作の文法で、次を確かめた。

| 確かめたこと | 今の文法 | 試作の文法 |
| --- | --- | --- |
| 全体の失敗になった 52 個の変異の構文木の根 | すべて誤りの節 | すべて `Module` |
| そのうち、構文エラーの一つが変異の行から 2 行以内にあるもの | 0 個 | 40 個 |
| 構文エラーのある変異 300 個で、変異より後ろの元の宣言 1,274 個のうち、誤りを含まない `TopDecl` として残ったもの | 925 個 | 1,002 個 |
| 調査のコーパス 115 ファイル（`stdlib/` の 64 ファイル、`examples/tests/` の 3 ファイル、`tests/fixtures/lsp_bench_202.emet`、`tests/fixtures/adr0063/sources` の 47 ファイル。構文エラーのあるファイル 4 つを含む） | — | 115 ファイルのすべてで、`--format json` の出力が今の文法とバイト単位で同じ |
| 括弧、引用符、キーワード、改行などを無作為に 1〜60 個並べた 150 個のソース（種 3） | 42 個の根が誤りの節 | すべての根が `Module` |

試作の文法では、同じ位置に同じラベルの誤りが二つ以上出ることがあった（`Paren` の `Err_N` が入力の終わりで繰り返し試される場合など）。
`DiagnosticBag::resolve` は同じ診断を一つにまとめるので、言語サーバーの診断は重ならない。

### 言語サーバーへの影響

調査の変異のうち全体の失敗になったもの（main で 144 個、[ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) を実装した `feat/adr-0072-reuse-parses` の `556215a` で 140 個）では、次のとおりだった。

| 指標 | main | `feat/adr-0072-reuse-parses` |
| --- | ---: | ---: |
| 誤りより前の宣言のうち、シンボルに残ったもの | 465 / 467 | 0 / 481 |
| 誤りより前の宣言の名前での hover が値を返したもの | 0 / 84 | 0 / 84 |
| 意味のトークンを一つでも返した変異 | 103 / 144 | 0 / 140 |

main で hover が効かないのは、hover が文書の全体の構文木の字句から名前を探し、根が誤りの節では入力の全体が一つの `TEXT` の字句になって、名前の字句が無いためである。

### 変換の側

`cst::cst_to_module` は、構文エラーがあるとき `Module` を捨て、誤りを含まない `TopDecl` だけを診断のために変換する（`recovered_decls`）。
`Module` の子に `RBrace` の字句が増えても、`convert_module` は構文エラーの無い入力にしか呼ばれず、`StrayBrace` は構文エラーのある入力にしか現れない。

## 実装すること

- `grammar/Emet.hpeg` の `SkipGroup` を、対応しない閉じ括弧の前でも閉じるようにする。閉じ括弧は読まない。
- `grammar/Emet.hpeg` の `Seps` に、最上位に残った `}` を `e01009` の誤りとして読む `StrayBrace` を足す。診断の文言は `syntax error`（`label_message` の既定）とする。
- 仕様書の構文エラーの回復の記述に、この二つの回復を足す。
- 文法の変更は `grammar/Emet.hpeg` だけで行う。[ADR 0071](0071-embed-the-parser-compiled-by-mimoid.md) のコンパイルしたパーサーは同じ文法から作るので、別の変更は要らない。

## 実装しないこと

- 閉じていない開き括弧が後ろの宣言を飲み込む振る舞い（`SkipGroup` が入力の終わりまで読む）は変えない。飲み込みを止めると、`SkipGroup` の閉じ方に字下げの判定が要り、この ADR の範囲を超える。
- 言語サーバーが構文エラーより後ろの宣言を使うようにする変更は、この ADR では行わない。
- 新しい診断のコードは足さない。

## 不変条件

- I1: 構文エラーの無いソースでは、変更の後の文法の `--format json` の出力（構文木と構文エラー）は、変更の前の文法の出力と等しい。
- I2: `syntax::validate_source_bytes` が受け入れる任意のソース（BOM が無く、正しい UTF-8 で、`\r` を含まないもの）で、構文木の根は誤りの節ではなく `Module` である。
- I3: 最上位に残った `}` ごとに、その `}` の位置から始まる `E01009` の診断が一つ出る。
- I4: 最上位の宣言の行の中で、開き括弧が別の種類の閉じ括弧で終わるか、宣言の後ろに `}` が残るとき、その後ろにある構文エラーを含まない最上位の宣言は、誤りを含まない `TopDecl` として構文木に残る。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空のソース | 根は `Module`、構文エラーなし | I1, I2 |
| `}` だけのソース | 根は `Module`、`1:1` の `E01009` が一つ | I2, I3 |
| `import std::List}` と、空行の後の関数 1 本（型の宣言と等式） | `}` の位置に `E01009`、三つの宣言が誤りを含まない `TopDecl` として残る | I2, I3, I4 |
| `f = {a 1)` と、空行の後の関数 1 本（型の宣言と等式） | 根は `Module`、後ろの二つは誤りを含まない `TopDecl` として残る | I2, I4 |
| `f = ({a 1)` と、空行の後の関数 1 本 | 根は `Module`。括弧の中の式が改行をまたいで読むので、後ろの型の宣言は `f` の誤りに含まれ、等式だけが残る | I2 |
| `f = (a` だけのソース（入力の終わりで閉じていない） | 根は `Module`（今と同じ） | I1, I2 |
| `}}}` を最上位に三つ並べたソース | 根は `Module`、`E01009` が三つ | I2, I3 |
| `tests/fixtures/adr0063/sources` の構文エラーの無いソース | 出力が変更の前と等しい | I1 |

## 受けいれ条件

- A1: 調査の文書の「変異の手順」（調査の文書の参考文献 [M1]）を同じ種で回したとき、構文エラーのある変異のうち、根が誤りの節になるものが 0 個である。

## テスト設計

- `tests/adr0074.rs` に、不変条件の表の入力ごとのテストを置く。名前は `adr0074_i2_i3_stray_brace_alone` のように番号を入れる。
- I1 は、`tests/fixtures/adr0063/sources` の構文エラーの無いソースのすべてで、変更の前の文法と後の文法の `--format json` の出力を比べるテストで確かめる。変更の前の文法は、テストの試料としてコミットした写しを使う。
- `Module` の子に `RBrace` の字句がある構文木を `cst::cst_to_module` に渡し、`E01014`（構文木の形の誤り）が出ないことを確かめるテストを置く。
- I2 は、`fuzz/fuzz_targets` に、任意のバイト列を UTF-8 として解析し、根が `Module` であることを確かめるターゲットを足して確かめる。libpeghs の無い環境では、このターゲットは何もしない。
- A1 は、調査の文書の再現の手順で、手で確かめる。

## トレードオフ

`SkipGroup` が対応しない閉じ括弧で閉じると、読み飛ばしの中の `{a ) b}` のように、閉じ括弧を打ち間違えた入力でも括弧の中が早く終わる。
そのため、外側の `}` が最上位に残り、`StrayBrace` の構文エラーが一つ増えることがある（外側が `)` か `]` なら、`SkipAny` が誤りを出さずに読むので増えない）。
全体の失敗で文書の全部を失うより、誤りが一つ増えるほうが利用者への害は小さいと判断した。

`}` を最上位で誤りとして読むと、本体の閉じ括弧を打ち間違えて余分に書いた `}` と、`{` が消えて残った `}` を区別せず、どちらも `E01009` にする。
ただし、最上位で `}` が正しく現れる構文は無いので、誤りとして読むことで失う解釈は無い。

## 参考文献

- [docs/research/2026-12-14-lsp-syntax-error-recovery.md](../research/2026-12-14-lsp-syntax-error-recovery.md)
- [ADR 0063](0063-parse-sources-with-peg-hs.md)
- [ADR 0071](0071-embed-the-parser-compiled-by-mimoid.md)
- [ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md)
- [peg-hs ADR 0021](https://github.com/tett23/peg-hs/blob/main/docs/adr/0021-error-recovery.md)（ラベル付きの失敗による回復）
