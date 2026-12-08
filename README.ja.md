# emet

[![Docs](https://github.com/tett23/emet/actions/workflows/docs.yml/badge.svg)](https://github.com/tett23/emet/actions/workflows/docs.yml)

`emet` は、Rust で実装する Haskell ライクな関数型プログラミング言語である。

[English README](README.md)

英語版が正である。
README.ja.md はその日本語訳である。

## 状態

現在は初期の[言語仕様書](docs/specifications.md)と基礎 ADR（`docs/adr/` 配下、現在は採択済み未実装の `accepted-pending`）を採択し、言語処理系の実装を控えた段階である。
実装計画と未決事項は [docs/roadmap.md](docs/roadmap.md) で管理し、既存リポジトリから抽出した調査資料と設計提案は `docs/research/` に置いている。

- [tett23/golem における Emet 言語仕様の抽出](docs/research/golem-emet-specification.md)
- [tett23/mimoid における Emet 拡張仕様とバックエンド要件の抽出](docs/research/mimoid-emet-extensions-and-backend.md)
- [Emet 言語仕様の提案](docs/research/language-specification-proposal.md)
- [emet CLI 仕様の提案](docs/research/cli-specification-proposal.md)
- [標準ライブラリの仕様調査（Haskell 準拠 API と Go 準拠の libc 非依存および OpenSSL 非依存基盤）](docs/research/standard-library-specification.md)
- [標準テストライブラリの仕様調査（Haskell テストライブラリ群の統合と過去ログ最適化並列ランナー）](docs/research/testing-library-specification.md)

CST と AST の取得には [tett23/peg-hs](https://github.com/tett23/peg-hs) を用いる予定であり、現在 rc7 のリリース準備中で、rc7 が JSON 出力に対応した後にまず AST JSON を入力として Rust 製の木構造評価器を実装し、最小のコードがコンパイルできるようになった段階からコンパイル基盤へ段階移行する計画である。
また、コンパイラ停止性の証明には Lean 4 を、マルチスレッド動作保証の証明には TLA+ または Lean 4 を用いる計画をロードマップに加えている。

## 概要

Emet は、組版システム [tett23/golem](https://github.com/tett23/golem) の内部で純粋関数型の拡張言語として生まれた。
本プロジェクトでは、Emet を切り出して独立した Haskell ライクのプログラミング言語として Rust で実装および発展させることを目指す。

初期の Emet 仕様から引き継ぐ主な特徴は、次のとおりである。

- **字下げに依存しない構文**：オフサイドルールやセミコロンを持たず、改行によって宣言、`where` の束縛、および `case` の分岐を区切る。
- **静的型検査、Hindley-Milner 型推論、高階カインド、GADTs、および依存精製型**：最上位の型シグネチャを必須としつつ局所束縛の型を推論し、型クラス、高階カインド多相（HKT）、および GADTs を採用するとともに、依存型、精製型、および `assume` を最初から導入する。
- **Rust 準拠のプロジェクト構成、可視性、およびモジュール解決**：`emet.toml` を起点に Rust に合わせたモジュール解決と `pub` 可視性制御を行い、モジュール間の循環参照はコンパイル時エラーとする。
- **決定的な一括診断（`tett23/golem` の設計原則）**：1 つの原因に 1 つのエラーコードを対応づけ、ワーカー数や実行環境によらない diagnostics の決定性を保証し、派生エラーで水増しすることなく一回の実行で独立した全エラーを報告する（もぐらの数がわからないもぐら叩きをさせない）。
- **正格評価と `lazy` による明示的遅延評価**：関数の引数を既定で左から右へ正格に評価し、引数なしの `where` 束縛に加え、遅延評価したい箇所には明示的に `lazy` キーワードを付けて初回参照時評価およびメモ化（循環検出付き）を行う。
- **Koka 風の代数的エフェクト**：`IO` モナドと `unsafePerformIO` を持たず、副作用を関数型の矢印上の明示的エフェクト行（`<|e>` や `<E1 | e>`）で表し、対応するハンドラが定義されていないエフェクトはコンパイル時エラーとする。
- **網羅的パターンマッチと末尾呼び出し保証**：パターンの網羅性を静的に検査し、ループ構文の代わりに相互再帰を含む末尾呼び出し最適化を言語仕様として保証する。

## 予定している CLI

`emet` コマンドは `emet.toml` によるプロジェクト設定と Rust のツールチェーンにならったサブコマンド構成を採り、現段階では少なくとも次のサブコマンドを持つ予定である（[CLI 仕様の提案](docs/research/cli-specification-proposal.md) を参照）。

- `emet build`：`tett23/mimoid` が生成した `emetc` を用いて `.emet` ソースをビルドする。
- `emet test`：標準テスト、ゴールデンテスト、プロパティテスト、および `-- >>>` ドキュメントテストをバイナリ実行履歴最適化付きのマルチスレッドで実行し、`emet test timings` で人間可読形式および JSON 形式で確認できる。
- `emet repl`：対話的な評価セッションを起動する。
- `emet lint`：静的 lint 検査を実行する。
- `emet fmt`：ソースコードを損失なく整形する（`--check` に対応）。
- `emet lsp`：Language Server Protocol サーバーを起動する。
- `emet explain`：診断およびエラーコードの一覧や詳細解説を表示する。
- `emet help`：コマンドおよびサブコマンドのヘルプを表示する。

## 開発

[adr-guard](https://github.com/tett23/adr-guard) の v0.13.1 以降をインストールし、クローンごとに Git のフックを有効化する。
フックの設定はクローンごとに保存されるため、クローンした環境ごとに実行する。

```sh
cargo install --git https://github.com/tett23/adr-guard --tag v0.13.1
git config core.hooksPath .githooks
```

フックは手元で次の二つの規則を検査する。

- `.githooks/pre-commit` は `adr-guard` を使って、確定済みの ADR がステータス行とリンクを除いて書き換えられていないかと、ADR への参照にリンクが付いているかを確かめる。
- `.githooks/commit-msg` は、`README.md` を変えたコミットが同じコミット内で `README.ja.md` も更新しているかを確かめる。翻訳に影響しない変更では、コミットメッセージの最後の段落に `Translation-Unchanged: <理由>` を書く。

CI は現在、[Docs ワークフロー](.github/workflows/docs.yml) だけを実装しており、Rust のビルドやテストを行わずに ADR と文書の検査だけを実行する。
将来のビルド用ワークフローに向けて変更判定スクリプト（`scripts/ci/classify-changes.sh`）も用意しており、ルートの文書と標準の `docs/` 配下の文書だけを更新したときはビルドとテストを省略できる構成としている。

リポジトリのルートに Rust クレートの最小構成を用意しており、Cargo でプレースホルダのテストを実行できる。

```sh
cargo test --all-targets
```

## ライセンス

[MIT](LICENSE)
