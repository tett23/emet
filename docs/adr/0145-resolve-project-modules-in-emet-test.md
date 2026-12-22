# ADR 0145: `emet test` で、プロジェクトのほかのモジュールの import を解決する

Status: accepted-pending

## 文脈

`emet check` と `emet build` は、`emet.toml` のあるプロジェクトのモジュールをまとめて読み、`import` を解決する（[ADR 0002](0002-project-manifest-and-module-resolution.md)、[ADR 0101](0101-add-check-subcommand.md)）。
しかし、`emet test` は、テストのファイルを一つずつ、ほかのモジュールを読まずに検査して評価する。
そのため、同じプロジェクトのモジュールを `import` したファイルは、`emet check` では成功し、`emet test` では失敗する。

この失敗は、`import` したファイル自身のテストが一つも動かないことを意味する。
プロジェクトを二つ以上のモジュールに分けた利用者は、ドキュメントテストと `TestTree` のどちらも使えない。

この ADR は、`emet test` が `emet check` と同じ規則で `import` を解決し、複数のモジュールを評価することを決める。

## 調査した事項

調査は 2026-12-22 に行った。
バイナリは emet `e8d33d3` のリリースビルドで、`src/` の内容は main `4d3ab5a` と同じである。
どの行も、`src/main.emet` を指定して `emet test src/main.emet --no-history --format json` を動かした。

| `src/main.emet` の内容 | `emet check` | `emet test` |
| --- | --- | --- |
| `import package::util::{inc}` と、`inc` を呼ぶ関数のドキュメントテスト | 終了コード `0` | `E02102 unbound identifier 'inc'`、終了コード `1` |
| `import "./util.emet"` と、`inc` を呼ぶ関数のドキュメントテスト | 終了コード `0` | 同じ `E02102`、終了コード `1` |
| `import h::{inc}`（`h` は `lang = "haskell"` の依存）と、`inc` を呼ぶ関数のドキュメントテスト | 未実行 | 同じ `E02102`、終了コード `1` |
| `import h::{inc}` と、`inc` を呼ばない関数のドキュメントテスト。`inc` は `main` だけが使う | 終了コード `0` | 同じ `E02102`、終了コード `1` |

`E02102` の位置は、`import` の行ではなく、取り込んだ名前を使った行である。

原因は `src/testing/emet_bridge.rs` の `run_emet_tests`（111 行）にある（行番号は main `4d3ab5a`）。

1. ファイルごとに `parse_module` と `check_module_profiled` を呼ぶ（188 行からの繰り返し）。`check_module_profiled` は一つのモジュールだけを受け取り（`src/check.rs:16`）、`import` の相手を受け取る引数を持たない。`emet.toml` は、`[test]` の設定を読むことと、表示するパスの基準を決めることにだけ使う。
2. 評価も一つのモジュールだけで行う。`eval_module_test_tree`（`src/eval.rs:19630`）は `Program::from_module` を使い、`eval_doctest_expr_with_stats`（同 19716 行）は取り込んだモジュールの一覧に空の `&[]` を渡す。`TestTree` の中の関数を呼ぶ `invoke_frozen_callable_with`（同 19686 行）も `Program::from_module` を使う。

したがって、検査だけを直しても、評価が同じ `E02102` で失敗する。

複数のモジュールを扱う部品は、すでにある。

1. `emet check` は `check_project_modules_with_provider_overlay_host_options_profile_and_parallel`（`src/typesys.rs:12695`）でプロジェクトを検査する。結果の `ProjectCheckOutput` は、構文木、型クラスの解決の結果、コンパイルした Haskell の依存を持つ。
2. 組み込み API の `EmbedEngine` は、その結果から `ImportedEvalModule` の一覧を作り（`src/embed.rs:470-625`）、`eval_modules_with_host_and_entry`（`src/eval.rs:3641`）で複数のモジュールを評価する。
3. モジュールの読み込みは、入口のファイルのあるディレクトリ（ふつうは `src/`。以下「ソースのディレクトリ」）の全ての `.emet` を読む（`src/module.rs:1075`）。そのディレクトリがパッケージのルートと同じときは、入口から `import` でたどれるモジュールだけを読む。`closure_only` を指定すると、入口から `import` でたどれるモジュールだけを読む。
4. 相対パスの `import` は、パッケージのルートの中ならソースのディレクトリの外のファイルも読める。そのモジュールの ID は `__rel` で始まる（`src/module.rs:1526`）。

ドキュメントテストの式は、評価の前に、起点のモジュールの宣言の後ろに足される（`eval_repl_expr_with_imports`、`src/eval.rs:19727`）。
したがって、評価器が作る関数の表（`Program`）は、式ごとに違う。
`doctestFile` は、テストが用意した仮想のファイルを読み、その中身を一つのモジュールとして評価する（`src/testing/emet_bridge.rs:1160-1213`）。

`emet test` は、`emet.toml` を読めないときや中身が誤っているときも、警告を出さずに既定の設定で動く（同 128-130 行）。

木構造の評価器は、Haskell のコードを動かせない。
ただし、評価器は、名前をその式を評価するときに探し、見つからなければ `E02102` を返す（`src/eval.rs:5401`、5530 行、5785 行）。
そのため、Haskell の関数を呼ばないテストは、同じモジュールに Haskell の `import` があっても評価できる。
型の検査には Haskell の依存のコンパイルが要るが、これは `emet check` が今も行っている。

## 実装すること

### 対象のファイルの分け方

`emet test` は、見つけたテストのファイルを、次の二つに分ける。

| ファイル | 扱い |
| --- | --- |
| 親のディレクトリをたどって `emet.toml` が見つかる | そのプロジェクトのモジュール |
| `emet.toml` が見つからない | 単独のファイル。今と同じく、標準ライブラリだけを `import` できる |

ファイルごとに最も近い `emet.toml` を使うので、一度の実行が二つ以上のプロジェクトを含んでもよい。
`[test]` の設定は、今と同じく、最初に指定したパスのプロジェクトから読む。

最も近い `emet.toml` の中身が誤っているときは、`emet check` と同じ診断を報告し、終了コード `1` で終わる。
単独のファイルとして扱うと、`import` の失敗だけが見えて、原因が分からないためである。
入口のファイルが無いプロジェクトでは、`src/` をソースのディレクトリとし、入口を `import` したときだけ `E03006` を報告する。

### モジュールの読み込みと検査

プロジェクトごとに一度だけ、テストのファイルを起点として、`import` でたどれるモジュールを読み、検査する。
入口のファイルは、テストのファイルから `import` されたときか、それ自身がテストのファイルのときだけ読む。

起点のモジュールの ID は、次のとおり決める。

- ソースのディレクトリの中のファイルは、`emet check` と同じ ID とする。
- ソースのディレクトリの外のファイル（`tests/Foo.emet` など）は、相対パスの `import` で読んだときと同じ、`__rel` で始まる ID とする。このファイルも `import package::util::{inc}` と相対パスの `import` を使える。

同じファイルを、起点としても `import` の相手としても使うときは、一つのモジュールとして一度だけ読む。

パスの依存、相対パスの `import`、標準ライブラリ、`hs::` の標準ライブラリ、`lang = "haskell"` の依存は、`emet check` と同じ規則で解決する。
可視性の違反（`E03002`）、循環（`E03001`）、解決できないモジュール（`E03006`）も、同じコードで報告する。

起点からたどれないモジュールの誤りは報告しない。
`emet test src/a.emet` は、`a` が使わない `src/b.emet` が書きかけでも動く。
たどれるモジュールに誤りが一つでもあれば、今と同じく、テストを一つも動かさずに終了コード `1` で終わる。
二つ以上のプロジェクトを指定したときも同じで、一つのプロジェクトに誤りがあれば、ほかのプロジェクトのテストも動かさない。
診断は、全てのプロジェクトの分を報告する。

### 複数のモジュールの評価

評価器の、テストのための関数は、一つのモジュールの代わりに、起点のモジュール、取り込んだモジュールの一覧、型クラスの解決の結果をまとめた `EvalUnit` を受け取る。
対象は、`TestTree` を作る評価、ドキュメントテストの式の評価、`TestTree` の中の関数の呼び出しである。
取り込んだモジュールの一覧を作る処理は、`src/embed.rs` から取り出して、`EmbedEngine` と共有する。

ドキュメントテストの式で使える名前は、そのファイルのトップレベルの式で使える名前と同じにする。
取り込んだモジュールの非公開の名前は使えない。

`doctestFile` が読む仮想のファイルは、今と同じく単独のモジュールとして評価し、`import` を解決しない。

テストとして動かすのは、起点のファイルの `TestTree` とドキュメントテストだけである。
`import` の相手のテストは、そのファイルも起点のときにだけ、一度動かす。

### Haskell を使うモジュール

評価器は、モジュールごとに、そのモジュールから見える Haskell の公開関数と構築子の名前の表を `EvalUnit` から受け取る。
評価器は、今の規則で名前を探し、見つからないときだけ、その式を書いたモジュールの表を引く。
表にある名前を評価したテストは、次の診断で失敗する。
表に無ければ、今と同じ `E02102` で失敗する。

```
E08007: Haskell function `h::inc` cannot run in `emet test`
help: `emet test` uses the Emet evaluator, which cannot run Haskell code; test this function through a program built with `emet build`
```

構築子では、`function` を `constructor` にする。
失敗するのは、その名前を評価したテストだけである。
同じファイルのほかのテストは動き、結果を報告する。

`TestTree` を作る評価が Haskell の名前を使ったときは、テストの一覧を作れない。
その場合は、`TestTree` の束縛の位置に `E08007` を報告し、今の評価の失敗と同じく終了コード `1` で終わる。

### モジュールの読み込みの共有

検査の結果と `EvalUnit` は、同じプロジェクトの全てのテストで共有し、変更しない。
取り込んだモジュールの構文木は、テストごとに複製しない。

評価器は、テストを一つ動かすごとに、モジュールから `Program` を作る。
取り込んだモジュールが増えると、この時間も増える。
`Program` は `Rc` を持ち、スレッドの間で共有できないので、ワーカースレッドごとに、直前に使った `EvalUnit` の `Program` を一つ残して使い回す。
残す `Program` は、ドキュメントテストの式を含まない。
ドキュメントテストの式は、その `Program` を変えずに、別の一つの関数として変換し、`Program` のトップレベルの環境で評価する。
前のテストの式と評価の結果は、次のテストに残さない。
`--timeout` か `timeout_ms` を指定したときは、テストごとに別のスレッドで動かす（`src/testing/runner.rs:1034`）ので、使い回さない。

### 表示

`test_id`、失敗の位置、`[test]` の設定、終了コードの決まりは変えない。
起点のファイルの診断のパスは、今と同じく、指定したパスの形で示す。
取り込んだモジュールの診断のパスは、`emet check` と同じ形で示す。
一度の実行が二つ以上のプロジェクトを含むときは、取り込んだモジュールのパスの前に、作業ディレクトリから見たプロジェクトのルートを付ける。
`src/util.emet` のような同じパスが二つのプロジェクトにあっても、違うファイルとして示すためである。

`--profile` の `typecheck` は、プロジェクトの検査の時間を一度だけ数える（[ADR 0039](0039-builtin-pipeline-lsp-and-eval-profiler.md)）。

### 文書

[仕様](../specifications.md)のサブコマンドの表の `emet test` の行と、テストの節に、`import` の解決の規則と `E08007` を書く。
診断の帯域の表の `08` の行を `E08007` までに広げる。
`emet explain` の一覧（`src/explain.rs`）に `E08007` を足す。

## 実装しないこと

- Haskell の関数を `emet test` で動かすこと。テストをネイティブか wasm にビルドして動かす方法が要り、[ADR 0084](0084-tasty-falsify-dependent-pbt-and-test-framework.md) の生成器と縮小の実行も移す必要がある。
- ドキュメントテストの式の型の検査。今と同じく、式は検査せずに評価する。
- 単独のファイルでの、相対パスの `import` の解決。基準になるパッケージのルートが無い。
- `emet repl` の変更。
- テストの結果のキャッシュ。

## 型とデータ構造

```rust
// src/eval.rs
/// 評価の単位。起点のモジュールと、そこからたどれるモジュールを持つ。
#[derive(Debug, Clone)]
pub(crate) struct EvalUnit {
    pub entry: Arc<Module>,
    pub entry_key: String,
    pub imported: Arc<[ImportedEvalModule]>,
    pub class_sites: Arc<BTreeMap<String, ResolvedClassSites>>,
    /// モジュールのキーから、そのモジュールで見える名前（修飾した形も含む）と、指す Haskell の名前。
    pub haskell_names: Arc<BTreeMap<String, BTreeMap<String, HaskellName>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HaskellName {
    /// 診断に出す名前。`h::inc` など。
    pub qualified: String,
    pub is_constructor: bool,
}
```

`src/module.rs` の読み込みは、起点のファイルの一覧を受け取る引数を持つ。
一覧が空のときの振る舞いは、今と同じである。

## CLI の呼び出しとヘルプ

コマンドの形、オプション、ヘルプの文面は変えない。

```
emet test                     # 作業ディレクトリの下の全ての .emet
emet test src/main.emet       # 一つのファイル。import の相手も読む
emet test tests/              # src/ の外のファイル
```

## 不変条件

- I1: 起点からたどれるモジュールが全て `emet check` の読むモジュールで、`emet check` が成功するなら、`emet test` は `import` の解決と型の検査で失敗しない。
- I2: 公開された名前だけを取り込むドキュメントテストと `TestTree` の結果は、取り込んだ定義を同じファイルに書いたときと同じである。非公開の名前を使うテストは `E02102` で失敗する。
- I3: 起点からたどれないモジュールの誤りは、結果を変えない。
- I4: 一つのファイルのテストは、一度の実行で、一度だけ動く。
- I5: Haskell の名前を評価しないテストは、同じモジュールに Haskell の `import` があっても動く。評価したテストだけが `E08007` で失敗する。
- I6: `emet.toml` の無いファイルと、`doctestFile` の仮想のファイルの結果と `test_id` は、この ADR の前と同じである。
- I7: 結果とその順序は、`--jobs` の値によらない。
- I8: 起点からたどれるモジュールか、最も近い `emet.toml` に誤りがあれば、`emet test` は、`emet check` がそのモジュールを読んだときと同じコードの診断を出し、テストを一つも動かさずに終了コード `1` で終わる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `import package::util::{inc}` と `inc` を使うドキュメントテスト | 成功 | I1, I2 |
| `import "./util.emet"` | 成功 | I1 |
| `import package::util` と修飾した参照 `util::inc` | 成功 | I1, I2 |
| 二段の `import`（`main` が `a` を、`a` が `b` を取り込む） | 成功 | I1, I2 |
| 二つのモジュールが同じ名前の違う非公開の関数を持つ | それぞれ自分の関数を呼ぶ | I2 |
| 取り込んだモジュールの型クラスのインスタンスを使うテスト | 同じファイルに書いたときと同じ | I2 |
| 取り込んだ関数を `prop` の性質の中で呼ぶ | 同じファイルに書いたときと同じ | I2 |
| パスの依存の関数を使うテスト | 成功 | I1 |
| `tests/Foo.emet` が `import package::util::{inc}` を使う | 成功 | I2 |
| 入口がパッケージのルートの `main.emet` で、`tests/Foo.emet` が `import package::util::{inc}` を使う | 成功 | I2 |
| 入口のファイルが無く、`src/a.emet` が `import package::util::{inc}` を使う | 成功 | I2 |
| 取り込んだモジュールの非公開の関数をドキュメントテストで呼ぶ | `E02102` で失敗 | I2 |
| 使わない `src/broken.emet` に構文の誤りがあり、`src/main.emet` を指定する | 成功 | I3 |
| 同じプロジェクトでパスを指定しない | `broken.emet` の誤りを報告し、終了コード `1` | I8 |
| `main` と `util` の両方にテストがあり、`main` が `util` を取り込む。パスを指定しない | それぞれ一度だけ動く | I4 |
| 同じプロジェクトで `src/main.emet` だけを指定する | `main` のテストだけが動く | I4 |
| Haskell の `inc` を取り込み、`inc` を呼ぶテストと呼ばないテストを一つずつ持つ | 前者は `E08007`、後者は成功 | I5 |
| Haskell の `inc` と同じ名前の局所の変数を使うテスト | 成功 | I5 |
| `util` だけが Haskell の `inc` を取り込み、`main` のテストが未定義の `inc` を使う | `E02102` で失敗 | I5 |
| 一つのファイルに、`TestTree` と、式の違う二つのドキュメントテストがある | それぞれ期待した値 | I2 |
| `emet.toml` の無い `examples/tests` の三つのファイル | 今と同じ `test_id` と結果 | I6 |
| `doctestFile` の仮想のファイル | 今と同じ結果 | I6 |
| 循環する `import` | `E03001`、終了コード `1` | I8 |
| `tests/Foo.emet` に型の誤りがある（`emet check` は成功） | 型の誤りを報告し、終了コード `1` | I8 |
| `emet.toml` の構文が誤っている | `emet check` と同じコード、終了コード `1` | I8 |
| 二つのプロジェクトを指定し、片方の `src/util.emet` だけに誤りがある | そのファイルの診断だけを出し、どちらのテストも動かさず、終了コード `1` | I8 |
| 二つのプロジェクトがどちらも `src/util.emet` を持ち、どちらにも誤りがある | 二つの診断が、違うパスと、それぞれのソースの行を示す | I8 |
| `--jobs 1` と `--jobs 4` | 同じ結果と順序 | I7 |

## 受けいれ条件

- A1: `tests/adr0145.rs` が I1 から I8 を確かめる。
- A2: 既存の `emet test` の試験（`tests/adr0009.rs`、`tests/adr0014.rs`、`tests/adr0047.rs`、`tests/adr0084.rs`）と、`examples/tests` の ID の一覧の照合（[ADR 0046](0046-executable-examples.md)）が、期待を変えずに通る。
- A3: 十のモジュールと百のドキュメントテストのプロジェクトで、モジュールの構文解析と型の検査が、モジュールごとに一度だけであることを、`--profile-json` の値で確かめる。

## テスト設計

`tests/adr0145.rs` に次の試験を置く。

- `adr0145_i1_project_imports_resolve_as_in_check`
- `adr0145_i2_imported_definitions_behave_as_local`
- `adr0145_i3_unreachable_broken_module_is_ignored`
- `adr0145_i4_each_file_runs_once`
- `adr0145_i5_only_tests_that_evaluate_haskell_fail`
- `adr0145_i6_standalone_files_are_unchanged`
- `adr0145_i7_results_do_not_depend_on_jobs`
- `adr0145_i8_reachable_errors_stop_the_run`
- `adr0145_a3_modules_are_checked_once`

I2 の試験は、同じ定義を一つのファイルに書いたプログラムと、二つのファイルに分けたプログラムの結果を比べ、期待する値も定数で書く。

## トレードオフ

入口からプロジェクトの全体を検査する案は、`emet check` の処理をそのまま使える。
この案では、`emet test src/a.emet` が、関係の無いモジュールの誤りで動かなくなる。
今の `emet test` は指定したファイルだけを見るので、使えていた場面を壊さないために、この案は採らない。
代わりに、モジュールの読み込みに、起点を受け取る引数が増える。

Haskell を取り込んだモジュールのテストを、すべて拒む案もあった。
この案は実装が小さいが、Haskell を一つ取り込むだけで、関係の無いテストも動かなくなる。
評価器は使った名前だけを探すので、使ったテストだけを失敗させるほうを選ぶ。

`E02102` のまま失敗させる案もあった。
この案では、利用者は、`import` が正しいのに名前が見つからない理由を読み取れない。

Haskell を取り込んだプロジェクトの `emet test` は、型の検査のために Haskell の依存をコンパイルするので、起動が遅くなる。
今は、そのプロジェクトのテストは動いていない。

## 参考文献

- [ADR 0002](0002-project-manifest-and-module-resolution.md)
- [ADR 0039](0039-builtin-pipeline-lsp-and-eval-profiler.md)
- [ADR 0046](0046-executable-examples.md)
- [ADR 0047](0047-compact-test-output.md)
- [ADR 0084](0084-tasty-falsify-dependent-pbt-and-test-framework.md)
- [ADR 0101](0101-add-check-subcommand.md)
- [ADR 0103](0103-import-haskell-modules-via-mimoid.md)
- `tett23/emet` `4d3ab5a`: `src/testing/emet_bridge.rs:111,128-130,1160-1213`、`src/check.rs:16`、`src/typesys.rs:12695`、`src/embed.rs:470-625`、`src/eval.rs:3641,5401,5530,5785,19630,19686,19716,19727`、`src/module.rs:1075,1526`、`src/testing/runner.rs:1034`
