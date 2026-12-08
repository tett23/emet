# emet のロードマップ

この文書は、`emet` にまだ無い項目、手作業の確かめが残っている項目、決まっていない事項、および課題にしなかった事項をまとめる。
現在の振る舞いは [仕様書（`docs/specifications.md`）](specifications.md) に書き、この文書には書かない。
「扱う事項」の節に載る項目は、どれも今の `emet` にはまだ無い。
どの項目も、着手するときに ADR（`docs/adr/`）を作成する。
`accepted-pending` または `superseded-pending` の ADR がある項目には「（未実装）」と書き、その ADR へリンクする。
実装を終えたら、その項目をこの文書から消し、振る舞いを `docs/specifications.md` に書く。

## リリースの予定

現在は基礎仕様の実装を終えた段階であり、v1 および FFI 対応を含む v2 のリリース時期は未定である。
これは今の時点の計画であり、今後の ADR と仕様策定の進展によって変わりうる。

## 扱う事項

項目は、上から順に実装できるように並べる。
ほかの項目に依る項目は、その項目の後に置く。

### 言語ツール（formatter、linter、および LSP）

- **ロスレス CST フォーマッタの完全化（未実装）**：[ADR 0019](adr/0019-lossless-cst-formatter-and-layout-completion.md) に基づき、非欠落トークン表現と CST 共有、構造改行と `type` 別名効果行整列、`case` 字下げ解除、出力 AST 自己検証、および `formal/Fmt.lean` を実装する。
- **スコープ解決リンタの完全化（未実装）**：[ADR 0020](adr/0020-scope-resolved-linter-and-package-analysis.md) に基づき、共通レキシカルスコープ解決、`E07101` および `E07102` の厳密化、未使用プライベート最上位宣言 `E07103`、ならびに `emet.toml` プロジェクト横断 lint を実装する。
- **LSP の全機能実装とワークスペース統合（未実装）**：[ADR 0021](adr/0021-lsp-full-features-workspace-and-utf16.md) に基づき、UTF-16 位置変換と `formal/LspUtf16.lean`、増分同期、セマンティックトークン、階層アウトライン、補完、コード整形連携、局所型ホバー、定義と型定義、参照検索、スコープ対応リネーム、および `E07102` コードアクションを実装する。

### 対話環境、ランタイム効果、および内蔵ビルド

- **REPL の対話支援と欠落ホストエフェクト実装（未実装）**：[ADR 0022](adr/0022-repl-completion-imports-and-missing-host-effects.md) に基づき、REPL の `--import-root` 解決、シグネチャ付き複数行宣言の空行確定、Tab 補完、`--allow-effect`、ならびに `RuntimeHostHandler` の `Console.readLine` および `Exit.exitWith` を実装する。
- **内蔵ビルド経路のパッケージ統合とターゲット境界明確化（未実装）**：[ADR 0023](adr/0023-builtin-package-wasm-build-and-target-boundaries.md) に基づき、内蔵 `--emit wasm` への `emet.toml` 統合（`build_package_wasm`）、`wasm32-wasip1` の flavor 分岐、ならびに外部ドライバなしの内蔵ネイティブターゲットおよび `wasm32-wasip2` 拒否境界を実装する。

### 組み込みライブラリと他言語接続

- **Golem 組み込み向けライブラリ API と C ABI（未実装）**：[ADR 0024](adr/0024-embeddable-library-api-vfs-and-golem-c-abi.md) に基づき、`SourceProvider`、`EmbedEngine`、`Value::HostOpaque`、`max_return_spread` と `E04107`、純粋 IDE クエリ API、ならびに `staticlib` および `cdylib` と `include/emet.h` を実装する。

### 形式検証（Lean 4 および TLA+）

- **Lean 4 によるコンパイラ全体の完全停止性証明**：`mCore` の有界最適化パスに関する停止性モデル（`formal/Termination.lean`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）を拡張し、全最適化パスおよび `mSSA` 降下全体の停止性を完全証明する。
- **TLA+ または Lean 4 によるマルチスレッド動作保証の完全証明**：並列テストスケジューラの TLA+ 仕様（`formal/TestScheduler.tla`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）をもとに、生成コードと並列ランタイム全体のデータ競合および決定性をモデル検査と証明で検証する。

## v2 で扱う事項（時期は未定）

- **FFI（Foreign Function Interface、他言語関数インタフェース）への対応**：v1 では libc 非依存および OpenSSL 非依存の自己完結ランタイムを維持して一般 FFI を持たず、v2 で外部言語（C ABI 等）との相互運用を行う FFI 機構を導入する。
導入にあたっては、Algebraic Effect による作用追跡、メモリ安全境界、およびマルチスレッド安全性（データ競合や停止性への影響分離）と両立する呼び出し規約を ADR で定める。

## 未決事項

- **`explain` 診断コードの先頭 2 桁割当**：`emet explain` の診断コードは `tett23/golem` とほぼ同じく `E` と 5 桁の数字を採る方針だが、先頭 2 桁のカテゴリ割当は言語と検査系の仕様がもうすこし固まった段階で決める（[emet CLI 仕様の提案](research/cli-specification-proposal.md)）。
- **テスト自動分割パラメータとワークスティーリングの不変条件**：微小テストの結合閾値や、TLA+ または Lean 4 で検証するワークスティーリングおよび並列スケジューラの不変条件は、しばらくテストランナーの実装と運用を進めて挙動を確かめた後に決める（[標準テストライブラリの仕様調査](research/testing-library-specification.md)）。
