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

### 形式検証（Lean 4 および TLA+）

- **Lean 4 によるコンパイラ全体の完全停止性証明**：`mCore` の有界最適化パスに関する停止性モデル（`formal/Termination.lean`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）を拡張し、全最適化パスおよび `mSSA` 降下全体の停止性を完全証明する。
- **TLA+ または Lean 4 によるマルチスレッド動作保証の完全証明**：並列テストスケジューラの TLA+ 仕様（`formal/TestScheduler.tla`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）をもとに、生成コードと並列ランタイム全体のデータ競合および決定性をモデル検査と証明で検証する。

### 言語基盤、標準ライブラリ、およびホスト組込

- **`wasm32-wasip1` 静的ライブラリ対応（未実装）**：外部クレートを追加せず `target_os = "wasi"` のプラットフォーム分岐を実装し、`cargo build --target wasm32-wasip1` で `libemet.a` を生成する（[ADR 0037](adr/0037-wasm32-wasip1-staticlib-support.md)）。
- **Golem 連携向け `List` および `String` 標準ライブラリ関数の追加（未実装）**：既存の `List.foldl` に加え、`List` および `String` の残り 10 関数（`List.at`、`List.isEmpty`、`List.range`、`String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、および `String.toNat`）を実装する（[ADR 0036](adr/0036-golem-stdlib-list-and-string-functions.md)）。
- **汎用宣言注釈と構造化 IDE 問い合わせ（未実装）**：[ADR 0032](adr/0032-host-command-exports-and-keyword-args.md) を置換し、汎用宣言注釈 `@ident(...)`、AST 上の `ImportItems` 保持、ならびに `"annotations"`、`"exports"`、および `"imports"` の CBOR 問い合わせを実装する（[ADR 0033](adr/0033-declaration-annotations-and-structured-ide-queries.md)）。
- **C ABI ホストモジュール登録、`$data` 定義元付与、および `explain` 公開（未実装）**：[include/emet.h](../include/emet.h) からのホストモジュール登録および関数呼び戻し、`$data.module` 出力、ならびに `emet_explain_cbor` を実装する（[ADR 0034](adr/0034-c-abi-host-module-data-origin-and-explain.md)）。
- **取り込み解決、網羅性検査、およびロード時 `allowed_effects` 検査（未実装）**：外部 `data` 網羅性、別モジュール内取り込み解決、明示 `import` とローカル定義の衝突診断、閉包検査設定 `closure_only`、ならびにロード時 `E04010` 拒否を実装する（[ADR 0035](adr/0035-module-imports-exhaustiveness-and-load-time-effects.md)）。

## v2 で扱う事項（時期は未定）

- **FFI（Foreign Function Interface、他言語関数インタフェース）への対応**：v1 では libc 非依存および OpenSSL 非依存の自己完結ランタイムを維持して一般 FFI を持たず、v2 で外部言語（C ABI 等）との相互運用を行う FFI 機構を導入する。
導入にあたっては、Algebraic Effect による作用追跡、メモリ安全境界、およびマルチスレッド安全性（データ競合や停止性への影響分離）と両立する呼び出し規約を ADR で定める。

## 手で確かめる項目

- **分割およびキャッシュ化後の PR CI 所要時間（300 s 以下）の実測確認**：[ADR 0030](adr/0030-lsp-and-ci-performance-budgets.md) の実装後、プルリクエスト上で [CI ワークフロー](../.github/workflows/ci.yml) および [Budget CI ワークフロー](../.github/workflows/budget-ci.yml) を実行し、非ドキュメント変更 PR のクリティカルパス所要時間の第 95 百分位が `300` s 以下であることを GitHub Actions の実行ログで確認する。

## 未決事項

- **`explain` 診断コードの先頭 2 桁割当**：`emet explain` の診断コードは `tett23/golem` とほぼ同じく `E` と 5 桁の数字を採る方針だが、先頭 2 桁のカテゴリ割当は言語と検査系の仕様がもうすこし固まった段階で決める（[emet CLI 仕様の提案](research/cli-specification-proposal.md)）。
- **テスト自動分割パラメータとワークスティーリングの不変条件**：微小テストの結合閾値や、TLA+ または Lean 4 で検証するワークスティーリングおよび並列スケジューラの不変条件は、しばらくテストランナーの実装と運用を進めて挙動を確かめた後に決める（[標準テストライブラリの仕様調査](research/testing-library-specification.md)）。
