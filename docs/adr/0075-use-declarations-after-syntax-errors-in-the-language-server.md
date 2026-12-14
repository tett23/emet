# ADR 0075: 言語サーバーで、構文エラーより後ろの宣言もシンボルと名前の解決に使う

Status: accepted-pending

## 文脈

言語サーバーは、構文エラーのある文書では、最初の構文エラーより前の宣言だけを使う。
文書のシンボル（`textDocument/documentSymbol`）、意味のトークン（`textDocument/semanticTokens/full`）、名前の解決（hover、定義への移動、参照、改名の準備、補完）、型検査は、どれもこの先頭部分の `Module` から作る。
[ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) は、先頭部分の作り方を、二分探索から要素の表（`Module` の直下の子を先頭から並べた表）による組み立てに変えたが、使う範囲は「最初の構文エラーより前」のまま変えていない。

一方、peg-hs の文法は、構文エラーのある宣言を `SkipDecl` で読み飛ばし、後ろの宣言の構文木を残す（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
壊れた入力を言語サーバーに食わせる調査（[docs/research/2026-12-14-lsp-syntax-error-recovery.md](../research/2026-12-14-lsp-syntax-error-recovery.md)）では、変異より後ろの元の宣言のうち約 73% が、誤りを含まない宣言として構文木に残っていた。
しかし、変異より後ろの元のシンボルのうち、言語サーバーが返すシンボルに残ったのは 0.1% だった。
文法が回復した宣言を、言語サーバーが捨てている。

編集の途中の文書は、構文エラーを含むことが多い。
調査で、既存の宣言を消して 1 文字ずつ打ち直したところ、打鍵の約 64% で文書に構文エラーがあった。
その間、編集している宣言より後ろの宣言は、アウトラインからも、意味のトークンの色からも、補完の候補からも消える。

この ADR は、言語サーバーで、誤りを含まない最上位の宣言のすべてを、シンボル、意味のトークン、名前の解決に使う。
型検査の範囲と診断は変えない。

## 調査した事項

調べたのは emet `2e72fd9`（main）と、[ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) を実装した `feat/adr-0072-reuse-parses` の `556215a`、peg-hs `6643a4119444992d3e0ea0818041db06abeb0fe6` の libpeghs である。
数値は、調査の文書の変異の手順による。

### 先頭部分だけを使う経路

`src/lsp.rs` の `recover_parsed_prefix` は、文書の全体の解析に構文エラーがあると、先頭部分の `Module` と、その元のテキスト `prefix_source` を返す。
`cst::cst_to_module` は、構文エラーがあると `Module` を返さず、誤りを含まない `TopDecl` を診断のためにだけ変換して捨てる（`recovered_decls`）。
先頭部分を使う箇所は次のとおりである。

| 機能 | 使うもの | 構文エラーのある文書での振る舞い |
| --- | --- | --- |
| `documentSymbol` | `doc.prefix.module.decls` | 先頭部分の宣言だけを返す |
| `semanticTokens/full` | `prefix_source` の字句、`doc.prefix.module`、`doc.scope` | 先頭部分の行にだけトークンを返す |
| hover、定義、参照 | `doc.scope`（先頭部分から解決） | 後ろの宣言の名前は解決できない |
| 補完 | `recover_for_completion` | 要求のたびに、カーソルの行を切り詰めたテキストを解析し直す |
| 型検査と診断 | 先頭部分の `Module` | 先頭部分の宣言の型の誤りだけを出す |

### 回復の度合い

構文エラーのある変異（main で 2,569 個、`feat/adr-0072-reuse-parses` で 2,542 個）で、次のとおりだった。

| 指標 | main | `feat/adr-0072-reuse-parses` |
| --- | ---: | ---: |
| 変異より前の宣言のうち、シンボルに残ったもの | 99.3% | 93.8% |
| 変異より後ろの宣言のうち、シンボルに残ったもの | 0.1% | 0.0% |
| 意味のトークンが文書の最後の 3 行まで届いた変異 | 27.0% | 26.8% |

`feat/adr-0072-reuse-parses` の「前の宣言」が低いのは、構文木の全体が失敗する入力で先頭部分が空になるためである（[ADR 0074](0074-keep-syntax-recovery-from-failing-the-whole-module.md)）。

main の最初の 33 ファイル分の構文エラーのある変異 789 個から 300 個を選び、peg-hs の構文木を直接数えると、変異より後ろの元の宣言 1,274 個のうち 925 個（72.6%）が、誤りを含まない `TopDecl` として残っていた。
[ADR 0074](0074-keep-syntax-recovery-from-failing-the-whole-module.md) の試作の文法では 1,002 個（78.6%）だった。

### 補完の解析

`compute_completions` は、文書に構文エラーがあると `recover_for_completion` を呼ぶ。
`recover_for_completion` は、カーソルの行の `=` の後ろを `_` に置き換えた文書を解析し、失敗するとカーソルの行より前を `recover_parsed_prefix` で解析し直す。
peg-hs の呼び出しを数えると、構文エラーを入れた `tests/fixtures/lsp_bench_202.emet` の末尾での補完の要求 1 回あたりの解析は、main で 8 回、`feat/adr-0072-reuse-parses` で 1 回だった。
`feat/adr-0072-reuse-parses` の 1 回は、カーソルの行を直した文書か、カーソルの行より前の文書を、全体として解析するものなので、時間は文書の長さに比例する。
文書の全体の解析は 4 KB で約 200 ms かかる（[docs/research/2026-12-14-lsp-didchange-after-peg-hs.md](../research/2026-12-14-lsp-didchange-after-peg-hs.md)）ので、4 KB の `lsp_bench_202.emet` では、どちらの版でも構文エラーのある文書の補完は [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の補完の予算 `16` ms に届かない見込みである。
調査の変異の計測での補完の中央値（main で 15 ms、`feat/adr-0072-reuse-parses` で 10 ms）は、小さなファイルを多く含むコーパスの値であり、Mac の負荷が高い状態で測ったので、予算の判定には使っていない。

### 解析の手段との関係

[ADR 0071](0071-embed-the-parser-compiled-by-mimoid.md) は、mimoid でコンパイルしたパーサーを組み込み、解析を速くする。
この ADR の補完の変更は、解析を呼ばないようにするものなので、解析の手段によらず効く。
回復した `Module` は、どの手段の構文木からも同じ `cst_to_recovered_module` で作る。

## 実装すること

この ADR は [ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) の実装の後に入れる。
[ADR 0074](0074-keep-syntax-recovery-from-failing-the-whole-module.md) より前に入れてもよいが、その間は、構文木の全体が失敗した文書で `recovered` が空になり、シンボルが消える。

### 回復した `Module`

- `cst` に、構文エラーのある構文木から、誤りを含まない `TopDecl` だけを変換した `Module` を返す関数 `cst_to_recovered_module` を足す。変換の診断は今の `recovered_decls` と同じものを出す。構文エラーの無い構文木では `cst_to_module` と同じ `Module` を返す。
- `ParsedPrefix` に、文書の全体のテキストに対する回復した `Module` を `recovered` として持たせる。構文エラーの無い文書では `recovered` は `module` と同じである。
- `cst_to_module` の振る舞い（構文エラーがあると `Module` を返さない）は変えない。CLI の解析は変えない。

### 回復した `Module` を使う機能

- `documentSymbol` は `recovered` の宣言から作る。
- 文書のスコープ（`doc.scope`）は、文書の全体のテキストと `recovered` から解決する。hover、定義への移動、参照、改名の準備は、このスコープを使う。
- `semanticTokens/full` は、文書の全体の字句と `recovered` とそのスコープから作る。
- 補完は、構文エラーのある文書でも解析し直さず、`recovered` とそのスコープを使う。`recover_for_completion` を消す。

### 変えないもの

- 型検査は、今と同じく最初の構文エラーより前の宣言の `Module` に対して行い、その診断だけを出す。後ろの宣言を型検査すると、構文エラーで消えた宣言を参照する名前の誤りが連なって出るためである。
- hover の局所の型（`last_checked_artifacts`）は、今と同じく構文エラーの無い版でだけ出す。
- ワークスペースの解析に渡す重ね書き（overlay）は変えない（先頭部分のテキスト、先頭部分が空なら文書の全体）。

### 仕様書

- `docs/specifications.md` の言語サーバーの `parsedPrefix` の回復の記述を、回復した `Module` をシンボル、意味のトークン、名前の解決、補完に使う振る舞いに直す。

## 実装しないこと

- 構文エラーのある宣言の中の名前の解決はしない。誤りを含む `TopDecl` は `recovered` に入れない。
- 後ろの宣言の型検査と、その型の hover はしない。
- 文法の回復の改善は [ADR 0074](0074-keep-syntax-recovery-from-failing-the-whole-module.md) で行い、この ADR では行わない。

## 型とデータ構造

```rust
/// Result of syntax-error recovery for an editing buffer.
pub struct ParsedPrefix {
    /// The text of the declarations before the first syntax error (the whole text
    /// when there is none). Type checking reads this text and `module`.
    pub prefix_source: String,
    /// The declarations before the first syntax error.
    pub module: Module,
    /// Every top-level declaration without a syntax error, with spans in the whole text.
    pub recovered: Module,
    pub syntax_errors: DiagnosticBag,
}
```

## 不変条件

- I1: 構文エラーの無い文書では、`recovered` は `module` と等しく、`documentSymbol`、`semanticTokens/full`、hover、補完の応答はこの ADR の前と等しい。
- I2: 構文エラーのある文書で、`recovered` の宣言は、文書の全体の構文木の、誤りを含まない `TopDecl` と一対一に対応し、その順に並ぶ。
- I3: `documentSymbol` が返す名前は、`recovered` の宣言の名前と等しい。
- I4: 構文エラーのある文書の補完の要求は、構文解析の手段を呼ばない。
- I5: 構文エラーのある文書で出す型検査の診断は、この ADR の前と等しい。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空の文書 | `recovered` は空、シンボルは空 | I1 |
| 構文エラーの無い関数 1 本 | 応答がこの ADR の前と等しい | I1 |
| 1 本目に構文エラーがあり、後ろに関数 2 本 | シンボルは後ろの 2 本 | I2, I3 |
| 最後の宣言に構文エラーがある文書 | シンボルは前のすべて | I2, I3 |
| 構文エラーの宣言の後ろの関数を参照する hover | 後ろの関数の型の宣言を返す | I2 |
| 構文エラーのある文書の補完 | 後ろの関数の名前を候補に含み、解析を呼ばない | I4 |
| 構文エラーの後ろに型の誤りのある関数 | 型の誤りの診断は出ない（今と同じ） | I5 |
| 構文木の根が誤りの節になる文書（全体の失敗） | `recovered` は空、シンボルは空 | I2, I3 |

## 受けいれ条件

- A1: 調査の文書の「変異の手順」を同じ種で回したとき、構文エラーのある変異で、変異より後ろの元のシンボルのうち、同じ名前が変異の後のシンボルに残るものの割合が 70% 以上である（この ADR の前は 0.1%）。
- A2: `scripts/bench/lsp-budget.sh completion` と同じ操作を、構文エラーのある `tests/fixtures/lsp_bench_202.emet` の写しで行ったとき、補完の中央値が [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算 16 ms 以下である。

## テスト設計

- `tests/adr0075.rs` に、不変条件の表の入力ごとのテストを置く。名前は `adr0075_i2_i3_symbols_after_syntax_error` のように番号を入れる。
- I4 は、ホストのコールバック（[ADR 0063](0063-parse-sources-with-peg-hs.md)）に呼ばれた回数を数えるパーサーを登録し、補完の要求の前後で回数が変わらないことで確かめる。
- I5 は、構文エラーのある文書の型検査の診断を、この ADR の前の実装で採った記録と比べて確かめる。
- A1 は調査の文書の再現の手順で、A2 は `lsp-budget.sh` の写しで、手で確かめる。

## トレードオフ

型検査の範囲を先頭部分に残すので、後ろの宣言は名前の解決には使えても、型の誤りは出ない。
後ろの宣言を型検査すれば型の誤りも出せるが、構文エラーで消えた宣言を参照する箇所で、名前の誤りが連なって出る。
消えた宣言の名前を推測して誤りを抑える方法もあるが、誤りのある宣言から名前を確実に取る方法が無いので採らない。

シンボルと型検査で使う範囲が分かれるので、後ろの宣言の名前は hover で型の宣言を返すが、局所の型や推論した型は返さない。
編集の途中で一時的に型の情報が減るほうが、宣言そのものが消えるより利用者への害は小さいと判断した。

## 参考文献

- [docs/research/2026-12-14-lsp-syntax-error-recovery.md](../research/2026-12-14-lsp-syntax-error-recovery.md)
- [ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md)
- [ADR 0074](0074-keep-syntax-recovery-from-failing-the-whole-module.md)
- [ADR 0063](0063-parse-sources-with-peg-hs.md)
- [ADR 0030](0030-lsp-and-ci-performance-budgets.md)
- [ADR 0071](0071-embed-the-parser-compiled-by-mimoid.md)
- [docs/research/2026-12-14-lsp-didchange-after-peg-hs.md](../research/2026-12-14-lsp-didchange-after-peg-hs.md)
