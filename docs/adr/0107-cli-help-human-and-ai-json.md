# ADR 0107: `emet help` コマンドの `--ai` 構造化 JSON 出力とネスト解決、および引数なし起動時の案内

Status: accepted-pending

## 文脈

現状、`emet` CLI（[src/lib.rs](../../src/lib.rs)）は `help` サブコマンドと引数なし起動時のヘルプ表示を備えているが、出力は人間向けの固定テキストのみであり、1 階層のサブコマンド名しか受け付けない。
そのため、AI エージェントや自動化スクリプトが `emet test timings` のようなネストしたサブコマンドを含むコマンド仕様（引数、オプション、使用例）を構造化 JSON で取得する手段がなく、引数なし起動時のヘルプにも `--ai` ヘルプへの案内が存在しない。

そこで本 ADR では、`emet help [<SUBCOMMAND>...] [--human | --ai]` へ拡張し、任意の深さのサブコマンドパス解決と `--human` / `--ai` の切り替えに対応する仕様を定める。
あわせて、引数なし起動時および `emet --help` の出力末尾に `AI Help:` 節を追加して `--ai` の利用方法を案内する。

## 調査した事項

`.worktrees/proposal-adrs` のコードベースを調査し、以下の事実を確認した。

- [src/main.rs](../../src/main.rs#L4-L10) の `main` 関数は `std::env::args().skip(1)` を `emet::run_cli(&args, &mut stdout, &mut stderr)` へ渡している。
- [src/lib.rs](../../src/lib.rs#L51-L93) には `GLOBAL_HELP`、`EXPLAIN_HELP`、`HELP_HELP` が定義されている。サブコマンドのヘルプ定数は [src/compiler/mod.rs](../../src/compiler/mod.rs#L48,L66)（`CHECK_HELP`、`BUILD_HELP`）、[src/testing/mod.rs](../../src/testing/mod.rs#L46,L73)（`TEST_HELP`、`TEST_TIMINGS_HELP`）、[src/repl.rs](../../src/repl.rs#L31)（`REPL_HELP`）、[src/lint.rs](../../src/lint.rs#L38)（`LINT_HELP`）、[src/fmt.rs](../../src/fmt.rs#L29)（`FMT_HELP`）、[src/lsp.rs](../../src/lsp.rs#L49)（`LSP_HELP`）に分散している。
- [src/lib.rs](../../src/lib.rs#L99-L131) の `run_cli` は、引数なしおよび `-h` / `--help` で `GLOBAL_HELP` を標準出力へ出力して終了コード `0` を返す。現在の `GLOBAL_HELP` には `AI Help:` 節がない。
- [src/lib.rs](../../src/lib.rs#L196-L266) の `run_help_cli` は、`[]`（`GLOBAL_HELP`）、`[-h | --help]`（`HELP_HELP`）、および単一引数 `[target]`（9 個のトップレベルサブコマンドのみ）を処理し、2 引数以上 `[_, extra, ..]` では `error: unexpected argument '{extra}' for 'help'` を標準エラー出力へ出して終了コード `2` を返す。`--human` / `--ai` フラグおよび `test timings` のようなネストパスには未対応である。
- [tests/adr0006.rs](../../tests/adr0006.rs#L562-L578) および [tests/adr0101.rs](../../tests/adr0101.rs#L228-L236) は、`run_cli_captured(&["help", sub])` と `run_cli_captured(&[sub, "--help"])` の出力が完全一致することを検証している。
- [Cargo.toml](../../Cargo.toml#L13-L20) に `serde` / `serde_json` は含まれていないが、[src/json.rs](../../src/json.rs#L12-L20) に純 Rust の RFC 8259 JSON 値型 `JsonValue` とレンダラが実装されている。

## 実装すること

### 1. `run_help_cli` の拡張（`[<SUBCOMMAND>...] [--human | --ai]`）

[src/lib.rs](../../src/lib.rs) の `run_help_cli` を拡張し、任意の深さのサブコマンドパス `subcommands: Vec<String>` と排他フラグ `--human` / `--ai` を受け取る。
`--human` と `--ai` はどの位置にあっても解釈し、同時指定時は排他エラーを標準エラー出力へ出して終了コード `2` を返す。
どちらも指定しない場合は `--human` として扱う。

`emet help --help` または `emet help -h` が指定された場合は、既存の `HELP_HELP`（`--human` / `--ai` と可変長 `<SUBCOMMAND>...` を反映した文面）を標準出力へ出して終了コード `0` を返す。

### 2. ネストしたサブコマンドパスの解決と `--human` / `--ai` 出力

サブコマンドパスはトップレベルの 9 コマンド（`build`、`check`、`test`、`repl`、`lint`、`fmt`、`lsp`、`explain`、`help`）およびネストしたサブコマンド（`test timings` など）を木構造として解決する。
`--human` 時はルート `help`（引数なし、`emet help`、`emet help --human`）およびサブコマンドを持つ親コマンド（`test` など）のヘルプにおいて、各サブコマンド名と概要を並べたサブコマンド一覧を含めて標準出力へ出す。
既存のヘルプ定数（`GLOBAL_HELP`、`BUILD_HELP`、`TEST_HELP`、`TEST_TIMINGS_HELP` 等）は原則そのまま維持して `emet help <sub>` と `emet <sub> --help` の完全一致テスト（[tests/adr0006.rs](../../tests/adr0006.rs#L571-L577)）を保ちつつ、サブコマンドを持つ親コマンドのヘルプに `Subcommands:` 節が無い場合は追記する。

`--ai` 時は、コマンドメタデータ木から `HelpAiDocument` を構築し、[src/json.rs](../../src/json.rs) の `JsonValue` を用いて単一の JSON オブジェクトを標準出力へ出力し、終了コード `0` を返す。
`HelpAiDocument` の `subcommands` 配列には、対象コマンド直下の全サブコマンド（ルート `emet help --ai` では `help` 自身を含む全 9 コマンド、親コマンドではその直下のサブコマンド）の名前と概要を含める。
指定されたサブコマンドパスに存在しないサブコマンド名が含まれる場合は、`--human` と `--ai` のいずれであっても標準出力を空のままにし、標準エラー出力へエラーを出して終了コード `2` を返す。

### 3. `GLOBAL_HELP` への `AI Help:` 案内追加

[src/lib.rs](../../src/lib.rs#L51-L73) の `GLOBAL_HELP` 末尾に `AI Help:` 節を追加し、`emet help [<SUBCOMMAND>...] --ai` を案内する。
これにより、引数なし起動の `emet` および `emet --help` のいずれでも `--ai` の存在が案内される。

## 実装しないこと

- 外部クレート `serde` / `serde_json` を `Cargo.toml` に追加すること（既存の [src/json.rs](../../src/json.rs) で JSON を生成する）。
- `help` 以外の通常コマンド（`build`、`check`、`test` 等）の `--help` 出力形式や、`--format json|ai` の既存仕様を変更すること。
- 外部配布用の独立した JSON Schema ファイルの自動生成。

## 型とデータ構造

[src/lib.rs](../../src/lib.rs)（または新設する `help` モジュール）に追加する引数型および JSON 出力型を以下に示す。
JSON スキーマは `voxid ADR 0055` に準拠し、[src/json.rs](../../src/json.rs) の `JsonValue::Object` へ変換して出力する。

```rust
#[derive(Debug, PartialEq, Eq)]
enum HelpOutputMode {
    Human,
    Ai,
}

#[derive(Debug, PartialEq, Eq)]
struct HelpArgs {
    subcommands: Vec<String>,
    mode: HelpOutputMode,
}

#[derive(Debug, PartialEq, Eq)]
struct HelpAiDocument {
    schema_version: &'static str,
    command: String,
    path: Vec<String>,
    about: Option<String>,
    usage: String,
    args: Vec<HelpAiArg>,
    options: Vec<HelpAiOption>,
    subcommands: Vec<HelpAiSubcommand>,
    examples: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct HelpAiArg {
    name: String,
    value_name: Option<String>,
    required: bool,
    multiple: bool,
    help: Option<String>,
    possible_values: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct HelpAiOption {
    long: Option<String>,
    short: Option<String>,
    value_name: Option<String>,
    required: bool,
    takes_value: bool,
    help: Option<String>,
    possible_values: Vec<String>,
    env: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct HelpAiSubcommand {
    name: String,
    about: Option<String>,
}
```

## CLI の呼び出しとヘルプ

呼び出し構文は `emet help [<SUBCOMMAND>...] [--human | --ai]` とする。
主な実行例は以下のとおりである。

- `emet`（引数なし起動: `AI Help:` 節を含む `GLOBAL_HELP` を標準出力へ出し、終了コード `0`）
- `emet help`（同上）
- `emet help --human`（同上）
- `emet help --ai`（ルート `emet` の構造化 JSON ヘルプ）
- `emet help test timings --ai`（ネストした `test timings` の構造化 JSON ヘルプ）

`emet`（引数なし）、`emet help`、および `emet help --human` で出力される人間向けルートヘルプ（`GLOBAL_HELP` に `AI Help:` 節を追加したもの）と、`HELP_HELP` のイメージを以下に示す。

```text
emet - A Haskell-like functional programming language

Usage:
  emet [OPTIONS] <SUBCOMMAND> [ARGS]

Options:
  -h, --help       Print help information
  -V, --version    Print version information
  -q, --quiet      Suppress non-diagnostic output
  -v, --verbose    Show additional diagnostic details

Subcommands:
  build            Compile Emet sources via mCore/mSSA/Wasm or emetc
  check            Check whether Emet sources compile without emitting artifacts
  test             Run tests, doctests, golden tests, or inspect test timings
  repl             Start an interactive evaluation session
  lint             Run static lint checks
  fmt              Format Emet source files losslessly
  lsp              Start the Language Server Protocol server
  explain          List diagnostic codes or explain specific codes
  help             Print help for emet or a subcommand

AI Help:
  emet help [<SUBCOMMAND>...] --ai    Output machine-readable JSON help for AI agents
```

```text
Print help for emet or a subcommand

Usage:
  emet help [<SUBCOMMAND>...] [--human | --ai]

Arguments:
  [SUBCOMMAND]...  Target subcommand path (e.g. `test timings` or `build`)

Options:
      --human      Output human-readable help text (default)
      --ai         Output machine-readable JSON for AI agents
  -h, --help       Print help information
```

`emet help test timings --ai` の標準出力 JSON イメージを以下に示す。

```json
{
  "schema_version": "1",
  "command": "timings",
  "path": ["emet", "test", "timings"],
  "about": "Inspect binary test-timings cache (`target/emet/test-timings.bin`)",
  "usage": "emet test timings [OPTIONS]",
  "args": [],
  "options": [
    {
      "long": "timings-file",
      "short": null,
      "value_name": "PATH",
      "required": false,
      "takes_value": true,
      "help": "Path to binary test timings cache (default: target/emet/test-timings.bin)",
      "possible_values": [],
      "env": null
    },
    {
      "long": "format",
      "short": null,
      "value_name": "FMT",
      "required": false,
      "takes_value": true,
      "help": "Output format: human or json",
      "possible_values": ["human", "json"],
      "env": null
    }
  ],
  "subcommands": [],
  "examples": [
    "emet test timings --format json"
  ]
}
```

## 不変条件

- `I1`: 引数なしで起動した `emet` は、サブコマンド一覧（各サブコマンド名と概要）および `AI Help:` 節を含む人間向けルートヘルプを標準出力へ出力して終了コード `0` で終了する。
- `I2`: `emet help` は `--human` と `--ai` の同時指定を排他エラーとして拒否し、どちらも指定しない場合は `--human` 指定時と同一の人間向けヘルプ（ルートおよびサブコマンドを持つ親コマンドでは各サブコマンド名と概要の一覧を含む）を標準出力へ出力して終了コード `0` で終了する。
- `I3`: `emet help [<SUBCOMMAND>...] --ai` は、存在する任意の深さのサブコマンドパスに対して、`schema_version`（`"1"`）、`command`、`path`、`about`、`usage`、`args`、`options`、`subcommands`（対象コマンド直下の `help` 自身を含む全サブコマンド）、`examples` を含む単一の有効な JSON オブジェクトのみを標準出力へ出力して終了コード `0` で終了する。
- `I4`: `emet help <SUBCOMMAND>...` に存在しないサブコマンド名が含まれる場合、`--human` と `--ai` のいずれを指定しても標準出力は空であり、標準エラー出力へエラーを出力して非ゼロ終了コードで終了する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `emet`（引数なし） | サブコマンド一覧と `AI Help:` 節を含む `GLOBAL_HELP` を標準出力へ出し、終了コード `0` | `I1` |
| `emet help`（フラグなし） | `emet help --human` と同一のヘルプを標準出力へ出し、終了コード `0` | `I2` |
| `emet help --human --ai` | 排他エラーを標準エラー出力へ出し、非ゼロ終了コード | `I2` |
| `emet help --ai` | `path: ["emet"]` かつ `subcommands` に `help` 自身を含む全トップレベルコマンドを含む有効な JSON を出力し、終了コード `0` | `I3` |
| `emet help test timings --ai` | `path: ["emet", "test", "timings"]` かつ `options` および `examples` を含む有効な JSON を出力し、終了コード `0` | `I3` |
| `emet help unknown-cmd --ai` | 標準出力は空、標準エラー出力へエラーを出し、非ゼロ終了コード | `I4` |
| `emet help test unknown-sub --ai` | 2 段目が不明なため標準出力は空、標準エラー出力へエラーを出し、非ゼロ終了コード | `I4` |

## 受けいれ条件

- `A1`: `cargo test` で、引数なし起動時の `AI Help:` 案内、`emet help` の `--human` 既定動作、`--human --ai` 排他、`--ai` 構造化 JSON 出力、ネストした `test timings` の解決、および不明サブコマンド時の非ゼロ終了を検証するテストがすべてパスする。
- `A2`: 既存の `emet help <sub>` と `emet <sub> --help` の一致を検証するテスト（[tests/adr0006.rs](../../tests/adr0006.rs#L562-L578) および [tests/adr0101.rs](../../tests/adr0101.rs#L228-L236)）が引き続きすべてパスする。

## テスト設計

- `adr0107_i1_no_args_outputs_global_help_with_ai_hint`: 引数なしの `emet` 実行（`run_cli(&[], ...)`）が終了コード `0` で標準出力に `GLOBAL_HELP` および `AI Help:` 案内を返すことを検証する。
- `adr0107_i2_help_defaults_to_human_and_rejects_conflicting_flags`: `emet help` と `emet help --human` の出力が一致すること、および `emet help --human --ai` が非ゼロ終了コードになることを検証する。
- `adr0107_i3_help_ai_outputs_valid_json_for_root_and_nested_subcommands`: `emet help --ai`、`emet help build --ai`、`emet help test timings --ai` の標準出力を [src/json.rs](../../src/json.rs) でパースし、`schema_version == "1"`、`path`、`args`、`options`、`subcommands`、および `examples` が含まれることを検証する。
- `adr0107_i4_help_unknown_subcommand_fails_with_nonzero_exit`: `emet help unknown-cmd` および `emet help test unknown-sub --ai` で標準出力が空、標準エラー出力が非空、終了コードが非ゼロになることを検証する。

## トレードオフ

既存のサブコマンド固有のヘルプ定数（`BUILD_HELP` や `TEST_HELP` 等）から実行時にテキストをパースして JSON を構築する案は、将来テキスト書式を少し変えただけで JSON 生成が壊れる恐れがある。
一方、コマンドメタデータを構造化テーブルとして別途定義する案は、既存の `*_HELP` 定数との二重管理になる反面、既存の `emet help <sub> == emet <sub> --help` の契約を一切壊さずに安定した `--ai` JSON を出力できる。
二重管理の乖離は、全サブコマンドのヘルプ出力とメタデータテーブルの整合性を検証するテストで検出する。

## 参考文献

なし
