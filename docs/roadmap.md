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

Emet の特徴的な機能（売り）として、GHC ランタイム（`hs_init`）に依存せずに無拡張の Haskell 2010 モジュールを直接 `import` し、Scala と Java のように共通 `MCOR` 上で相互運用・相互再帰できる連携機能を追加する（詳細は [調査報告（2026-12-18）](research/2026-12-18-haskell-import-feasibility-and-roadmap.md) を参照）。

- **`mimoid-hs` 基盤修正と `TypeInfo`・透過的 thunk 境界の整備**：[ADR 0071](adr/0071-embed-the-parser-compiled-by-mimoid.md)（未実装）のブロッカーである `mimoid` 側の `unescape_string`（`\969` 等の Unicode 10 進エスケープ対応）およびネイティブスタック消費を解消し、`tett23/mimoid` `ADR 0118` で多相 `TypeInfo` 出力・無拡張検証・外部シンボル注入を実装する。
- **無拡張 Haskell モジュールの直接 `import`・透過的 thunk・相互再帰**：`emet.toml` から Haskell 2010 モジュール（`BASE_LIBRARY` および `Eq` / `Ord` / `Show` / `Enum` / `Bounded` の自動導出を含む）を原則型注釈なしで取り込み、境界では透過的 thunk ラッパーによって遅延評価・無限構造をそのまま扱い、2 パス解決で Emet ⇄ Haskell 間の相互再帰を実現する。
- **境界注釈・診断統合と `README` への反映**：エフェクト行（`<Eff>`）や線形多重度（`%1`）を明示したい場合のための任意境界注釈とエラー位置マッピングを整え、完全実装の完了後に `README.md`・`README.ja.md` および `docs/specifications.md` へ反映する。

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

