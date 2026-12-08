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

- **`peg-hs` による CST と AST の JSON 取得**：CST（具象構文木）と AST（抽象構文木）の取得には `peg-hs` を用いる。`peg-hs` は現在 rc7 のリリース準備中であり（`tett23/peg-hs ADR 0105`、`accepted-pending`）、リリース後に `peg-hs` から CST と AST を JSON として取得して Rust 側のフロントエンドへ接続する。

### コア言語と CLI

- **言語仕様の確定と実装**：[Emet 言語仕様の提案](research/language-specification-proposal.md) および [標準ライブラリの仕様調査](research/standard-library-specification.md) をもとに、字句および改行区切り構文、型システム（`Nat <: Int <: Rat`、型クラス、段階的な依存型と精製型）、Koka 風エフェクト行と Algebraic Effect、評価器、および Haskell 準拠の標準ライブラリを ADR ごとに定めて実装する。
- **libc 非依存および OpenSSL 非依存のランタイム基盤の実装**：[標準ライブラリの仕様調査](research/standard-library-specification.md) に基づき、Go 標準ライブラリのコードとテストを手本として、システムコール直叩きの OS 境界、pure Rust の DNS リゾルバ、暗号プリミティブ、TLS、および X.509 検証を ADR ごとに実装する。
- **`emet` CLI ツールチェーンの実装**：[emet CLI 仕様の提案](research/cli-specification-proposal.md) をもとに、`emet build`（`tett23/mimoid` が生成する `emetc` によるビルド）、`emet repl`、`emet lint`、`emet fmt`、`emet lsp`、および `emet help` を含む CLI を実装する。

### 形式検証（Lean 4）

- **Lean によるコンパイラ停止性の証明**：コンパイラおよびその変換と最適化パスが、有限の入力に対して無限ループせず必ず停止することを Lean 4 で証明する。
- **Lean によるマルチスレッドでの動作保証の証明**：コンパイラ、生成コード、およびランタイムにおけるマルチスレッド動作が、データ競合や非決定性を起こさず安全に振る舞うことを Lean 4 で証明する。

## 未決事項

- **エフェクト行変数の記法と高階カインドの扱い**：一階カインドにとどめて `e String` の省略記法を維持するか、`<e>` などの明示記法に統一して高階カインド型クラスを許すかが決まっていない（[Emet 言語仕様の提案](research/language-specification-proposal.md#今後-adr-で確定すべき論点)）。
- **コンパイル基盤と実行方式の選択**：初期段階から `tett23/mimoid` の `mCore` と `mSSA` および `emetc` を主経路とするか、参照用の木構造評価器を先に置くかが決まっていない（[Emet 言語仕様の提案](research/language-specification-proposal.md#今後-adr-で確定すべき論点)）。
- **`peg-hs` の CST と AST の JSON 利用形態**：`peg-hs` rc7 が自動生成する AST JSON をそのままフロントエンド入力にするか、アクション JSON 出力または CST からの独自変換を併用するかが決まっていない（[Emet 言語仕様の提案](research/language-specification-proposal.md#今後-adr-で確定すべき論点)）。
- **標準ライブラリの収録範囲とエフェクト統合方針**：`IO` と `unsafePerformIO` を廃止して Algebraic Effect（未処理エフェクトのコンパイル時エラー検査を含む）へ統一したうえで、Haskell `base` のどのモジュールと型クラスを初期収録するかが決まっていない（[標準ライブラリの仕様調査](research/standard-library-specification.md#今後-adr-で確定すべき論点)）。
- **プロジェクト設定ファイルと CLI 引数解析方針**：単一ファイルと相対 `import` のみから始めるか、`emet.toml` 相当の設定を導入するか、また CLI 引数パーサの外部クレート利用方針が決まっていない（[emet CLI 仕様の提案](research/cli-specification-proposal.md#今後-adr-で確定すべき論点)）。
