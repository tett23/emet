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

### 他言語連携（Haskell との相互運用）

- **`ADR 0071` 向けの `mimoid` 側テキストおよびスタック基盤修正**：[ADR 0071](adr/0071-embed-the-parser-compiled-by-mimoid.md)（未実装）のブロッカーである `mimoid` 側の `unescape_string`（`\969` 等の Unicode 10 進エスケープ対応）およびネイティブスタック消費を解消する。
- **任意境界注釈と Haskell ソース位置マッピング**：`lang = "haskell"` で取り込んだ関数にエフェクト行（`<Eff>`）や線形多重度（`%1`）を明示したい場合のための任意境界注釈と、Haskell ソース上の診断位置マッピングを追加する（詳細は [調査報告（2026-12-18）](research/2026-12-18-haskell-import-feasibility-and-roadmap.md) を参照）。

### 性能目標（GHC 比較）

- **`peg-hs` および `golem` の実行性能で GHC を上回る**：`lang = "haskell"` 連携（[ADR 0103](adr/0103-import-haskell-modules-via-mimoid.md)、[ADR 0115](adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md)）で取り込んだ `peg-hs` および `golem` を Emet / `mimoid` 経由でビルドし、最終的には同じ入力に対する実行速度で GHC ビルドを上回ることを目標とする。
  - 先行する `peg-hs` 取り込み完了後に、GHC ビルドと Emet / `mimoid` ビルドの同一入力ベンチマークを `docs/benchmarks/` に記録し、律速箇所ごとの最適化と性能予算を ADR（および `docs/budgets.md`）として定める。

### 形式検証（Lean 4 および TLA+）

- **Lean 4 によるコンパイラ全体の完全停止性証明**：`mCore` の有界最適化パスに関する停止性モデル（`formal/Termination.lean`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）を拡張し、全最適化パスおよび `mSSA` 降下全体の停止性を完全証明する。
- **TLA+ または Lean 4 によるマルチスレッド動作保証の完全証明**：並列テストスケジューラの TLA+ 仕様（`formal/TestScheduler.tla`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）をもとに、生成コードと並列ランタイム全体のデータ競合および決定性をモデル検査と証明で検証する。

- **Haskell の値を参照する場所のコードを小さくすること**：一度だけ評価する値（[ADR 0159](adr/0159-evaluate-imported-haskell-values-once.md)）を参照する場所ごとに、ネイティブでは置き場所の準備のコードが並ぶ。
このコードを一つの関数にまとめる。mimoid の変更が要る。
着手は言語の機能の実装が済んだ後とし、大きさの上限の値はその時の ADR で決める（[ADR 0170](adr/0170-record-the-size-of-shared-haskell-values.md)）。

## `where` の束縛の評価で、mimoid の変更を待つもの

コンパイルしたコードで `where` の 0 引数束縛を使うときに評価する決まりのうち、次の二つは mimoid の変更を待つ（[ADR 0189](adr/0189-evaluate-where-bindings-when-requested-in-compiled-code.md)）。
mimoid の版を上げるときに、次の例を `tests/adr0189.rs` に足し、木構造の評価器、ネイティブの既定と `--no-opt`、wasm で確かめる。

- `perform` を使う束縛を、最初に使う位置の handler の下で実行する。`n = perform Src.get 1` のとき、`1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)` は `n` を使わないので、`resume` しない handler でも 8 になる。`handle (n + 1) with { Src.get a -> resume 50 }` の `n` は、内側の handler が受ける。
- 条件を通して使わない引数に渡した束縛の失敗を、最適化で消さない。`n = div 1 0` のとき、`k 7 (1 > 0 ? n : 0)` は 0 除算で止まる。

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

