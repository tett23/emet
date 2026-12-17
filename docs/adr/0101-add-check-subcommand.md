# ADR 0101: コンパイル可否のみを検査する check サブコマンドを追加する

Status: accepted-pending

## 文脈

現在の `emet` CLI（[src/lib.rs](../../src/lib.rs#L131-L152)）は `build`、`test`、`repl`、`lint`、`fmt`、`lsp`、`explain`、`help` の 8 つのサブコマンドを備えている。
しかし、`emet build` は `mimoid` による Wasm またはネイティブバイナリのコード生成と出力ファイルの書き出しまで実行するため、編集中のプロジェクトが「コンパイルが通るかどうか」だけを高速に確かめる軽量な入り口が存在しない。
また、`emet lint` は静的検査を行うものの、コンパイラ降下（`mCore` および `mcore-ir` 降下・ターゲット整合）までは検証しない。

そこで本 ADR は、成果物を一切出力せず `mimoid` コード生成も省いてコンパイル可否だけを検査する `emet check` サブコマンドを追加する仕様を定める。

## 調査した事項

- [src/lib.rs](../../src/lib.rs#L50-L71) の `GLOBAL_HELP` および `dispatch_subcommand`（`L131-L152`）は 8 サブコマンドのみを登録している。
- [src/compiler/mod.rs](../../src/compiler/mod.rs#L515-L725) の `run_build_cli` は、入力解決（`resolve_build_input`）、単一ファイルまたは `emet.toml` プロジェクトの `mCore`・`mcore-ir` 降下を実行した後に `mimoid` コード生成と成果物書き出しを行う。
- [tests/adr0006.rs](../../tests/adr0006.rs#L562-L578) は `GLOBAL_HELP` および `emet help <subcommand>` と `emet <subcommand> --help` の一致を検証している。

## 実装すること

### 1. `emet check` サブコマンドの追加

[src/lib.rs](../../src/lib.rs) に `"check"` サブコマンドを登録し、`GLOBAL_HELP` および `help check` / `check --help` を追加する。

### 2. コンパイル可否検査のパイプライン

`src/compiler/mod.rs` に `run_check_cli` を実装し、以下のオプションを受理する。

- `<PATH>`: 単一 `.emet` ファイルまたは `emet.toml` を含むディレクトリ（省略時はカレントディレクトリ `.`）
- `--target <TRIPLE>`: ターゲット整合検査用のターゲット（既定: `wasm32-unknown-unknown`）
- `--emit <KIND>`: ターゲット整合検査用の出力種別（既定: `auto`）
- `--stdlib`: 標準ライブラリ自己定義境界（`CompileBoundary::StdlibSelf`）の有効化
- `--no-opt`: `mCore` 最適化の省略
- `--format human|json`: 診断出力形式（既定: `human`）
- `-h` / `--help`: ヘルプ表示

検査時は `validate_target_emit`、入力解決（`resolve_build_input`）、パース、型・効果・パターン検査、`mCore` 降下（および最適化）、および `mcore-ir`（`MCOR`）降下までを実行し、`mimoid` によるネイティブ/Wasm コード生成およびファイル出力は一切行わない。
診断が無ければ終了コード `0`（`--format json` 時は空出力、通常時もファイル作成なし）、コンパイルエラーがあれば `stderr` へ診断を出して終了コード `1`、CLI 引数誤りや入力不在は終了コード `2` を返す。

## 実装しないこと

- 成果物ファイル（`.wasm`、`.o`、`.mcor` 等）の出力オプション（`-o`）。
- テスト実行や式評価（`emet test` / `emet repl` の責務）。

## CLI の呼び出しとヘルプ

```sh
emet check
emet check src/main.emet
emet check --format json --target x86_64-unknown-linux-gnu --emit exe
emet check --help
```

```text
Check whether Emet sources compile without emitting artifacts

Usage:
  emet check [OPTIONS] [<PATH>]

Arguments:
  <PATH>    Entry .emet file or project directory (defaults to current directory)

Options:
      --target <TRIPLE>  Target triple to validate against
      --emit <KIND>      Emit kind to validate against (auto, wasm, mcore-ir, exe, obj, staticlib, sharedlib)
      --stdlib           Validate under stdlib self-definition boundary
      --no-opt           Skip mCore optimization passes
      --format <FMT>     Diagnostic output format: human or json
  -h, --help             Print help information
```

## 不変条件

- I1: コンパイル可能な単一 `.emet` ファイルおよび `emet.toml` プロジェクトに対して `emet check` は終了コード `0` を返し、出力ディレクトリや作業ツリーに一切の成果物ファイルを作らない。
- I2: 構文・型・効果・パターンのいずれかにエラーがある入力、または非整合な `--target` / `--emit` に対しては終了コード `1`（引数誤りは `2`）と診断を返し、ファイルを作成しない。
- I3: `emet help check` と `emet check --help` が一致し、`GLOBAL_HELP` に `check` が含まれる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 正常な `.emet` または `emet.toml` プロジェクトに `emet check` | 終了コード `0`、成果物ファイル生成なし | I1 |
| 型エラーを含む `.emet` に `emet check --format json` | 終了コード `1`、JSON 診断行を `stderr` へ出力 | I2 |
| `emet check --target aarch64-apple-darwin --emit wasm` | 終了コード `1`（ターゲット不整合診断） | I2 |
| `emet help check` と `emet check --help` | 同一ヘルプ文面・終了コード `0` | I3 |

## 受けいれ条件

- A1: `tests/adr0101.rs`、`tests/adr0006.rs`、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、および PR CI が通過する。

## テスト設計

- `tests/adr0101.rs` に `adr0101_i1_check_passes_without_writing_artifacts`、`adr0101_i2_check_reports_compile_and_target_errors`、および `adr0101_i3_check_help_and_json_format` を追加する。
- `tests/adr0006.rs` のサブコマンドヘルプ検査に `check` を追加する。

## トレードオフ

- 型検査だけでなく `mCore` および `mcore-ir` 降下まで通すため、`emet lint` では拾えない降下時制約エラーも検出できつつ、最も重い `mimoid` 機械語/Wasm 生成を省略して高速に判定できる。

## 参考文献

- [ADR 0006: CLI サブコマンド体系と終了コード規約](0006-evaluator-to-compiler-transition-cli-and-verification.md)
