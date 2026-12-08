# emet のロードマップ

この文書は、`emet` にまだ無い項目、手作業の確かめが残っている項目、決まっていない事項、および課題にしなかった事項をまとめる。
現在の振る舞いは [仕様書（`docs/specifications.md`）](specifications.md) に書き、この文書には書かない。
「扱う事項」の節に載る項目は、どれも今の `emet` にはまだ無い。
どの項目も、着手するときに ADR（`docs/adr/`）を作成する。
`accepted-pending` または `superseded-pending` の ADR がある項目には「（未実装）」と書き、その ADR へリンクする。
実装を終えたら、その項目をこの文書から消し、振る舞いを `docs/specifications.md` に書く。

## リリースの予定

現在はリポジトリの立ち上げと v1 向けの仕様策定の段階であり、v1 および FFI 対応を含む v2 のリリース時期は未定である。
これは今の時点の計画であり、今後の ADR と仕様策定の進展によって変わりうる。

## 扱う事項

項目は、上から順に実装できるように並べる。
ほかの項目に依る項目は、その項目の後に置く。

### フロントエンドとパーサ

- **`peg-hs` による AST と CST の JSON 取得**（未実装、[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）：CST（具象構文木）と AST（抽象構文木）の取得には `peg-hs` を用いる。`peg-hs` は現在 rc7 のリリース準備中であり（`tett23/peg-hs ADR 0105`、`accepted-pending`）、リリース後はまず `peg-hs` が出力する AST JSON をフロントエンド入力として接続し、CST JSON は整形やエディタ支援へ順次活用する。

### コア言語、評価器、標準ライブラリ、および CLI

- **木構造評価器と言語核の実装**（未実装、[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)、[ADR 0003](adr/0003-type-system-hkt-dependent-refinements.md)、[ADR 0004](adr/0004-algebraic-effects-and-open-row-syntax.md)、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）：[仕様書](specifications.md) および採択済み ADR をもとに、初期実行系として Rust 製の木構造評価器を実装し、最小のコードがコンパイルできるようになった段階からコンパイル基盤への移行を始める。
言語核には、字句および改行区切り構文、正格評価を基本とした `where` および `lazy` キーワードによる明示的遅延評価、高階カインド（HKT）と GADTs を採用した型システム（`Nat <: Int <: Rat` と型クラス）、最初から基礎として導入する依存型と精製型および `assume`、Rust 準拠のモジュール解決と `pub` 可視性制御（循環参照はコンパイル時エラー）、ならびに `IO` と `unsafePerformIO` を廃した Koka 風 Algebraic Effect（`<|e>` と `<E1 | e>` による開放行変数明示記法と未処理エフェクトのコンパイル時エラー検査）を実装する。
- **Haskell 準拠の標準ライブラリの実装**（未実装、[ADR 0007](adr/0007-standard-library-and-independent-runtime.md)）：[標準ライブラリの仕様調査](research/standard-library-specification.md) および [ADR 0007](adr/0007-standard-library-and-independent-runtime.md) に基づき、基本的には Haskell 標準ライブラリを踏襲して取り込み、使いながら収録範囲を調整する。
- **libc 非依存および OpenSSL 非依存のランタイム基盤の実装**（未実装、[ADR 0007](adr/0007-standard-library-and-independent-runtime.md)）：[標準ライブラリの仕様調査](research/standard-library-specification.md) および [ADR 0007](adr/0007-standard-library-and-independent-runtime.md) に基づき、Go 標準ライブラリのコードとテストを手本として、システムコール直叩きの OS 境界、pure Rust の DNS リゾルバ、暗号プリミティブ、TLS、および X.509 検証を実装する。
- **`emet` CLI と `emet.toml` の実装**（未実装、[ADR 0002](adr/0002-project-manifest-and-module-resolution.md)、[ADR 0005](adr/0005-diagnostic-principles-and-explain.md)、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）：[emet CLI 仕様の提案](research/cli-specification-proposal.md) および採択済み ADR をもとに、Rust に合わせたプロジェクト設定ファイル `emet.toml` とモジュール解決（循環参照のコンパイル時エラーを含む）、ならびに `tett23/golem` にならった診断三原則（1 つの原因に 1 つのエラーコード、diagnostics の決定性、および一回の実行で独立した誤りを派生エラーで水増しせずすべて報告する設計）を導入し、`emet build`（`tett23/mimoid` が生成する `emetc` によるビルド）、`emet test`（バイナリタイミングログ＋人間可読および JSON 出力コマンド付きの並列実行）、`emet repl`、`emet lint`、`emet fmt`、`emet lsp`、`emet explain`（`E` と 5 桁の数字コード）、および `emet help` を実装する。
- **標準テストライブラリと並列最適化ランナーの実装**（未実装、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）：[標準テストライブラリの仕様調査](research/testing-library-specification.md) および [ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md) に基づき、`tasty`、`tasty-golden`、`HUnit`、`Hspec`、`QuickCheck`、`Hedgehog`、`SmallCheck`、`LeanCheck`、および `doctest`（`-- >>>`）の要素を本体ツールチェーンへ統合し、案 A＋サンドボックス型のエフェクト許容規則、わかりやすい `doctest` エラー表示、ならびに案 T2 のバイナリタイミングログと可読出力コマンドを備える `emet test` ランナーを実装する。

### 形式検証（Lean 4 および TLA+）

- **Lean によるコンパイラ停止性の証明**（未実装、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）：コンパイラおよびその変換と最適化パスが、有限の入力に対して無限ループせず必ず停止することを Lean 4 で証明する。
- **TLA+ または Lean 4 によるマルチスレッドでの動作保証の証明**（未実装、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）：コンパイラ、生成コード、およびランタイムにおけるマルチスレッド動作が、データ競合や非決定性を起こさず安全に振る舞うことを、TLA+ または Lean 4 のうち都合のよい手法で証明する。

## v2 で扱う事項（時期は未定）

- **FFI（Foreign Function Interface、他言語関数インタフェース）への対応**：v1 では libc 非依存および OpenSSL 非依存の自己完結ランタイムを維持して一般 FFI を持たず、v2 で外部言語（C ABI 等）との相互運用を行う FFI 機構を導入する。
導入にあたっては、Algebraic Effect による作用追跡、メモリ安全境界、およびマルチスレッド安全性（データ競合や停止性への影響分離）と両立する呼び出し規約を ADR で定める。

## 未決事項

- **`explain` 診断コードの先頭 2 桁割当**：`emet explain` の診断コードは `tett23/golem` とほぼ同じく `E` と 5 桁の数字を採る方針だが、先頭 2 桁のカテゴリ割当は言語と検査系の仕様がもう少し固まった段階で決める（[emet CLI 仕様の提案](research/cli-specification-proposal.md)）。
- **テスト自動分割パラメータとワークスティーリングの不変条件**：微小テストの結合閾値や、TLA+ または Lean 4 で検証するワークスティーリングおよび並列スケジューラの不変条件は、しばらくテストランナーの実装と運用を進めて挙動を確かめた後に決める（[標準テストライブラリの仕様調査](research/testing-library-specification.md)）。
