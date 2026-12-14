# ADR 0063: ソースの構文解析を peg-hs に置き換える

Status: superseded-pending [{"part":"不変条件","by":["docs/adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md"],"kind":"replace","note":"I1、I2、I9 を置き換える"},{"part":"ファジング、CI、文書","by":["docs/adr/0070-fit-peg-hs-into-ci-and-fuzzing.md"],"kind":"replace","note":"musl、ファジング、wasm32-wasip1 の手順を置き換える"}]

## 文脈

Emet のコマンド、埋め込みライブラリ、C ABI、標準ライブラリの読み込み、整形器、LSP は、`.emet` のソースを [src/syntax.rs](../../src/syntax.rs) の手書きの字句解析器と構文解析器で解析している。
一方、`tett23/peg-hs` の出力を受け取る経路も [src/peg_json.rs](../../src/peg_json.rs) にある。
この経路は、[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) の CBOR 復号、[ADR 0026](0026-peg-hs-rc10-libpeghs-integration.md) の libpeghs、[ADR 0056](0056-read-peg-cbor-as-stream.md) の外部 CLI の逐次復号から成る。
しかし、どのコマンドもこの経路を使っていない。

指示者は、ソースの構文解析を peg-hs に置き換え、手書きの構文解析器を残さない方針を選んだ。
解析の速度の改善は、この ADR と別の ADR で扱う。
この ADR は、文法の置き場所、構文木から Emet の構文の型への変換、解析を実行する手段をターゲットごとに決める。
あわせて、手書きの構文解析器を消す手順、置き換えの前後で結果が変わらないことの確かめ方、性能予算との関係を決める。

この ADR では、語を次の意味で使う。

- 構文木: peg-hs が `%syntax` の種類の名前で返す CST（`CstNode`）。
- Emet の構文の型: `syntax.rs` の `Module` を根とする型。
- peg-hs の `ast`: peg-hs の出力の `ast` の項目。Emet の構文の型とは別物である。
- 解析の手段: 構文木を得る方法。後で定める三つがある。

## 調査した事項

### Emet の解析の入口

[src/syntax.rs](../../src/syntax.rs) は 4928 行ある。
`parse_module`（609 行）と `parse_module_recover` が入口で、`lex`（731 行）と `Parser`（1871 行）を使う。
同じファイルは、整形器と LSP が使う字句の走査 `scan_lossless_tokens`（1633 行）も持つ。
さらに、Emet の構文の型（`Module` は 128 行）、`validate_source_bytes`（563 行）、`check_literal`（4897 行）も持つ。

入口を呼ぶ箇所は、`9ce2f9a` で `rg -n parse_module src` を実行して確かめた。
`module.rs`、`embed.rs`、`ffi.rs`、`stdlib.rs`、`eval.rs`、`fmt.rs`、`lsp.rs`、`lint.rs`、`repl.rs`、`compiler`、`testing/emet_bridge.rs`、`packed/builtins/text.rs` が呼ぶ。
どれも、エンジンを受け取らない自由関数 `parse_module(file, source, bag)` か `parse_module_recover` を呼ぶ。

標準ライブラリは、`parsed_stdlib_modules`（[src/stdlib.rs](../../src/stdlib.rs) 5192 行）が `OnceLock` でプロセスに一度だけ解析し、保持する。
解析に失敗したモジュールは、診断を捨てて表に入れない（5199〜5203 行）。
埋め込みの標準ライブラリは 70 ファイルある（`find stdlib -name '*.emet' | wc -l`）。

構文の診断として、`syntax.rs` は `E01001`、`E01002`、`E01003`、`E01004`、`E01006`、`E01007`、`E01008`、`E01009`、`E01010`、`E01011`、`E01015`、`E02101` を出す。
このうち `E01009` を出す箇所が 67 か所で最も多い（`rg -o '"E0[0-9]{4}"' src/syntax.rs | sort | uniq -c` で数えた）。

### peg-hs の経路の現状

[src/peg_json.rs](../../src/peg_json.rs) には次の関数と型がある。

- `decode_peg_cbor`（1018 行）: `{ cst, ast, errors }` の CBOR をスライスから復号する。
- `run_peg_hs_parse_cbor`（1478 行）: 外部の `peg-hs parse --format cbor` を起動し、標準出力を逐次復号する（[ADR 0056](0056-read-peg-cbor-as-stream.md)）。
- `LibPegHs`（225 行）: libpeghs を読み込み、文法を一度だけ読んで繰り返し解析する（[ADR 0026](0026-peg-hs-rc10-libpeghs-integration.md)）。
- `peg_ast_to_module`（1696 行）: peg-hs rc7 の形の `ast` の JSON 値から `Module` を作る。

`src` の中で `peg_json.rs` の外から `run_peg_hs_parse_cbor`、`LibPegHs`、`peg_ast_to_module` を呼ぶ箇所は無い（`git grep` で確かめた）。
構文木の位置は、0 から数える UTF-8 のバイトの位置 `offset` を持つ（`PegPos`、24〜30 行）。

[仕様書](../specifications.md)（50 行）によると、libpeghs は二通りで使える。
既定の Unix の musl でないビルドは、`dlopen` で実行時に読み込む。
機能 `peghs` を有効にしたビルドは、libpeghs に直接リンクする。
musl と wasm32 のビルドでは、`LibPegHs::open` が `E01014` を返す。
libpeghs に文法を渡す今の経路は、文法のファイルを読み、`%import` を同じディレクトリから集める（`peg_json.rs` 1296〜1345 行）。

### CI と性能予算

[CI](../../.github/workflows/ci.yml) には GHC と peg-hs を用意する手順が無い。

CI は、静的リンクの musl の実行ファイルを作るジョブと、`wasm32-wasip1` の静的ライブラリを作るジョブを持つ（[ADR 0037](0037-wasm32-wasip1-staticlib-support.md)、[ADR 0059](0059-split-wasi-integration-checks.md)）。

[docs/budgets.md](../budgets.md) は、LSP の四つの要求の応答時間の中央値を 16 ms 以下、プルリクエストの CI の所要時間の第 95 百分位を 300 秒以下と定める（[ADR 0030](0030-lsp-and-ci-performance-budgets.md)）。

ファジングの `syntax_fmt`（`fuzz/fuzz_targets/syntax_fmt.rs` 10〜25 行）は、`validate_source_bytes`、`parse_module`、`check_literal`、`parse_numeric_literal`、`format_source` を呼び、整形の冪等性を確かめる（[ADR 0029](0029-untrusted-input-fuzzing-and-ci.md)）。

### peg-hs の解析で得られるもの

[ADR 0062](0062-sync-peg-hs-and-mimoid-head.md) が固定した peg-hs `6643a41` をビルドし、`peg-hs parse --help` の文面を確かめた。
文面によると、peg-hs の `ast` は文法から計算され、型注釈もアクションも無い規則の値だけが入る。
`--interpret` のインタープリターはアクションを実行しない。
インタープリターは、述語が読む規則の引数だけを評価し、評価できる形は `True`、`False`、二つの項の比較に限られる。
libpeghs も同じインタープリターである（[ADR 0026](0026-peg-hs-rc10-libpeghs-integration.md)）。

したがって、Haskell のアクションで値を組み立てる文法からは、インタープリターと libpeghs で構文の値を得られない。
一方、構文木は `%syntax` の種類の名前で、どの経路でも得られる。

peg-hs の構文エラーのラベル `^label` の `label` は、英小文字で始まる識別子である（`tett23/peg-hs ADR 0005`）。

### Golem の Emet の文法

`tett23/golem` は、自前の Emet の実装のために `modules/golem-emet/grammar/Emet.hpeg` を持つ（`origin/main` の `0aa78bf5d`、579 行）。
この文法は、`Golem.Emet.Literal` と `Golem.Emet.Syntax` を読み込み、アクションで Golem の Haskell の型の値を作る。

この文法で Emet の標準ライブラリを解析し、次の結果を得た。

- `peg-hs parse --format all`（コンパイル）: Golem のモジュールが見つからず、終了状態 1 で失敗した。失敗までの実時間は 6〜16 秒だった。
- `peg-hs parse --interpret --format cst`（peg-hs `065acb7`）: `stdlib` の直下の 61 ファイルすべてで（`git ls-tree` が返す 64 項目のうち 3 項目はディレクトリ）、「the interpreter cannot evaluate the argument False」で失敗した。
- `peg-hs parse --interpret --format cbor`（peg-hs `6643a41`）: `stdlib/Maybe.emet` で同じ診断が出て、終了状態 1 で失敗した。

Golem の文法にあって Emet に無い構文は、主に次の三つである。

- 関数の種別と別名: `pub inline "tax-included" :: ...`
- 既定値や文字列の名前を持つ型の中のキーワード引数: `(name :: T = default)`
- 文字列を引数に取る要求の行: `<file "a.tsv", http | e>`

一つ目と二つ目は、[ADR 0032](0032-host-command-exports-and-keyword-args.md) が提案した。
しかし [ADR 0032](0032-host-command-exports-and-keyword-args.md) は採択されないまま、[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) が汎用の宣言注釈 `@ident(...)` に置き換えた。
逆に、`class`、`instance`、`effect`、`perform`、`handle`、宣言の注釈、`lazy` は、Golem の文法に無い（Golem の文法を `grep` して確かめた）。

## 実装すること

### 文法を Emet のリポジトリに置く

Emet の文法を `grammar/Emet.hpeg` に置き、このリポジトリを正本とする。
文法は、最初の段（後で定める）を始める時点の main の `syntax.rs` が受け付けるソースと同じソースを受け付ける。
この時点を、この ADR では基準の版と呼ぶ。
基準の版より前に採択された ADR が構文を足したときは、その構文も基準の版に含まれる。

文法は、`%import` を持たない一つのファイルとし、インタープリターで動く形で書く。
`%syntax` で構文木の種類を立て、アクションと型注釈を書かない。
規則の引数は使わない。
文脈で振る舞いを変える箇所（改行を空白として読むかなど）は、引数で切り替えず、規則を分けて書く。

構文エラーには、診断のコードを英小文字にした名前のラベル（`^e01004` など）を付ける。
変換は、ラベルの名前から `syntax.rs` と同じコードの診断を作る。

Golem の文法にだけある構文は、次のように扱う。

- 関数の種別と別名: 取り込まない。宣言注釈 `@ident(...)` で表す（[ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md)）。
- キーワード引数の既定値: 取り込まない。指示者は 2026-12-14 に、Golem の文書（`.gm`）から関数を呼ぶ側が既定値を渡すと決めた。
- 文字列を引数に取る要求の行: [ADR 0064](0064-effect-rows-with-literal-arguments.md) で扱う。

### 構文木を Emet の構文の型に変換する

新しいモジュール `src/cst.rs` に `cst_to_module` を置く。
この関数は、ソースのテキストと、`decode_peg_cbor` が返す構文木と構文エラーから、`Module` と診断を作る。
Emet の構文の型は、この ADR では変えない。

変換は、位置を構文木の `offset` とソースのテキストから計算する。
行と列の数え方は、今の `Span` と同じにする。
peg-hs の行と列は使わない。

文法で表しにくい字句の検査は、変換の中で行う。
対象は、数値リテラルの検査（`check_literal`）、文字列と文字のエスケープの検査、プラグマの拒否である。
これらの検査は、`syntax.rs` と同じコードの診断を出す。

変換は、未知の種類、足りない子、ソースの範囲の外の位置を持つ構文木を `E01014` で拒否し、パニックしない。

### 解析の手段をプロセスごとに選ぶ

解析の手段は、プロセスに一つの設定として持つ。
自由関数 `parse_module` と `parse_module_recover` は、名前と引数を変えずに、この設定の手段で構文木を得て `cst_to_module` に渡す。
そのため、上の入口と標準ライブラリは、呼び出しを変えずに新しい経路を使う。

手段は、次の順で最初に使えるものを選ぶ。

1. ホストが登録した解析のコールバック
2. libpeghs（`dlopen` か機能 `peghs` の直接リンク。musl と wasm32 では使えない）
3. 外部の `peg-hs parse --interpret --format cbor`（[ADR 0056](0056-read-peg-cbor-as-stream.md) の逐次復号）

文法は、`include_str!` で実行ファイルに埋め込む。
Emet は、埋め込んだ文法のテキストを `peghs_grammar_load` に渡す。
文法は `%import` を持たないので、要求の `imports` は空の写像とする。
libpeghs は、プロセスごとに一度だけ文法を読む。
外部 CLI には、埋め込んだ文法を一時ディレクトリのファイルに書いて渡す。
ファイルの名前は文法のハッシュを含め、別の名前に書いてから名前を変えて置く。
同じ文法を使う並行のプロセスは、同じファイルを共有する。
外部 CLI の実行ファイルは、今と同じく `--peg-hs`、`PEG_HS`、`PATH` の順に探す。

使える手段が無いときは、どのターゲットでも `E01014` の診断を返し、パニックしない。

### wasm32-wasip1 ではホストが解析する

`wasm32-wasip1` では、子プロセスも libpeghs も使えない。
そのため、ホストが解析のコールバックを C ABI で登録する。
コールバックは UTF-8 のソースを受け取り、peg-hs の `{ cst, ast, errors }` の CBOR を返す。
ホストは、`emet_grammar_source` で得た文法を、peg-hs の実行環境で解析する。
Golem は peg-hs のランタイムを持ち、peg-hs は `peg-hs.wasm` の `parse` も持つ（`tett23/peg-hs ADR 0112`）。
コールバックはネイティブの埋め込みでも登録できる。

`parsed_stdlib_modules` の戻り値を `Result<&'static BTreeMap<&'static str, Module>, DiagnosticBag>` に変える。
解析に成功したときだけ結果を `OnceLock` に入れ、失敗したときは `E01014` を含む診断を返して何も保持しない。
コールバックを後から登録すれば、次の呼び出しで解析をやり直す。
呼び出し元は、診断を自分の診断に加える。

### 手書きの構文解析器を消す

手書きの構文解析器は、次の二段で消す。

最初の段では、新しい経路を足し、`syntax.rs` の結果を記録として書き出す。
比べる対象は、標準ライブラリの 70 ファイル、`tests` の下の `.emet`、テストのコードが `parse_module` に渡すソースの文字列である。
テストのコードの文字列は、最初の段で `parse_module` に足す一時の記録の仕組みで集める。
環境変数 `EMET_RECORD_PARSE_DIR` があるとき、`parse_module` は受け取ったソースをそのディレクトリに書く。
`cargo test` をこの変数を付けて一度動かせば、クレートの内部のテストと `tests/` の統合テストの両方のソースが集まる。
記録は、`Module` の `Debug` 表現、診断のコードと位置の列、`format_source` の出力とし、`tests/fixtures/adr0063/` にコミットする。

次の段では、`syntax.rs` から `lex`、`Parser`、`scan_lossless_tokens` と、これらだけが使う関数と型を消す。
整形器と LSP の字句は、構文木のトークンから得る。
peg-hs の構文木は、`%trivia` の規則で空白とコメントのトークンを持ち、トークンのテキストをつなぐとソースに戻る。
このことは、`%trivia Ws` と `%trivia Comment` を持つ小さな文法を `peg-hs parse --interpret --format cst` にかけて確かめた（peg-hs `6643a41`）。
Emet の構文の型、`validate_source_bytes`、`check_literal` は残す。
消した後は、記録と新しい経路の結果を比べる。

### ファジング、CI、文書

ファジングの `syntax_fmt` は二つに分ける。
`validate_source_bytes`、`check_literal`、`parse_numeric_literal` は、今の対象に残す。
解析と整形は、任意の CBOR の構文木を `cst_to_module` と整形器に渡す新しい対象に移し、整形の冪等性を確かめる（[ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) I2）。
文法そのもののファジングは、peg-hs の側で行う（`tett23/peg-hs ADR 0121`）。

CI は、テストを動かすジョブで、`scripts/setup-peg-hs.sh` を使って固定した版の peg-hs を用意し、キャッシュする。
musl の静的リンクのジョブは、実行ファイルを静的リンクのまま保ち、テストでは外部 CLI を使う。
`wasm32-wasip1` のジョブは、記録から作った CBOR を返すテスト用のコールバックで解析を確かめる。

仕様書と、英語と日本語の README に、解析の手段の選び方と peg-hs が必要なことを書く。

### main に入れる時期

この ADR の実装は、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算を超えても main に入れてよい。
指示者は 2026-12-14 に、peg-hs の側で高速化を進めているので予算の超過を許すと決め、予算を守らせる仕組みは別に扱うとした。
予算の値は変えない。
超過は、今と同じく `bin/budget-check` の結果に現れる。

## 実装しないこと

- 解析の高速化（インクリメンタルな解析、キャッシュ、LSP の応答時間の改善）。
- Golem の文法の関数の種別、別名、キーワード引数の既定値の取り込み。
- Emet の構文の型の変更。
- 既存の `peg_ast_to_module` と rc7 の JSON の経路（[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md)）の削除。

## 型とデータ構造

C ABI に次の関数を足す。
解析の手段はプロセスに一つなので、コールバックの登録はエンジンに結び付けない。

```c
/* 戻り値: 0 は構文エラーなし、1 は回復した構文エラーあり、それ以外は失敗 (E01014)。 */
typedef int32_t (*EmetParserCallback)(
    void *user,
    const uint8_t *source, size_t source_len,
    uint8_t **out_cbor, size_t *out_len);

/* Emet が out_cbor を読み終えた後に一度だけ呼ぶ。領域の解放はホストが行う。 */
typedef void (*EmetParserFree)(void *user, uint8_t *ptr, size_t len);

int32_t emet_set_parser_callback(EmetParserCallback parse, EmetParserFree free, void *user);
int32_t emet_clear_parser_callback(void);
EmetBytes emet_grammar_source(void);   /* grammar/Emet.hpeg の UTF-8。emet_buffer_free で解放する */
```

Rust の側では、解析の手段を次の型で表す。

```rust
pub struct HostParser {
    parse: EmetParserCallback,
    free: EmetParserFree,
    user: *mut c_void,
}

pub enum ParserBackend {
    Callback(HostParser),
    LibPegHs(Arc<LoadedPegGrammar>),
    Cli(PegHsConfig),
}
```

## 不変条件

- I1: 比べる対象の各ソースについて、新しい経路の `Module` の `Debug` 表現は記録と等しい。
- I2: 比べる対象の各ソースについて、新しい経路の診断のコードと位置の列は記録と等しい。
- I3: `grammar/Emet.hpeg` は、libpeghs と `peg-hs parse --interpret` の両方で、警告もエラーも出さずに読み込める。
- I4: 同じソースについて、libpeghs と外部 CLI は同じ `Module` と診断を返す。
- I5: 使える手段が無いとき、解析と `parsed_stdlib_modules` は `E01014` を返し、パニックしない。
- I6: 未知の種類、足りない子、ソースの範囲の外の位置を持つ構文木を変換すると、`E01014` を返し、パニックしない。
- I7: 正しいソースに対してコールバックが構文エラーを返すとき、`parse_module` はその構文エラーの診断を返す。
- I8: コールバックが `out_cbor` に NULL でない領域を返したとき、戻り値によらず、`EmetParserFree` はその領域についてちょうど一度呼ばれる。NULL のときは呼ばれない。
- I9: 比べる対象の各ソースについて、構文木のトークンのテキストをつなぐとソースに等しく、`format_source` の出力は記録と等しい。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空のソース（比べる対象に加える） | 記録と同じ空の `Module`、診断なし | I1, I4 |
| 宣言一つのソース | 記録と同じ `Module` | I1, I4 |
| 標準ライブラリの 70 ファイル | 記録と同じ `Module` | I1 |
| `E01009` を出す既存のテストの入力 | 記録と同じコードと位置 | I2 |
| 不正な数値リテラル、不正なエスケープ、プラグマ | 記録と同じコードと位置 | I2 |
| BOM や CR を含むソース（解析の前に `validate_source_bytes` が検査する） | 記録と同じ診断 | I2 |
| 埋め込んだ文法 | 二つの手段で警告なしに読める | I3 |
| コールバックも libpeghs も peg-hs も無い | 解析と標準ライブラリの読み込みが `E01014` | I5 |
| 子が一つ足りない構文木、未知の種類の構文木 | `E01014` | I6 |
| 正しいソース `f = 1` に `E01009` の構文エラーを返すコールバック | `E01009` の診断 | I7 |
| 領域を返して終了状態 2 を返すコールバック | `E01014`、解放が一度 | I8 |
| 領域を返さずに終了状態 2 を返すコールバック | `E01014`、解放なし | I8 |
| コメントと空行を含むソース | トークンをつなぐとソースに戻り、整形が記録と等しい | I9 |

## 受けいれ条件

- A1: 固定した版の peg-hs を用意した CI で、`cargo test` が通る。
- A2: musl の静的リンクのジョブと `wasm32-wasip1` のジョブが通る。
- A3: `src/syntax.rs` に `lex`、`Parser`、`scan_lossless_tokens` が無い。
- A4: 実装の前と後の `bin/budget-check` の計測値を、プルリクエストに記録する。
- A5: 仕様書と、英語と日本語の README で、解析の手段の選び方と peg-hs の用意の仕方を確かめられる。

## テスト設計

- `adr0063_i1_modules_match_records`: 比べる対象の各ソースを解析し、記録と比べる。
- `adr0063_i2_diagnostics_match_records`: 比べる対象の各ソースの診断のコードと位置を記録と比べる。
- `adr0063_i3_grammar_loads_in_interpreter`: libpeghs と外部 CLI で文法を読み込み、警告とエラーが無いことを確かめる。
- `adr0063_i4_libpeghs_and_cli_agree`: 比べる対象を二つの手段で解析し、結果を比べる。
- `adr0063_i5_no_backend`: コールバックを登録せず、libpeghs と peg-hs を見つけられない設定で、解析と `parsed_stdlib_modules` を呼ぶ。
- `adr0063_i6_malformed_cst`: 子を欠いた構文木と未知の種類の構文木を変換する。新しいファジングの対象も同じ性質を確かめる。
- `adr0063_i7_callback_errors_reach_caller`: 正しいソースに構文エラーを返すコールバックで解析し、診断を確かめる。
- `adr0063_i8_callback_buffer_freed_once`: 成功、回復、失敗の各終了状態と、領域の有無の組み合わせで、解放の回数を数える。
- `adr0063_i9_lossless_tokens_and_format`: 比べる対象の各ソースで、トークンのテキストの連結と `format_source` の出力を確かめる。
- 記録の仕組み（`EMET_RECORD_PARSE_DIR`）は最初の段にだけ置き、次の段で消す。
- A1 と A2 は CI の結果で、A3 はソースを読んで、A4 はプルリクエストの記録で確かめる。A5 は仕様書と README を読んで確かめる。

## トレードオフ

文法を正本にすると、Emet の構文を peg-hs の文法として読め、整形器と LSP が同じ構文木を使える。
その代わり、Emet のビルドとテストは GHC と peg-hs に依存する。
解析も、今の手書きの構文解析器より遅くなる見込みであり、予算を超えた状態が続くおそれがある。

構文木から Emet の構文の型への変換を Emet の側で書く案を選んだ。
アクションで値を作る案では、インタープリターと libpeghs が値を返さず、コンパイルの経路は呼び出しごとに GHC を要するためである。

解析の手段をプロセスに一つの設定とする案を選んだ。
入口の自由関数の名前と引数を変えずに済むためである。
その代わり、一つのプロセスで、エンジンごとに別の手段を使えない。

`wasm32-wasip1` で解析をホストに任せる案を選んだ。
Emet の中で peg-hs を動かすには GHC の実行環境を Rust の wasm に入れる必要があり、今の peg-hs はその手段を持たないためである。
その代わり、`wasm32-wasip1` の Emet は単独では解析できない。

Golem の文法とは正本を分けたままにする。
Golem の文法は Emet の構文の一部に Golem 固有の拡張を足したもので、拡張の多くは [ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) の方針と合わないためである。
Golem が Emet の文法に寄せるかは、Golem の側で決める。

## 参考文献

- `tett23/peg-hs` `6643a41` の `peg-hs parse --help`
- [tett23/peg-hs ADR 0005](https://github.com/tett23/peg-hs/blob/main/docs/adr/0005-error-reporting.md)「エラーの報告」
- [tett23/peg-hs ADR 0107](https://github.com/tett23/peg-hs/blob/main/docs/adr/0107-cbor-output-of-the-parse-command.md)「parse コマンドの CBOR 出力」
- [tett23/peg-hs ADR 0112](https://github.com/tett23/peg-hs/blob/main/docs/adr/0112-output-formats-of-the-wasm-parse.md)「wasm の parse の出力形式」
- [tett23/peg-hs ADR 0113](https://github.com/tett23/peg-hs/blob/main/docs/adr/0113-c-library-of-the-grammar-interpreter.md)「文法のインタープリターの C ライブラリ」
- [tett23/peg-hs ADR 0121](https://github.com/tett23/peg-hs/blob/main/docs/adr/0121-fuzzing-of-grammar-loading-and-the-interpreter.md)「文法の読み込みとインタープリターのファジング」
- [tett23/peg-hs ADR 0128](https://github.com/tett23/peg-hs/blob/main/docs/adr/0128-stream-cbor-output.md)「解析結果の CBOR をストリームに書く」
- `tett23/golem` `0aa78bf5d` の `modules/golem-emet/grammar/Emet.hpeg`
