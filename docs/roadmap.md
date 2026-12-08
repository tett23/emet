# emet のロードマップ

この文書は、`emet` にまだ無い項目、手作業の確かめが残っている項目、決まっていない事項、および課題にしなかった事項をまとめる。
現在の振る舞いは今後整備する仕様書（`docs/specifications.md`）に書き、この文書には書かない。
「扱う事項」の節に載る項目は、どれも今の `emet` にはまだ無い。
どの項目も、着手するときに ADR（`docs/adr/`）を作成する。
`accepted-pending` または `superseded-pending` の ADR がある項目には「（未実装）」と書き、その ADR へリンクする。
実装を終えたら、その項目をこの文書から消し、振る舞いを `docs/specifications.md` に書く。

## リリースの予定

現在はリポジトリの立ち上げと仕様調査の段階であり、最初のリリース時期とバージョンの計画は未定である。
これは今の時点の計画であり、今後の ADR と仕様策定の進展によって変わりうる。

## 扱う事項

項目は、上から順に実装できるように並べる。
ほかの項目に依る項目は、その項目の後に置く。

### フロントエンドとパーサ

- **`peg-hs` による AST と CST の JSON 取得**：CST（具象構文木）と AST（抽象構文木）の取得には `peg-hs` を用いる。`peg-hs` は現在 rc7 のリリース準備中であり（`tett23/peg-hs ADR 0105`、`accepted-pending`）、リリース後はまず `peg-hs` が出力する AST JSON をフロントエンド入力として接続し、CST JSON は整形やエディタ支援へ順次活用する。

### コア言語、評価器、標準ライブラリ、および CLI

- **木構造評価器と言語核の実装**：[Emet 言語仕様の提案](research/language-specification-proposal.md) をもとに、初期実行系として Rust 製の木構造評価器を実装し、最小のコードがコンパイルできるようになった段階からコンパイル基盤への移行を始める。
言語核には、字句および改行区切り構文、高階カインド（HKT）を採用した型システム（`Nat <: Int <: Rat` と型クラス）、最初から基礎として導入する依存型と精製型および `assume`、Rust 準拠のモジュール解決（循環参照はコンパイル時エラー）、ならびに `IO` と `unsafePerformIO` を廃した Koka 風 Algebraic Effect（未処理エフェクトのコンパイル時エラー検査を含む）を ADR ごとに定めて実装する。
- **Haskell 準拠の標準ライブラリの実装**：[標準ライブラリの仕様調査](research/standard-library-specification.md) に基づき、基本的には Haskell 標準ライブラリを踏襲して取り込み、使いながら収録範囲を調整する。
- **libc 非依存および OpenSSL 非依存のランタイム基盤の実装**：[標準ライブラリの仕様調査](research/standard-library-specification.md) に基づき、Go 標準ライブラリのコードとテストを手本として、システムコール直叩きの OS 境界、pure Rust の DNS リゾルバ、暗号プリミティブ、TLS、および X.509 検証を ADR ごとに実装する。
- **`emet` CLI と `emet.toml` の実装**：[emet CLI 仕様の提案](research/cli-specification-proposal.md) をもとに、Rust に合わせたプロジェクト設定ファイル `emet.toml` とモジュール解決（循環参照のコンパイル時エラーを含む）を導入し、`emet build`（`tett23/mimoid` が生成する `emetc` によるビルド）、`emet test`（マルチスレッド実行と過去ログ最適化）、`emet repl`、`emet lint`、`emet fmt`、`emet lsp`、`emet explain`（`E` と 5 桁の数字コード）、および `emet help` を実装する。
- **標準テストライブラリと並列最適化ランナーの実装**：[標準テストライブラリの仕様調査](research/testing-library-specification.md) に基づき、`tasty`、`tasty-golden`、`HUnit`、`Hspec`、`QuickCheck`、`Hedgehog`、`SmallCheck`、`LeanCheck`、および `doctest`（`-- >>>`）の要素を Algebraic Effect の上に統合した標準テストライブラリと、過去実行ログに基づく自動負荷分割付き `emet test` ランナーを ADR ごとに実装する。

### 形式検証（Lean 4 および TLA+）

- **Lean によるコンパイラ停止性の証明**：コンパイラおよびその変換と最適化パスが、有限の入力に対して無限ループせず必ず停止することを Lean 4 で証明する。
- **TLA+ または Lean 4 によるマルチスレッドでの動作保証の証明**：コンパイラ、生成コード、およびランタイムにおけるマルチスレッド動作が、データ競合や非決定性を起こさず安全に振る舞うことを、TLA+ または Lean 4 のうち都合のよい手法で証明する。

## 未決事項

- **エフェクト行変数の明示記法**：高階カインド（HKT）の `f a` との衝突を避けるための具体的な記法（Koka 準拠 `<e>` 系や先頭縦棒 `<|e>` 系など）は未定であり、[Emet 言語仕様の提案](research/language-specification-proposal.md) の複数案から ADR で確定する。
- **テストにおけるエフェクト許容規則**：単体テストやプロパティテストと外部ホストエフェクトを型制約やサンドボックスハンドラでどこまで分離するかは未定であり、[標準テストライブラリの仕様調査](research/testing-library-specification.md) の複数案から ADR で確定する。
- **`test-timings` の保存形式と運用方針**：過去実行時間ログの保存場所、ファイル形式（JSON、バイナリ、または JSONL）、および EMA 更新と外れ値抑制の規則は未定であり、[標準テストライブラリの仕様調査](research/testing-library-specification.md) の複数案から ADR で確定する。
- **`explain` 診断コードの先頭 2 桁割当**：`emet explain` の診断コードは `tett23/golem` とほぼ同じく `E` と 5 桁の数字を採る方針だが、先頭 2 桁のカテゴリ割当は言語と検査系の仕様がもう少し固まった段階で決める（[emet CLI 仕様の提案](research/cli-specification-proposal.md)）。
