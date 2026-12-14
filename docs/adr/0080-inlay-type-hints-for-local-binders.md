# ADR 0080: 言語サーバーと IDE の問い合わせで、局所の束縛の型をインレイヒントとして返す

Status: accepted-pending

## 文脈

メンテナーは、2026-12-14 に、Aleph で Emet を書いている間、VS Code の rust-analyzer のように、推論した型をコードの中に出すことを求めた。
この型は文書のテキストではなく、エディタが字の間に描くだけのものである。
LSP では、これを `textDocument/inlayHint` の要求で返す（LSP 3.17）。

この型を作る場所について、メンテナーは同じ日に、Golem の自前の Emet ではなく tett23/emet で作ると決めた。
Golem の自前の Emet に先に作ると、Golem が自前の Emet を tett23/emet の埋め込みに替えた後に（Golem root ADR 0659、accepted-pending）、捨てることになるためである。
Golem の言語サーバーは、埋め込みが入った後に、emet の IDE の問い合わせを中継する。
Aleph の側の表示は、[tett23/aleph ADR 0277](https://github.com/tett23/aleph/blob/main/docs/adr/0277-show-definitions-in-symbol-hovers-and-emet-inlay-hints.md)（この ADR と同時に提案）で決める。

## 調査した事項

調べたのは、emet の [5019a22](https://github.com/tett23/emet/tree/5019a22d5ad8571e06d2fa1fa37dc2071aecd791)（main）である。

### 言語サーバーと IDE の問い合わせ

- `emet lsp` が振り分ける要求に `textDocument/inlayHint` は無い（[src/lsp.rs:802-861](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/lsp.rs#L802-L861)）。初期化の応答にも `inlayHintProvider` は無く、`positionEncoding` はつねに `utf-16` である（[src/lsp.rs:1319-1390](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/lsp.rs#L1319-L1390)）。リポジトリに `inlay` の語は無い（`git grep -i inlay`）。
- 埋め込みの C の入り口 `emet_ide_query_cbor`（[src/ffi.rs:688](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/ffi.rs#L688)）が呼ぶ `dispatch_ide_query` は、問い合わせの種類の名前で `hover`、`definition`、`code_actions` などを振り分ける（[src/ffi.rs:863-1029](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/ffi.rs#L863-L1029)）。範囲を取る `code_actions` は、始まりを `line` と `character`、終わりを `end_line` と `end_character` で受け（[src/ffi.rs:873-881](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/ffi.rs#L873-L881)、[src/ffi.rs:951-962](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/ffi.rs#L951-L962)）、`emet::embed::code_actions_at` は四つの位置の引数を取る（[src/embed.rs:1636-1645](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/embed.rs#L1636-L1645)）。

### 局所の型の記録

- 型の検査は、局所の束縛の型を、範囲から名前と型への表 `local_types` に残す（[src/typesys.rs:1083](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L1083)）。表は束縛の種類も、シグネチャの有無も持たない。
- パターンの変数の鍵は、入れ子のパターンでも変数ごとの範囲である（[src/typesys.rs:6267-6295](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L6267-L6295)）。`where` の束縛の鍵は、項目の全体の範囲（`cells line = String.split "\t" line` の全体）であり、シグネチャを書いた束縛ではシグネチャの項目と等式の項目の両方に鍵ができる（[src/typesys.rs:8843-8860](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L8843-L8860)、[src/typesys.rs:9012-9017](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L9012-L9017)）。
- 最上位の等式の引数と `where` の等式の引数は、どちらも同じ `bind_pattern` で記録され（[src/typesys.rs:8936](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L8936)、[src/typesys.rs:9046](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L9046)）、スコープでも同じ `BinderKind::FunParam` である（[src/scope.rs:1432-1441](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/scope.rs#L1432-L1441)）。インスタンスのメソッドの等式の引数も `local_types` に入る（[src/typesys.rs:8536-8566](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L8536-L8566)）。
- 型の文字列は `format_ty_for_hover` で作る（[src/typesys.rs:1088](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/typesys.rs#L1088)）。

### 型の記録が古くなる条件

- `didChange` は、同じ呼び出しの中で型を検査する（[src/lsp.rs:1038-1042](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/lsp.rs#L1038-L1042)）。ただし、検査したテキストと `local_types` は、構文エラーの無い版でだけ更新する（[src/lsp.rs:1056-1083](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/lsp.rs#L1056-L1083)）。
- ホバーは、今のテキストが検査したテキストと等しいときだけ局所の型を出す（[src/lsp.rs:2981-2990](https://github.com/tett23/emet/blob/5019a22d5ad8571e06d2fa1fa37dc2071aecd791/src/lsp.rs#L2981-L2990)）。したがって、構文エラーのある版では局所の型を出さない（仕様書の「`hover` の局所の型は、構文エラーの無い版でだけ返す」）。

## 実装すること

### ヒントを出す束縛

ヒントを出すかどうかは、構文木を歩いて決める。
`local_types` もスコープも、最上位の等式の引数と `where` の等式の引数を区別せず、シグネチャの有無も持たないためである。
出す束縛は次の三種類とし、ほかの束縛には出さない。

- シグネチャ（`WhereItem::Sig`）を持たない `where` の束縛の名前。一つの名前が複数の等式を持つときは、最初の等式の名前にだけ出す。
- シグネチャを持たない `where` の束縛の、等式の引数のパターンの変数。
- `case` の選択肢とハンドラのパターンの変数。

出さないものと理由は次のとおりである。

- 最上位の宣言の等式の引数。最上位の宣言はシグネチャを必ず持つので、型は読めば分かる。
- インスタンスのメソッドの等式の引数。型はクラスの宣言のシグネチャで決まる。
- シグネチャを持つ `where` の束縛の名前と、その等式の引数。シグネチャで型が分かる。
- `TypeParam` と `RefinementVar`。どちらも値の束縛ではない。

ラムダ式（[ADR 0079](0079-lambda-expressions.md)、accepted-pending）の引数にもヒントを出す。
ラムダ式はまだ無いので、[ADR 0079](0079-lambda-expressions.md) とこの ADR のうち後に実装するほうが、ラムダ式の引数のヒントとそのテストを足す。

### ヒントの形

- 位置は、パターンの変数では変数の範囲の終わり、`where` の束縛の名前では項目の先頭の名前の字句の終わりとする。
- 型は、パターンの変数では変数の範囲を、`where` の束縛では等式の項目の範囲を鍵にして `local_types` から引く。型が無い束縛にはヒントを出さない。
- ラベルは `:: ` に型の文字列をつないだものとする。`kind` は `Type`（1）、`paddingLeft` は `true` とする。
- ラベルが 40 字を超えるときは、40 字で切って `…` を付け、切る前のラベルを `tooltip` に入れる。切らないときは `tooltip` を付けない。字は Unicode のスカラー値で数える。
- 構文エラーのある版では、空の配列を返す。今のテキストが型を検査したテキストと等しくないときは、つねに空の配列を返し、古い検査の型を新しいテキストに当てない。ホバーと同じ条件である。

### 言語サーバー

- 初期化の応答に `inlayHintProvider: true` を足す。
- `textDocument/inlayHint` は、要求の範囲に位置が入るヒントだけを、位置の順に返す。範囲は始まりと終わりの位置を含む。位置は UTF-16 の単位で返す。

### IDE の問い合わせ

- `emet::embed` に `inlay_hints_at` を足し、言語サーバーと同じ関数でヒントを作る。引数は `code_actions_at` と同じく、ファイルの表、ファイル、範囲の始まりと終わりの行と字とする。
- `emet_ide_query_cbor` に問い合わせの種類 `inlay_hints` を足す。要求の範囲の欄は、`code_actions` と同じ `line`、`character`、`end_line`、`end_character` とする。応答は `{ line, character, label, tooltip? }` の配列とする。

### 文書

- 仕様書の `emet lsp` の表と、IDE の問い合わせの一覧に、インレイヒントを足す。

## 実装しないこと

- 引数の名前のヒント（呼び出しの引数の前に仮引数の名前を出すもの）と、連鎖した式の途中の型のヒント。要るときは別の ADR で決める。
- `textDocument/inlayHint/resolve`、ラベルの部品に位置を持たせること、`workspace/inlayHint/refresh` を送ること。
- ヒントを押して型の注釈を書き込む編集（`textEdits`）。
- `inlayHint` の応答時間を予算に加えること。ヒントは、記録済みの `local_types` を引き、構文木を一度歩くだけで、型を検査し直さない。重さは測って記録するが、予算は今の四つ（[ADR 0030](0030-lsp-and-ci-performance-budgets.md)）のままとする。
- Golem の言語サーバーでの中継。Golem の埋め込みの続きの ADR で決める。

## 型とデータ構造

```rust
// emet::embed
pub struct IdeInlayHint {
    pub position: IdePosition,    // 0 から数える行と、UTF-16 の単位の字
    pub label: String,            // ":: " と型。40 字を超えれば 40 字で切って "…"
    pub tooltip: Option<String>,  // 切ったときだけ、切る前のラベル
}

pub fn inlay_hints_at(
    files: &BTreeMap<String, String>,
    file: &str,
    start_line: usize,
    start_character: usize,
    end_line: usize,
    end_character: usize,
) -> Vec<IdeInlayHint>;
```

## 不変条件

- I1：切る前のラベル（切らないときは `label`、切ったときは `tooltip`）から `:: ` を除いた文字列は、同じ束縛の上のホバーが出す型の文字列と等しい。
- I2：最上位の宣言の等式の引数、インスタンスのメソッドの等式の引数、シグネチャを持つ `where` の束縛の名前と等式の引数、`TypeParam`、`RefinementVar` には、ヒントを出さない。
- I3：返すヒントの位置は、どれも出す束縛の名前の終わりの位置であり、要求の範囲（両端を含む）の中にある。一つの束縛に二つ以上のヒントを出さない。
- I4：構文エラーのある版、または今のテキストが型を検査したテキストと等しくない版では、空の配列を返す。
- I5：ラベルは 41 字を超えず、`tooltip` は切ったときだけ付き、そのときは切る前のラベルに等しい。
- I6：同じ文書と範囲に対して、言語サーバーの応答と IDE の問い合わせの応答は、同じ位置とラベルの列を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 引数の無い最上位の宣言だけの文書 | 空の配列 | I3 |
| `pairs text = ...`（最上位の等式の引数） | `text` にヒントを出さない | I2 |
| インスタンスのメソッドの等式の引数 | 出さない | I2 |
| `where { cells line = String.split "\t" line }` | `cells` と `line` にヒント | I1, I3 |
| シグネチャを書いた `where` の束縛 | 名前にも等式の引数にも出さない | I2 |
| 等式を二つ持つ `where` の関数 | 最初の等式の名前にだけ | I3 |
| `case xs of (y : _) -> y` | `y` にヒント | I1 |
| ハンドラのパターンの変数 | ヒント | I1 |
| 型の変数と篩の変数 | 出さない | I2 |
| 範囲がヒントの位置をちょうど始まりに含む | 返す | I3 |
| 範囲がヒントの位置の一字後から始まる | 返さない | I3 |
| 範囲がヒントの位置をちょうど終わりに含む | 返す | I3 |
| 範囲がヒントの位置の一字前で終わる | 返さない | I3 |
| 構文エラーを入れる `didChange` の後 | 空の配列 | I4 |
| ちょうど 40 字のラベル | そのまま、`tooltip` 無し | I5 |
| 41 字のラベル | 40 字と `…`、`tooltip` に全体 | I5 |
| 束縛の名前が非 ASCII の文字を含む | 位置は UTF-16 の単位 | I3 |
| 同じ文書を言語サーバーと IDE の問い合わせに渡す | 同じ列 | I6 |

## 受けいれ条件

- A1：`emet lsp` に接続した VS Code か Neovim で、`where` の束縛と `case` のパターンの変数の後に型が出る。構文エラーを入れると型が消え、直すと戻る。

## テスト設計

- I1〜I3、I5：`emet::embed::inlay_hints_at` に表の入力の文書を渡す単体のテストを書く。名前は `adr0080_i1_...` の形にする。I1 は、同じ位置の `hover_at` の応答の `` `名前 :: 型` `` から型の部分を取り出して比べる。
- I4：言語サーバーのテストで、構文エラーを入れる `didChange` の直後の `textDocument/inlayHint` が空であることを確かめる。`inlay_hints_at` にも構文エラーのある文書を渡し、空であることを確かめる。
- I6：言語サーバーのテストで、同じ文書の `textDocument/inlayHint` の応答と、`emet_ide_query_cbor` の `inlay_hints` の応答を比べる。
- 重さ：`scripts/bench/lsp-budget.sh` と同じ文書と回数で `inlayHint` の中央値を一度測り、`docs/benchmarks/` に記録する。
- A1：手で確かめる。
  1. `emet lsp` を言語サーバーにした Neovim で、`where` の束縛と `case` を持つ `.emet` を開き、束縛の後に `:: 型` が出るのを見る。
  2. 等式の途中の `=` を消して構文エラーにし、ヒントが消えるのを見る。`=` を戻し、ヒントが戻るのを見る。

## トレードオフ

- 最上位の等式の引数にヒントを出さないのは、シグネチャで型が分かり、出すと行が長くなるだけだからである。そのかわり、シグネチャが型の変数を持つとき、引数の具体的な型は見えない。
- ヒントを出すかを構文木で決めるので、`local_types` に記録の種類を足す方法より、型の検査に手を入れずに済む。そのかわり、構文木の形が変わると、ヒントの規則も直す必要がある。
- 構文エラーのある間は空を返すので、打っている間にヒントが消えることがある。表示を保つかどうかはクライアントが決める（Aleph は、編集した範囲の外のヒントをずらして保つ）。
- 40 字で切ると、長い型はホバーで見ることになる。

## 参考文献

- [Language Server Protocol Specification 3.17: Inlay Hint Request](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_inlayHint)
