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

### 標準ライブラリおよびテスト基盤

- **依存型および精製型統合テスト基盤と PBT の拡充（未実装）**：`tasty`、`tasty-golden`、および `falsify` 準拠の `SampleTree` 内部統合縮小、`Selective`、`Range a`、高階関数生成 `Fun`（`:->`）、`Property` エフェクト行、LIA 精製型および GADT からの生成器導出、`IsTest` / `Ingredient` / `localOption` / 遅延 `WithResource` / `Golden --accept`、`StateMachine` ブリッジを標準テストライブラリへ導入する（[ADR 0084](adr/0084-tasty-falsify-dependent-pbt-and-test-framework.md)、[調査報告](research/2026-12-16-tasty-falsify-dependent-pbt-and-test-libraries.md)）。
- **`containers` 平衡木化、配列、エフェクトベース可変配列、依存型コレクションの拡充（未実装）**：`Map` / `Set` の O(log n) 平衡木置換と `IntMap` / `IntSet` / `Sequence` / `Tree` / `Graph` の追加、`Ix` と `Array` / `DenseArray`、代数的エフェクトによる `ST` / `STArray` / `MutArray`、依存型コレクション `Vec` / `Fin` / `Proxy` / `EqType` を標準ライブラリへ追加する（[ADR 0085](adr/0085-containers-arrays-and-effectful-mutable-collections.md)）。

### 形式検証（Lean 4 および TLA+）

- **Lean 4 によるコンパイラ全体の完全停止性証明**：`mCore` の有界最適化パスに関する停止性モデル（`formal/Termination.lean`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）を拡張し、全最適化パスおよび `mSSA` 降下全体の停止性を完全証明する。
- **TLA+ または Lean 4 によるマルチスレッド動作保証の完全証明**：並列テストスケジューラの TLA+ 仕様（`formal/TestScheduler.tla`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）をもとに、生成コードと並列ランタイム全体のデータ競合および決定性をモデル検査と証明で検証する。

## v2 で扱う事項（時期は未定）

- **FFI（Foreign Function Interface、他言語関数インタフェース）への対応**：v1 では libc 非依存および OpenSSL 非依存の自己完結ランタイムを維持して一般 FFI を持たず、v2 で外部言語（C ABI 等）との相互運用を行う FFI 機構を導入する。
導入にあたっては、Algebraic Effect による作用追跡、メモリ安全境界、およびマルチスレッド安全性（データ競合や停止性への影響分離）と両立する呼び出し規約を ADR で定める。

## 手で確かめる項目

- **分割およびキャッシュ化後の PR CI 所要時間（300 s 以下）の実測確認**：[ADR 0030](adr/0030-lsp-and-ci-performance-budgets.md) の実装後、プルリクエスト上で [CI ワークフロー](../.github/workflows/ci.yml) および [Budget CI ワークフロー](../.github/workflows/budget-ci.yml) を実行し、非ドキュメント変更 PR のクリティカルパス所要時間の第 95 百分位が `300` s 以下であることを GitHub Actions の実行ログで確認する。

- **PR CI のクリティカルパスを短くする構成の比較**：[Emet ADR 0065](adr/0065-shorten-pr-ci-critical-path-jobs.md) と [Emet ADR 0066](adr/0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の構成は実装済みで、採否は Actions の計測で決める。
同じソースで現行構成と候補構成の組を10組以上実行し、クリティカルパスの p50 と最大、遅い方の結合テストジョブの p50 と最大を比べる（0065 の A1〜A6）。
採用後は、各ターゲットが一度ずつ実行されたこと、最初の `main` への push で `test` プロファイルのテストが通ること、非文書変更 PR の初回成功20件の p95 が `300` s 以下であることを確かめる（0065 の A7、A8）。
`Cargo.lock` を変えない PR の `rust-musl` で `Compiling mimoid` が出ずに保存のステップが走らないこと、採用後の最初の `main` への push で新しい鍵のキャッシュが保存されることも確かめる（0066 の A1、A2）。
結合テストの配分が 0065 の A5 を満たさなければ、重みの表を空にして名前順の偶奇に戻す。

## 未決事項

- **`explain` 診断コードの先頭 2 桁割当**：`emet explain` の診断コードは `tett23/golem` とほぼ同じく `E` と 5 桁の数字を採る方針だが、先頭 2 桁のカテゴリ割当は言語と検査系の仕様がもうすこし固まった段階で決める（[emet CLI 仕様の提案](research/cli-specification-proposal.md)）。
- **テスト自動分割パラメータとワークスティーリングの不変条件**：微小テストの結合閾値や、TLA+ または Lean 4 で検証するワークスティーリングおよび並列スケジューラの不変条件は、しばらくテストランナーの実装と運用を進めて挙動を確かめた後に決める（[標準テストライブラリの仕様調査](research/testing-library-specification.md)）。
