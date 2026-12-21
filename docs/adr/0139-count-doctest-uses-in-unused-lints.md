# ADR 0139: ドキュメントテストの入力での参照を、未使用の `import` と非公開の宣言の判定に数える

Status: proposed

## 文脈

`emet lint` は、どの名前も参照されない `import` を `E07101` で、参照されない非公開の最上位の宣言を `E07103` で報告する（[ADR 0020](https://github.com/tett23/emet/blob/main/docs/adr/0020-scope-resolved-linter-and-package-analysis.md)）。
一方、`emet test` は、コメントの `-- >>>` と `:{`/`:}` の入力をドキュメントテストとして、そのファイルのモジュールの中で評価する（[ADR 0008](https://github.com/tett23/emet/blob/main/docs/adr/0008-integrated-testing-library-and-parallel-runner.md)）。
そのため、ドキュメントテストの入力は、ファイルの `import` と非公開の宣言を参照できる。

しかし、リンタはドキュメントテストの入力を読まない。
その結果、ドキュメントテストのためだけの `import` に `E07101` が出て、警告のとおりに消すとドキュメントテストが `E02102` で失敗する。
言語サーバーの `E07101` のクイックフィックスは `import` の行を消すので（`src/lsp.rs:5515-5528`）、同じ失敗をエディタの操作一つで起こす。
仕様（`docs/specifications.md` の 510 行）は、`E07101` を「対象モジュールからの非修飾参照または修飾参照が 1 件も解決されない場合にだけ報告する」と書き、ドキュメントテストの参照を数えるかを書いていない。
`E07103` の記述（同じく 512 行）も、ドキュメントテストの参照に触れていない。

この ADR は、ドキュメントテストの入力での参照を、`E07101` と `E07103` の判定で使ったものとして数えると決める。

## 調査した事項

調査は 2026-12-22 に、emet `e8d33d3` のビルド（`~/.local/bin/emet`）と `~/.local/bin/peg-hs` で行った。

`examples/tests/Append.emet`（[ADR 0046](https://github.com/tett23/emet/blob/main/docs/adr/0046-executable-examples.md) の見本）は、5 行目に `import std::String::{append}` を置き、7 行目のドキュメントテスト `-- >>> append "" "hello"` だけで `append` を使う。

| コマンド | 結果 |
| --- | --- |
| `emet lint examples/tests/Append.emet` | ``warning[E07101]: unused import `String` `` を `examples/tests/Append.emet:5:1` に報告、終了コード 0 |
| `emet lint examples/tests/Reverse.emet examples/tests/Double.emet` | 診断なし、終了コード 0 |
| `emet test examples/tests/Append.emet --seed 7 --no-history --format json` | `doctest/line_7` が `pass` |
| 5 行目の `import` を消したファイルへの同じ `emet test` | `doctest/line_6` が `pass` |

`Append.emet` では、`import` を消してもドキュメントテストが通った。
`append` という名前は、`import` がなくても解決される。
`import` があるときに、ドキュメントテストの `append` が `std::String` の `append` に解決されるのかは確かめていない（未確認）。

そこで、`Prelude` にない `std::String` の関数 `trim` で同じことを確かめた。

| ファイル | `emet test <ファイル> --seed 7 --no-history --format json` | `emet lint <ファイル>` |
| --- | --- | --- |
| `TrimDoc.emet`: `import std::String::{trim}` と `-- >>> trim "  a  "`、`-- "a"` | `doctest/line_3` が `pass` | ``warning[E07101]: unused import `String` ``（`TrimDoc.emet:1:1`） |
| `TrimNoImport.emet`: 上から `import` を除いたもの | `doctest/line_2` が `fail`、終了コード 1、実際の値は ``error[E02102]: unbound identifier `trim` `` | 診断なし、終了コード 0 |

したがって、ドキュメントテストのためだけの `import` に `E07101` が出て、その `import` を消すとドキュメントテストが失敗する。

非公開の宣言でも同じことが起きる。
`helper :: Int -> Int`、`helper n = n + 1` と、`-- >>> helper 1`、`-- 2` だけのファイルへの `emet lint` は、``warning[E07103]: unused private function `helper` `` を 1 行目に報告した。

コードでは、次のことを確かめた。

- `src/lint.rs:347-368` の `emit_scope_lints` は、`ScopeIndex::unused_imports()`（`src/scope.rs:632`）の各 `import` に `E07101` を出す。`ScopeIndex` は解析した `Module` の宣言から作られ、コメントを含まない。
- 同じ関数は、`src/lint.rs:384-407` で `E07103` を出す。引数 `extra_used`（`src/lint.rs:352`）は、パッケージの経路でほかのモジュールからの参照を渡すためのもので（`src/lint.rs:326-333`）、`E07103` の判定だけに使われ、`E07101` の判定には使われない。
- `emit_scope_lints` は、`emet lint` の単一ファイルの経路（`src/lint.rs:92`、`src/lint.rs:625`）、パッケージの経路（`src/lint.rs:326`）、言語サーバー（`src/lsp.rs:1130`）から呼ばれる。
- ドキュメントテストの入力は、`src/testing/doc.rs:101-117` の `extract_doctests_from_source` と `extract_doctests_from_cst` がコメントから取り出す。
- `emet test` は、前後の空白を除いた入力 `e` を `__emet_doctest_expr__ = (\ne\n)` という宣言にして解析し、解析できないときは 2 行目からを字下げした `__emet_doctest_expr__ = e` の形で解析し直す（`src/eval.rs:19734-19756`）。解析した宣言はモジュールの宣言に足してから評価する（`src/eval.rs:19760-19762`）。

## 実装すること

### 1. ドキュメントテストの参照を集める

`src/lint.rs` に、ファイルのソースと `Module` からドキュメントテストの参照を集める関数を加える。

1. `extract_doctests_from_cst`（構文木がないときは `extract_doctests_from_source`）で、ファイルのドキュメントテストの入力を取り出す。
2. 各入力 `e_i` を `__emet_doctest_expr_<i>__ = (\n<e_i>\n)` の宣言にし、全件を改行でつないだ 1 つのソースを作って `parse_module` を 1 回だけ呼ぶ。
3. 解析できたときは、その宣言をファイルの `Module` に足したモジュールでスコープを解決し、足した宣言の中からの参照を集める。
4. まとめた解析が失敗したときは、各入力を 1 件ずつ、`emet test` と同じ二つの形（括弧で囲む形、それで解析できなければ字下げした形）で解析し、解析できた入力の参照だけを集める。

解析できない入力は参照を足さず、診断も出さない。
入力の誤りは、今と同じく `emet test` が報告する。

### 2. 使ったものとして数える

`emit_scope_lints` は、集めた参照を、今の参照と同じく `E07101` と `E07103` の判定に数える。
足した `__emet_doctest_expr_<i>__` の宣言そのものと、その中の束縛には、`E07102` と `E07103` を出さない。
集めた参照は、`E07101` と `E07103` のほかの診断（型の誤り、`E03011`、`E03012` など）を足さない。

`emet lint` の単一ファイルの経路、パッケージの経路、言語サーバーの三つが、同じ関数を使う。
言語サーバーは、ドキュメントテストのコメントの文字列が前回と同じときは、前回集めた参照を使い回し、解析を呼ばない。

### 3. 仕様

`docs/specifications.md` の 510 行の `E07101` の記述に、ドキュメントテストの入力での参照も数えることと、この ADR へのリンクを足す。
512 行の `E07103` の記述にも同じことを足す。
`src/explain.rs` の `E07101` と `E07103` の説明（`src/explain.rs:726`、`src/explain.rs:740`）にも、ドキュメントテストの参照を数えることを一文足す。

## 実装しないこと

- ドキュメントテストの中に `import` を書く構文（Haskell の doctest の `>>> import` や `$setup` に当たるもの）。
- ドキュメントテストの入力の構文の誤りや型の誤りを `emet lint` で報告すること。
- `examples/tests/Append.emet` の書き換え。`append` は `import` がなくても解決されるので、この見本の `import` が要るかは、`import` があるときの名前の解決を確かめてから別に決める。
- `E07102`（未使用の仮引数）の判定の変更。ドキュメントテストの入力は、ファイルの関数の仮引数を参照できない。

## 不変条件

- I1: あるファイルの `import` が公開する名前を、ドキュメントテストの入力が一つでも参照し、その入力が解析できるとき、`emet lint` はその `import` に `E07101` を出さない。
- I2: ある非公開の最上位の宣言を、ドキュメントテストの入力が一つでも参照し、その入力が解析できるとき、`emet lint` はその宣言に `E07103` を出さない。
- I3: ドキュメントテストのないファイルの `emet lint` の診断は、この ADR の前と同じである。
- I4: ドキュメントテストの入力が解析できないとき、その入力は参照を足さず、`emet lint` の診断も足さない。
- I5: 言語サーバーの診断と `emet lint` の単一ファイルの診断は、同じファイルについて `E07101` と `E07103` が一致する。
- I6: ファイルの宣言からも、解析できるドキュメントテストの入力からも参照されない `import` には、`emet lint` はこの ADR の前と同じく `E07101` を出す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| ドキュメントテストが 0 件のファイル | 診断はこの ADR の前と同じ | I3 |
| `import std::String::{trim}` と、`trim` を使うドキュメントテストが 1 件 | `E07101` なし | I1, I5 |
| 同じ `import` と、`trim` を使わないドキュメントテストが 1 件 | `E07101` あり | I6 |
| 非公開の `helper` と、`helper` を使うドキュメントテストが 1 件 | `E07103` なし | I2, I5 |
| `import std::String::{trim}` と、解析できない入力 `-- >>> trim (` だけ | `E07101` あり、ほかの診断なし | I4, I6 |
| 解析できる入力と解析できない入力が 1 件ずつ、解析できる側が `trim` を使う | `E07101` なし | I1, I4 |

## 受けいれ条件

- A1: `emet lint` に `TrimDoc.emet`（調査の表のもの）を渡すと、`E07101` を出さない。
- A2: 言語サーバーで `TrimDoc.emet` を開いたとき、`E07101` の診断とクイックフィックスが出ない。
- A3: 言語サーバーの `didChange` の応答時間が `docs/budgets.md` の予算（中央値 16 ms 以下）を超えない。

## テスト設計

`I1` から `I4` と `I6` は `tests/adr0139.rs` の結合テストで、表の各入力を一時ファイルに書いて `CARGO_BIN_EXE_emet lint --format json` を動かし、診断のコードと位置を比べる。

- `ADR 0139 I1: ドキュメントテストだけで使う import に E07101 を出さない`
- `ADR 0139 I2: ドキュメントテストだけで使う非公開の宣言に E07103 を出さない`
- `ADR 0139 I3: ドキュメントテストのないファイルの診断は変わらない`
- `ADR 0139 I4: 解析できない入力は参照も診断も足さない`
- `ADR 0139 I6: どこからも参照されない import には今と同じく E07101 を出す`

`I5` と `A2` は `src/lsp.rs` の単体テストで、同じソースの `publishDiagnostics` の `E07101` と `E07103` を `emet lint` の結果と比べ、`codeAction` が `import` の行の削除を返さないことを確かめる。
名前は `ADR 0139 I5, A2: 言語サーバーと lint の E07101 と E07103 が一致する` とする。
`A1` は `adr0139_a1_trim_doc` で確かめる。
`A3` は、`docs/budgets.md` の `LSP didChange 応答時間` の行を Budget CI で測って確かめる。

## トレードオフ

参照を数える方法として、ドキュメントテストの入力をファイルのスコープで解決する案を選んだ。
これは、`emet test` がドキュメントテストを同じモジュールの中で評価する振る舞いと一致する。
代わりに、`emet lint` がドキュメントテストの入力を解析する分、ドキュメントテストのあるファイルでは解析の回数が 1 回増え、まとめた解析が失敗したときは入力の数に応じてさらに増える。

ほかに、ドキュメントテストのための `import` を `E07101` の対象から外す注釈を書かせる案がある。
しかし、仕様（`docs/specifications.md`）には診断を抑える注釈の記述がなく（`@allow`、`抑止`、`suppress` を検索して 0 件）、利用者が見本をコピーするたびに注釈も要る。
また、言語サーバーのクイックフィックスが通るテストを壊す問題は残る。

`E07101` を出し続け、文書で「ドキュメントテストだけで使う `import` は警告される」と書く案もある。
この案は実装が要らないが、警告に従うとテストが壊れるので、`--deny warnings` を使う利用者が見本を CI に通せない。

## 参考文献

- [ADR 0008: 本体統合の標準テストライブラリ、`emet test`、およびバイナリ実行履歴最適化](https://github.com/tett23/emet/blob/main/docs/adr/0008-integrated-testing-library-and-parallel-runner.md)
- [ADR 0020: スコープ解決とパッケージ横断検査を備えたリンタの完全化](https://github.com/tett23/emet/blob/main/docs/adr/0020-scope-resolved-linter-and-package-analysis.md)
- [ADR 0028: 空の取り込み構文 `import M ()` および `import "<path>" ()` の導入と解決および整形整合](https://github.com/tett23/emet/blob/main/docs/adr/0028-empty-import-syntax-and-semantics.md)
- [ADR 0046: 標準ライブラリの使い方を Emet のテストで示す](https://github.com/tett23/emet/blob/main/docs/adr/0046-executable-examples.md)
