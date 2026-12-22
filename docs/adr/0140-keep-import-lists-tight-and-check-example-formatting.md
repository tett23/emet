# ADR 0140: 名前を選ぶ `import` の波括弧の内側に空白を入れず、見本の整形を CI で確かめる

Status: accepted

## 文脈

`emet fmt`（[ADR 0019](https://github.com/tett23/emet/blob/main/docs/adr/0019-lossless-cst-formatter-and-layout-completion.md)）は、ソースを損なわずに一つの形へ整える整形器である。
`emet fmt --check` は、整形で変わるファイルがあると終了コード 1 を返す。
しかし、[ADR 0046](https://github.com/tett23/emet/blob/main/docs/adr/0046-executable-examples.md) の見本のうち 2 つが、今の `emet fmt --check` を通らない。

違いは、名前を選ぶ `import`（`import M::{a, b}`）の波括弧の内側の空白だけである。
見本は `import std::String::{append}` と書き、整形器は `import std::String::{ append }` に変える。
整形器は、この波括弧をレコードの波括弧 `{ x = 1 }` と同じに扱い、内側に空白を入れている。

この ADR は、整形器の側が誤っていると判断し、名前を選ぶ `import` の波括弧の内側に空白を入れない形を正とする。
あわせて、`examples/tests/` の見本が `emet fmt --check` を通ることを CI で確かめる。

## 調査した事項

調査は 2026-12-22 に、emet `e8d33d3` のビルド（`~/.local/bin/emet`）と `~/.local/bin/peg-hs` で行った。

| コマンド | 結果 |
| --- | --- |
| `emet fmt --check examples/tests` | `would reformat examples/tests/Append.emet` と `would reformat examples/tests/Reverse.emet`、終了コード 1 |
| 2 つの写しに `emet fmt` をかけ、元と `diff` | `Append.emet` の 5 行目が `import std::String::{ append }` に、`Reverse.emet` の 5 行目が `import std::List::{ reverse }` に変わる。ほかの行は変わらない |

整形の規則を決めた ADR と仕様は、名前を選ぶ `import` の波括弧の空白を決めていない。

- [ADR 0019](https://github.com/tett23/emet/blob/main/docs/adr/0019-lossless-cst-formatter-and-layout-completion.md) の 26 行は、ブロックの `{` と `}` に構造の改行を入れ、空の `{}` とレコードの `{ x = 1 }` をその対象から除くと書く。名前を選ぶ `import` には触れていない。
- [ADR 0028](https://github.com/tett23/emet/blob/main/docs/adr/0028-empty-import-syntax-and-semantics.md) は、空の取り込み `import M ()` の空白だけを決める。
- `docs/specifications.md` の 502 行の `emet fmt` の記述も、修飾子 `::` と空の取り込みの空白、ブロックの構造の改行だけを挙げる。

一方、ADR、`.emet` ファイル、診断の例が名前を選ぶ `import` を書くときは、調べた範囲のどれも波括弧の内側に空白を入れていない。
`docs/adr/` の ADR の本文から `::{` から `}` までを抜き出すと 28 か所あり（Rust のコードの例を含む）、`{` の直後が空白のものは 0 か所だった。
例は `import M::{a, b}`（[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md)）、`import std::String::{map}`（[ADR 0036](0036-golem-stdlib-list-and-string-functions.md)）、`import dep::{runParser}`（[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)）である。
リポジトリの `.emet` ファイルでも、`::{` の直後が空白でないファイルは 37 個、空白のファイルは 0 個だった（`rg -c '::\{[^ }]' --glob '*.emet'` と `rg -c '::\{ ' --glob '*.emet'`）。
Golem（`tett23/golem` の `d28157602`）の `.emet` ファイルでも、`import` の `::{` の直後が空白でないファイルは 10 個、空白のファイルは 0 個だった。
これらの 47 ファイルの写しに今の `emet fmt` をかけると、emet の 37 ファイルのうち 36 ファイルと Golem の 10 ファイルすべてで、`import` の `::{` が `::{ ` に変わった。
残る 1 ファイル `tests/fixtures/adr0063/sources/da06dd6d0f7f84ff.emet` は、`E01009` で解析できない入力の見本であり、整形されなかった。
`src/explain.rs:562` と `src/explain.rs:576` の診断の例も `import package::helper::{a, b}` と `import package::a::{fa}` と書く。

整形器のコードでは、`needs_space`（`src/fmt.rs:1151`）の `src/fmt.rs:1228-1233` が、空の `{}` だけを詰め、ほかの波括弧の内側には空白を入れる。
注釈は「Record braces `{ x = 0 }` get spaces inside; empty `{}` stays tight.」であり、`import` の波括弧を区別していない。
レコードの式 `p = {x = 1}` を `emet fmt` にかけると `p = { x = 1 }` になり、この規則はレコードでは意図どおりに働く。

今の CI は、見本の整形を確かめていない。
`tests/adr0046.rs` は見本を `emet test` で動かすだけで、`emet fmt` を呼ばない。
`.github/workflows/ci.yml` が呼ぶ整形の検査は Rust の `cargo fmt --check`（`.github/workflows/ci.yml:46`）だけである。
[ADR 0046](0046-executable-examples.md) は、見本と一覧をテストの入力に分類している。

## 実装すること

### 1. 整形器

`src/fmt.rs` の `needs_space` で、`import` の宣言の中の `::{` に続く波括弧を、名前の一覧の波括弧として扱う。
名前の一覧の波括弧では、`{` の直後と `}` の直前に空白を入れない。
名前の間は、今と同じく `, ` で区切る。
`import` の宣言の外の波括弧（レコード、ブロック、空の `{}`）の扱いは変えない。

整形の結果は、今と同じく `parse_module` で読み直し、トークンの列と AST が入力と一致することを確かめる（[ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md) の I1）。

### 2. 見本の整形を確かめるテスト

`tests/adr0140.rs` に、`CARGO_BIN_EXE_emet fmt --check examples/tests` を動かし、終了コード 0 を確かめるテストを置く。
このテストは、`tests/adr0046.rs` と同じく、見本を変えた変更で CI のテストのジョブが動くことに頼る。
`examples/tests/` の見本のファイルは、整形器を直した後の `emet fmt` で変わらないので、書き換えない。

### 3. 仕様

`docs/specifications.md` の 502 行の `emet fmt` の記述に、名前を選ぶ `import M::{a, b}` の波括弧の内側に空白を入れないことと、この ADR へのリンクを足す。

## 実装しないこと

- 見本の側を `{ append }` の形に書き換えること。リポジトリと Golem の `.emet` ファイル、ADR、診断の例がすべて詰めた形なので、見本だけを整形器に合わせても、書き方の食い違いは残る。
- 見本に `emet lint --deny warnings` をかけるテスト。`Append.emet` には今 `E07101` が出るので、[ADR 0139](https://github.com/tett23/emet/blob/main/docs/adr/0139-count-doctest-uses-in-unused-lints.md) の実装の後に別に決める。
- レコードの型の中の `::` の空白。調査の途中で、`r :: { x :: Int } -> Int` を `emet fmt` にかけると `r :: { x::Int } -> Int` になることを見つけた。これが誤りかは、`::` を文脈によらず詰めると決めた [ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md) の 24 行との関係を調べてから別に決める。
- `stdlib/` と `tests/fixtures/` の `.emet` ファイルの整形を CI で確かめること。

## 不変条件

- I1: `import` の宣言の名前の一覧の波括弧について、`format_source` の出力では `{` の直後と `}` の直前に空白がない。
- I2: `import` の宣言の外の波括弧について、`format_source` の出力はこの ADR の前と同じである。
- I3: 名前を選ぶ `import` を含む任意の有効なソース `x` について、`format_source(format_source(x)) == format_source(x)` である（[ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md) の I2 と同じ性質を、名前の一覧の波括弧について確かめる）。
- I4: `examples/tests/` の各 `.emet` ファイルについて、`emet fmt --check` は終了コード 0 を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `import M::{a}` | `import M::{a}` のまま | I1, I3 |
| `import M::{ a }` | `import M::{a}` | I1, I3 |
| `import M::{a,b}` と `import M::{  a ,  b  }` | どちらも `import M::{a, b}` | I1, I3 |
| 名前を一つずつ改行した `import M::{\n  a,\n  b\n}` | トークンと AST が入力と一致し、2 回目の整形で変わらない | I3 |
| レコードの式 `{x = 1}` と空の `{}` | `{ x = 1 }` と `{}`（この ADR の前と同じ） | I2 |
| `examples/tests/Append.emet` と `examples/tests/Reverse.emet` | `emet fmt --check` が終了コード 0 | I4 |

## 受けいれ条件

- A1: `emet fmt --check examples/tests` が終了コード 0 を返す。
- A2: `examples/tests/` の写しの `Append.emet` の 5 行目を `import std::String::{ append }` に変えると、その写しへの `emet fmt --check` が終了コード 1 を返す。すなわち、見本を崩した変更では `ADR 0140 I4` のテストが失敗する。

## テスト設計

`I1` から `I3` は `src/fmt.rs` の単体テストで、表の各入力を `format_source` にかける。

- `ADR 0140 I1, I3: import の名前の一覧の波括弧を詰める`
- `ADR 0140 I2: レコードと空の波括弧の整形は変わらない`
- `ADR 0140 I3: 改行した名前の一覧の整形が冪等である`

`I4` と `A1` は `tests/adr0140.rs` の結合テスト `adr0140_i4_a1_examples_are_formatted` で確かめる。
`A2` は、そのテストの中で `examples/tests/` を一時ディレクトリに写し、`Append.emet` の 5 行目を `import std::String::{ append }` に変えた写しへの `emet fmt --check` が終了コード 1 を返すことで確かめる。
名前は `adr0140_a2_unformatted_example_fails` とする。

## トレードオフ

整形器を直すと、`import M::{ a }` と書いてきた利用者のファイルが `emet fmt --check` を通らなくなる。
しかし、調査した範囲（emet と Golem の `.emet` ファイル、ADR、診断の例）には、その形で書いたファイルが一つもなかった。
反対に、整形器を今のままにすると、調査の写しで確かめたとおり、emet の 36 ファイルと Golem の 10 ファイルの詰めた形が、整形のたびに `{ a }` の形へ書き換わる。

名前の一覧とレコードで波括弧の空白が違うことは、規則を一つ増やす。
それでも、名前の一覧はモジュールの経路 `std::String::` に続くので、詰めた形の方が経路と一続きに読める。
Rust の `rustfmt` も、`use a::{ b, c };` を `use a::{b, c};` に整える（手元の `rustfmt --emit stdout` で確かめた）。
そのため、同じ形の構文に慣れた読み手の予想とも一致する。

見本の整形を CI のワークフローの手順ではなく結合テストで確かめるのは、[ADR 0046](0046-executable-examples.md) の見本のテストと同じ場所にまとめ、見本を変えた変更で必ず動くようにするためである。

## 参考文献

- [ADR 0019: ロスレス CST フォーマッタの完全化と構造改行およびレイアウト整合](https://github.com/tett23/emet/blob/main/docs/adr/0019-lossless-cst-formatter-and-layout-completion.md)
- [ADR 0028: 空の取り込み構文 `import M ()` および `import "<path>" ()` の導入と解決および整形整合](https://github.com/tett23/emet/blob/main/docs/adr/0028-empty-import-syntax-and-semantics.md)
- [ADR 0046: 標準ライブラリの使い方を Emet のテストで示す](https://github.com/tett23/emet/blob/main/docs/adr/0046-executable-examples.md)
- [ADR 0139: ドキュメントテストの入力での参照を、未使用の `import` と非公開の宣言の判定に数える](https://github.com/tett23/emet/blob/main/docs/adr/0139-count-doctest-uses-in-unused-lints.md)（提案中）
