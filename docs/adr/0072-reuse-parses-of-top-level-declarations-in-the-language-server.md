# ADR 0072: 言語サーバーで、最上位の要素ごとに構文解析の結果を使い回す

Status: accepted-pending

## 文脈

[ADR 0063](0063-parse-sources-with-peg-hs.md) の第 2 段で、ソースの解析を peg-hs に切り替えた。
その後、言語サーバーの `didChange` の中央値は 0.73 ms から約 200 ms に延び、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算 16 ms を 12 倍ほど超えた。
調査（[docs/research/2026-12-14-lsp-didchange-after-peg-hs.md](../research/2026-12-14-lsp-didchange-after-peg-hs.md)）では、時間のほぼすべてが peg-hs の解析だった。
解析の時間は文書の長さに比例し、編集した場所によらず、言語サーバーは毎回文書の全体を解析し直している。

peg-hs の側の改善（[peg-hs ADR 0135](https://github.com/tett23/peg-hs/blob/main/docs/adr/0135-parse-without-the-ast-and-widen-the-allocation-area-in-libpeghs.md)）と、mimoid でコンパイルしたパーサー（[ADR 0071](0071-embed-the-parser-compiled-by-mimoid.md)）は、解析を速くする。
しかし、どちらも文書の全体を解析する限り、時間は文書の長さに比例して延びる。
一回の編集で変わるのは、ほとんどの場合、最上位の要素（宣言）の一つか二つである。
変わっていない要素の解析の結果を使い回せば、解析の時間は変わった要素の大きさで決まり、文書の長さによらなくなる。

この ADR は、言語サーバーの文書の更新で、最上位の要素ごとに解析の結果を使い回す。
解析の手段（libpeghs、外部 CLI、ホストのコールバック、[ADR 0071](0071-embed-the-parser-compiled-by-mimoid.md) のパーサー）によらず働く。

## 調査した事項

調べたのは `feat/adr-0063-stage2` の `07706e2` と、peg-hs `6643a4119444992d3e0ea0818041db06abeb0fe6` の libpeghs である。
計測は 2026-12-14 に Apple M1 Max、macOS 27.0 で行い、値は `scripts/bench/lsp-budget.sh` と同じ操作（ウォームアップ 3 回の後の 15 回の中央値）である。

### 文法の最上位の区切り

`grammar/Emet.hpeg` は、モジュールを最上位の要素の並びとして読む。

```
Module <- Seps? (Item (Seps Item)*)? Seps? Sp !.
Item <- TopDecl DeclEnd
      / BadDecl
Seps <- (Sp SepNl)+
```

構文エラーのある要素は、`SkipDecl` で次の `SepNl` か `}` か入力の終わりまで読み飛ばす。
ただし、`SkipGroup` は括弧の中を閉じ括弧か入力の終わりまで読むので、閉じていない括弧は後ろの要素を飲み込む。

### 解析の時間と文書の長さ

同じ形の関数を `n` 本並べた文書で、最終行の 1 文字を置き換えた `didChange` の中央値は次のとおりだった。

| 関数の本数 | バイト数 | 中央値（ms） |
| ---: | ---: | ---: |
| 5 | 212 | 6.1 |
| 25 | 1,052 | 54.4 |
| 50 | 2,102 | 100.0 |
| 100 | 4,202 | 229.1 |
| 200 | 8,402 | 430.0 |

1 KB あたり約 50 ms で、関数 1 本（2 行、約 42 バイト）あたり約 2 ms にあたる。

この表から、使い回しの後の `didChange` を見積もる。
範囲の解析は少なくとも三つの要素を読むので、この形の関数では約 6 ms である。
調査では、4 KB の文書の `didChange` の約 96% が peg-hs の解析だった。
残りの約 4%（約 8 ms）は、復号、`cst_to_module`、型検査など、文書の全体に比例する処理で、使い回しでは減らない。
合わせて約 14 ms で、予算 16 ms との差は小さい。
実際の宣言はこの表の関数より大きいことが多く、範囲の解析の時間は延びうる。

### 構文エラーのある文書

`recover_parsed_prefix`（`src/lsp.rs`）は、まず文書の全体を解析する。
構文エラーがあると、`top_level_decl_boundaries` の境界で文書の先頭部分を二分探索し、境界ごとに先頭部分を解析し直す。
そのため、構文エラーのある文書では、1 回の `didChange` で解析が何度も走る。
`tests/fixtures/lsp_bench_202.emet` の 102 行目を `fn050 x = fn049 x + )` にした文書では、`didChange` の中央値は 692.3 ms だった（構文エラーの無い同じ文書では 199.2 ms）。

### 構文木の位置

[ADR 0063](0063-parse-sources-with-peg-hs.md) の構文木の節と葉は、文書の先頭からのバイトの位置（`offset`）と行と列を持つ。
`cst_to_module` は、位置を `offset` とソースのテキストから計算し、peg-hs の行と列を使わない（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。

## 実装すること

### 前の版の要素の表

言語サーバーは、文書ごとに、前の版の解析の結果を「要素の表」として持つ。
要素の表は、`Module` の直下の子を、文書の先頭から順に並べたものである。
一つの項目は、`Item` の部分木か、`Seps` などの要素の間の葉の並びで、前の版のテキストでの開始と終了のバイトの位置を持つ。

### 変わった範囲

`didChange` の後の全文と前の版の全文を比べ、共通の先頭と共通の末尾を除いた範囲を「変わった範囲」とする。
言語サーバーは文書を増分で同期する（`textDocumentSync.change` が 2）が、変わった範囲は全文の比較から求め、`contentChanges` の範囲には頼らない。

### 解析し直す範囲

解析し直す範囲は、次のように決める。

1. 前の版の要素の表で、変わった範囲と重なるか接する `Item` を選ぶ。一つも無いときは、変わった範囲の直前の `Item` を選ぶ。
2. 選んだ `Item` の前に一つ、後ろに一つの `Item` を足す。前に足す `Item` は、字下げの変更で前の要素の続きになる行を拾う。後ろに足す `Item` を「錨」と呼ぶ。
3. 範囲の始まりを、最初の `Item` の始まりとする。範囲の終わりを、錨の終わりに変わった範囲の長さの差を足した位置とする。

範囲のテキストを、文書の全体と同じ手段と同じ規則（`Module`）で解析する。
文書の終わりを含む範囲には錨が無く、そのまま使う。

### 使い回してよいかの判定

範囲の解析の結果は、結果の最後の `Item` が錨と同じテキストを持ち、同じ種類の同じ形の部分木であるときだけ使う。
この判定は、閉じていない括弧が後ろの要素を飲み込む場合を拾う。
飲み込みが起きると、`SkipGroup` が範囲の終わりまで読むので、錨は独立した `Item` として現れない。

範囲の始まりの側には判定を置かない。
範囲の最初の `Item` は、変わった範囲と重ならず接しもしない要素（手順 2 で前に足したもの）なので、その始まりと、その前の改行は前の版と同じである。
`Item` は前の要素の状態を持ち越さない（トレードオフの節）ので、範囲の最初の `Item` は前の版と同じ位置から始まる。

最初の範囲の解析を 1 回目とする。
判定に失敗するたびに、範囲の前と後ろに一つずつ `Item` を足して解析し直す。
範囲の解析は 3 回までとし、3 回目も判定に失敗したら、文書の全体を 1 回解析する。
したがって、1 回の `didChange` の解析は 4 回以下である（確かめの経路の解析は数えない）。

### 構文木の組み立て

使い回す要素の部分木は、変わった範囲より後ろにあるものだけ、`offset` をずらす。
ずらす量は、変わった範囲の長さの差（後の版の長さから前の版の長さを引いたもの）である。
行と列はずらさない。
`cst_to_module` は位置を `offset` とソースのテキストから計算し、peg-hs の行と列を使わない（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
組み立てた構文木と、範囲の解析の構文エラー（位置をずらしたもの）と、使い回す要素の構文エラーを、今と同じく `cst_to_module` に渡す。

### 構文エラーのある文書

今の `recover_parsed_prefix` は、構文エラーがあると `cst_to_module` が `Module` を捨てるので、最上位の宣言の境界で文書の先頭部分を二分探索する。
そして、構文エラーの無い最長の先頭部分を解析し直し、その `Module` で型検査する。

この ADR は、二分探索と先頭部分の解析をやめ、要素の表から先頭部分を作る。
先頭部分は、構文エラーを含む最初の `Item` より前の要素だけで組み立てた構文木とする。
この構文木を、構文エラーを渡さずに `cst_to_module` に渡し、返った `Module` で型検査する。
構文エラーの診断は、今までどおり文書の全体の構文木と構文エラーから作る。
型検査する範囲は、今と同じく「最初の構文エラーより前の宣言」で、解析は走らない。

### libpeghs の形式

libpeghs の手段は、`peghs_parse` を [peg-hs ADR 0135](https://github.com/tett23/peg-hs/blob/main/docs/adr/0135-parse-without-the-ast-and-widen-the-allocation-area-in-libpeghs.md) の `PEGHS_CBOR_CST` で呼ぶ。
-1 が返ったとき（古い libpeghs）は、同じ入力を `PEGHS_CBOR` で呼び直し、以後その文法では `PEGHS_CBOR` を使う。
`cst::try_parse_module` は `ast` を読まないので、復号の側は変えない。

### 確かめの経路

環境変数 `EMET_LSP_REPARSE_CHECK=1` のとき、言語サーバーは使い回しの結果と、文書の全体の解析の結果を比べ、違えば標準エラーに両方の構文木の要約を書き、全体の解析の結果を使う。
この経路は試験とファジングで使い、利用者の既定にはしない。

## 実装しないこと

- CLI（`emet check`、`emet build` など）の解析は変えない。使い回しは言語サーバーの文書の更新だけで行う。
- 要素より細かい単位（式や `where` の中）の使い回しはしない。
- peg-hs に増分の解析の機能を求めない。範囲の解析は、今と同じ `peghs_parse` で行う。
- 型検査の使い回しはしない。型検査は、今までどおり組み立てた `Module` の全体に対して行う。
- 要素の表を、複数の版にわたって持たない。直前の版だけを持つ。

## 型とデータ構造

```rust
/// The parse of the previous version of a document, by top-level element.
struct ElementTable {
    text: String,
    elements: Vec<Element>,
}

struct Element {
    /// Byte range in `text`.
    range: std::ops::Range<usize>,
    kind: ElementKind,
    /// The subtree as decoded from peg-hs, with positions in `text`.
    cst: CstNode,
    /// Syntax errors inside `range`.
    errors: Vec<PegSyntaxError>,
}

enum ElementKind {
    /// An `Item` of `Module`.
    Item,
    /// Separators and trivia between items.
    Between,
}
```

## 不変条件

- `I1`: どの前の版と後の版の組でも、使い回しで得た構文木は、後の版の全体を解析した構文木と、種類、子の並び、葉のテキスト、`offset` が等しい。
- `I2`: どの前の版と後の版の組でも、使い回しで得た構文エラーの集合は、後の版の全体を解析した構文エラーの集合と、ラベルと `offset` が等しい。
- `I3`: どの前の版と後の版の組でも、使い回しの結果から作る診断は、後の版の全体の解析から作る診断と等しい。後の版に構文エラーが無いときは、`cst_to_module` が作る `Module` も等しい。
- `I3a`: 後の版に構文エラーがあるとき、型検査に渡す `Module` は、後の版の構文エラーを含む最初の `Item` の始まりで切った先頭部分のテキストを `parse_module` で解析した `Module` と等しい。
- `I4`: `EMET_LSP_REPARSE_CHECK` が設定されていないとき、1 回の `didChange` で解析を走らせる回数は、範囲の解析の 3 回と全体の解析の 1 回を合わせた 4 回以下である。構文エラーのある文書でも変わらない。
- `I5`: 錨の判定に失敗した範囲の結果は、構文木に入らない。

| 入力（前の版から後の版への編集） | 期待 | 不変条件 |
| --- | --- | --- |
| 空の文書に 1 文字を足す | 全体の解析と同じ | I1, I2, I3 |
| 最初の要素の中の 1 文字を変える | 錨を使って範囲を解析、全体の解析と同じ | I1, I2, I3, I4 |
| 最後の要素の中の 1 文字を変える（錨が無い） | 文書の終わりまで解析、全体の解析と同じ | I1, I3 |
| 要素の中に `(` を足し、閉じない | 錨の判定に失敗して範囲を広げ、最後は全体の解析と同じ | I1, I2, I4, I5 |
| 行の頭に空白を足し、前の要素の続きにする | 全体の解析と同じ | I1, I3 |
| 二つの要素をまたいで消す | 全体の解析と同じ | I1, I2, I3 |
| 構文エラーのある要素を直す | 構文エラーが消え、全体の解析と同じ | I2, I3 |
| 構文エラーの無い文書の中ほどの要素に構文エラーを入れる | 型検査はその要素より前だけ、解析は 4 回以下 | I2, I3, I3a, I4 |

## 受けいれ条件

- `A1`: `scripts/bench/lsp-budget.sh didChange` の中央値が、libpeghs の経路で 16 ms 以下になる。手元の Mac と CI の両方で測る。
- `A2`: `tests/fixtures/lsp_bench_202.emet` に構文エラーを一つ入れた文書で、`didChange` の中央値が 16 ms 以下になる。この計測のための入力を `tests/fixtures/` に足し、`lsp-budget.sh` から選べるようにする。

## テスト設計

- `tests/` に `ADR 0072 I1, I2, I3, I3a: ...` の性質テストを足す。`tests/fixtures/adr0063/` の記録のソースと `stdlib/` のソースを前の版とし、無作為な位置への挿入と削除（括弧、改行、行の頭の空白、`--`、文字列の引用符を含む）で後の版を作り、使い回しの結果と全体の解析の結果を比べる。
- 境界の表の各行を、`ADR 0072 I1: ...` などの名前の例のテストにする。
- `ADR 0072 I4, I5: ...` は、解析の手段を数える偽のホストのコールバックを登録し、解析の回数と、錨の判定に失敗した範囲が構文木に入らないことを確かめる。
- ファジングの対象に、前の版と編集の列から `EMET_LSP_REPARSE_CHECK=1` の経路を走らせる対象を足すかは、[ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) の対象の数の決まりとあわせて、実装のときに決める。
- A1 と A2 は `lsp-budget.sh` で測る。A1 か A2 を満たさないときは、時間の内訳を `sample` で測って `docs/benchmarks/` に記録し、文書の全体に比例する残りの処理（復号、`cst_to_module`）の使い回しを別の ADR で提案する。

## トレードオフ

範囲の解析は、前に一つ、後ろに一つの要素を足すので、1 回の編集で少なくとも三つの要素を解析する。
変わった要素だけを解析するより遅いが、字下げの変更と括弧の飲み込みを、文法の知識を言語サーバーに写さずに拾える。

錨の判定は、錨の部分木が同じであれば、その後ろの要素も同じに解析されると仮定している。
この仮定は、`Module` の `Item` が前の要素の状態を持ち越さない（規則に引数が無く、文脈は `SepNl` と括弧で閉じる）ことに拠る。
文法に、要素をまたいで状態を持ち越す構文を足すときは、この ADR を見直す。

peg-hs の言語サーバーは、自分の記法について同じ作りを [peg-hs ADR 0071](https://github.com/tett23/peg-hs/blob/main/docs/adr/0071-incremental-parsing-in-the-language-server.md) で決めている。
[peg-hs ADR 0071](https://github.com/tett23/peg-hs/blob/main/docs/adr/0071-incremental-parsing-in-the-language-server.md) は区切りを文字列の規則で決めるが、この ADR は前の版の構文木から決める。
Emet の文法では、括弧の中と字下げの続きの行が文字列の見た目からは区切れないためである。

## 参考文献

- [docs/research/2026-12-14-lsp-didchange-after-peg-hs.md](../research/2026-12-14-lsp-didchange-after-peg-hs.md)
- [peg-hs ADR 0071](https://github.com/tett23/peg-hs/blob/main/docs/adr/0071-incremental-parsing-in-the-language-server.md)
