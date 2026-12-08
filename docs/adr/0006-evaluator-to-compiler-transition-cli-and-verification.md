# ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画

Status: superseded [{"part":"実装すること","by":["docs/adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md","docs/adr/0015-ci-formal-verification-and-nightly-issues.md","docs/adr/0016-emit-binary-mcore-ir.md","docs/adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md","docs/adr/0019-lossless-cst-formatter-and-layout-completion.md","docs/adr/0020-scope-resolved-linter-and-package-analysis.md","docs/adr/0021-lsp-full-features-workspace-and-utf16.md","docs/adr/0022-repl-completion-imports-and-missing-host-effects.md","docs/adr/0023-builtin-package-wasm-build-and-target-boundaries.md"],"kind":"supplement","note":"CIツールチェーン固定、夜間形式検証自動化、バイナリmcore-ir生成、peg-hs rc8 CBOR連携、formatterとlinterとLSPとREPLの完全化、および内蔵ビルド経路境界を追加"}]

## 文脈

`emet` は、言語仕様の意味論確認を早期に立ち上げる実行系、コンパイラバックエンドへの移行経路、開発者が日常的に使う統一 CLI（Command Line Interface、コマンドラインインターフェース）ツール、ならびにコンパイラ停止性と並列実行安全性の形式検証方針を統合する必要がある。
調査と方針決定により、AST JSON を入力とする木構造評価器を先に実装し、最小のコードがコンパイルできるようになった段階からコンパイル基盤への移行を始めることが決まった。

## 調査した事項

- `tett23/mimoid` の設計（[mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)）では、高レベル純粋 IR `mCore`（型付き ANF と Join Point、`TotalPure` / `PartialPure` / `ReadOnlyEffect` / `MutOrHostEffect` の 4 段階純粋性階層）、中レベル SSA IR `mSSA`（Perceus 参照カウントと FBIP: Functional But In-Place、64 ビットタグ付き整数ハイブリッド表現）、`TailCC` による TCO、および `ExactMetered` と `AggregatedMetered` の決定論的計量モードを提案し、`emetc` コンパイラドライバの生成を志向している。
- CLI 仕様案（[cli-specification-proposal.md](../research/cli-specification-proposal.md)）では、Rust ツールチェーンにならった単一バイナリ `emet` と八つの主要サブコマンド（`build`, `test`, `repl`, `lint`, `fmt`, `lsp`, `explain`, `help`）、終了コード三値体系（`0` 成功、`1` 検査および実行エラー、`2` CLI 引数や不正コード等）、ならびに `parsedPrefix` 方式による LSP 構文復旧を定義している。
- ロードマップ（[roadmap.md](../roadmap.md)）の形式検証計画では、コンパイラの停止性保証を Lean 4 で証明し、コンパイラ、生成コード、およびランタイムのマルチスレッド動作保証を TLA+ または Lean 4 のうち適した手法で証明する方針を定めている。

## 実装すること

1. **段階実行と移行ゲート**：
   - 第 1 段階として `tett23/peg-hs` rc7 出力の AST JSON を入力とする Rust 製木構造評価器を実装し、[ADR 0001](0001-language-core-syntax-and-evaluation.md)、[ADR 0003](0003-type-system-hkt-dependent-refinements.md)、および [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) の意味論を検証する。
   - 最小の Emet コード（基本数値、関数呼び出し、末尾再帰、代数データ型等）がコンパイル可能になった段階から、木構造評価器を参照オラクルとして差動比較（Differential Testing）しながらコンパイル基盤（`emetc`、`mCore`、`mSSA`、WebAssembly やネイティブ生成）へ順次移行する。
2. **`emet` CLI サブコマンド群の統一方針**：
   - 単一バイナリ `emet` の配下に `build`、`test`（`test timings` 含む）、`repl`、`lint`、`fmt`（`--check` 対応）、`lsp`（JSON-RPC 2.0 および `parsedPrefix` 復旧）、`explain`、および `help` を構成する。
   - 終了コードは `0`（成功）、`1`（コンパイル、型、lint、未整形、テスト、および評価エラー）、`2`（CLI 引数誤り、`explain` 不正コード、構成解決エラー）の三値に統一する。
   - すべての診断出力は [ADR 0005](0005-diagnostic-principles-and-explain.md) に従う。
3. **形式検証の接続基盤**：
   - 中間表現および最適化パスについて、有限入力に対する停止性を Lean 4 で形式検証できる構造で設計する。
   - 並列コンパイルおよび並列ランタイム（[ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) のテスト実行器を含む）の共有状態とロック規則を、TLA+ または Lean 4 でモデル検査と証明を行える境界として分離する。

## 実装しないこと

- 木構造評価器とコンパイルバックエンドが食い違う意味論を許すこと。
- 複数バイナリへのバラバラな CLI 分散（`emet` 単一コマンドへ集約する）。

## 不変条件

- I1: 移行対象に含まれるすべてのプログラムに対し、木構造評価器の出力値（および実行時エラー種別）とコンパイル済み成果物の出力は一致する。
- I2: `emet fmt` はロスレス CST に基づき意味とコメントを保持し、任意の整形済み入力に対して冪等（`fmt(fmt(x)) == fmt(x)`）である。
- I3: CLI の全サブコマンドは契約どおり終了コード `0`、`1`、`2` のいずれかを返し、生成結果（標準出力）と診断（標準エラー出力）を混在させない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 最小移行対象コード（末尾再帰と代数データ型を含む） | 木構造評価器とコンパイル結果の出力が完全に一致する | I1 |
| コメントと意図した空行を含むソースを `emet fmt` へ 2 回通す | 1 回目と 2 回目の出力バイト列が一致し AST も変化しない | I2 |
| `emet fmt --check` に未整形ファイルを渡す | 標準出力へコードを書かず終了コード 1 を返す | I3 |
| 未知サブコマンドまたは不正フラグを渡す | 診断を標準エラー出力へ出し終了コード 2 で終了する | I3 |
| 純粋エフェクト外の操作を無許可で `emet repl` へ入力 | 制限エラーを報告し評価プロセスを停止せず継続できる | I3 |

## 受けいれ条件

- A1: AST JSON を入力とする木構造評価器が動作し、最小コードがコンパイル可能になった時点でコンパイル経路との差動比較テストが自動実行される。
- A2: `build`、`test`、`repl`、`lint`、`fmt`、`lsp`、`explain`、`help` の CLI ディスパッチと終了コード三値規約がテストを通過する。
- A3: Lean 4（停止性）および TLA+ または Lean 4（マルチスレッド安全性）による検証対象 IR および状態遷移モデル仕様が追跡可能である。

## テスト設計

- 単体テストおよび結合テストを以下の命名で実装する。
  - `ADR 0006 I1: 木構造評価器とコンパイル出力の差動テストが一致する`
  - `ADR 0006 I2: emet fmt がコメントと意味を保ち冪等に整形する`
  - `ADR 0006 I3: CLI 全サブコマンドが終了コード0と1と2および出力先分離を守る`
  - `ADR 0006 A1: 最小コンパイル対象サブセットで評価器とコンパイル経路が一致する`
  - `ADR 0006 A2: 全8サブコマンドの引数解析とヘルプ出力が通る`
  - `ADR 0006 A3: 形式検証対象モデルの境界条件がドキュメント化され追跡できる`

## トレードオフ

- 最初からコンパイルバックエンドのみを作るのに比べ、木構造評価器を先行実装する分の開発量は増えるが、型検査器と意味論の仕様検証を高速に回しつつコンパイルバックエンド移行時の正確な参照オラクルを得られる。
- 最小コードがコンパイル可能になった早期段階から移行を並行させることで、バックエンド固有の要件（Perceus 借用やエフェクト低下）の設計フィードバックを早く回収できる。

## 参考文献

- [mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)
- [cli-specification-proposal.md](../research/cli-specification-proposal.md)
- [roadmap.md](../roadmap.md)
- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0005](0005-diagnostic-principles-and-explain.md)
- [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)
