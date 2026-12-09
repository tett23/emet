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

### `peg-hs` ライブラリ連携

- **`libpeghs` C ABI 統合とインプロセス解析（未実装）**：[ADR 0026](adr/0026-peg-hs-rc10-libpeghs-integration.md) に基づき、`dlopen` と任意 feature `peghs` の二経路による `libpeghs` C ABI バインディング、`LibPegHs` / `LoadedPegGrammar` API、`--libpeghs` / `LIBPEGHS` / `PEGHS_LIB_DIR` 解決、ならびに安全な `%import` 収集を実装する。

### コンパイラ統合とモジュール構文

- **`mimoid` 最新 PoC 追従と `MCOR` v2 拡張（未実装）**：[ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md) に基づき、`tett23/mimoid` 確定 `rev` 更新、`MimoidValType::Float64` の C ABI 対応、`MCOR` v2 拡張（フラグ `0x001F`、タグ `25..=29`、`PrimOp` `14..=58`）、相互再帰 `where` の `LetRec` 降下、`--link-mcor` および `EmbedEngine::link_and_compile_mcore_binaries`、ならびに `formal/McoreIr.lean` 定理拡張を実装する（`tett23/mimoid` の `origin/main` プッシュ後に着手する）。
- **空の取り込み構文 `import M ()` と `import "<path>" ()`（未実装）**：[ADR 0028](adr/0028-empty-import-syntax-and-semantics.md) に基づき、空の取り込み構文、`RelativePath` 解決と非公開非推移意味論、`E03009` 重複取り込みと `E03010` 矛盾取り込み診断、`E07101` 除外、ならびに `emet fmt` と LSP の整合を実装する。

### 形式検証（Lean 4 および TLA+）

- **Lean 4 によるコンパイラ全体の完全停止性証明**：`mCore` の有界最適化パスに関する停止性モデル（`formal/Termination.lean`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）を拡張し、全最適化パスおよび `mSSA` 降下全体の停止性を完全証明する。
- **TLA+ または Lean 4 によるマルチスレッド動作保証の完全証明**：並列テストスケジューラの TLA+ 仕様（`formal/TestScheduler.tla`、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）をもとに、生成コードと並列ランタイム全体のデータ競合および決定性をモデル検査と証明で検証する。

## v2 で扱う事項（時期は未定）

- **FFI（Foreign Function Interface、他言語関数インタフェース）への対応**：v1 では libc 非依存および OpenSSL 非依存の自己完結ランタイムを維持して一般 FFI を持たず、v2 で外部言語（C ABI 等）との相互運用を行う FFI 機構を導入する。
導入にあたっては、Algebraic Effect による作用追跡、メモリ安全境界、およびマルチスレッド安全性（データ競合や停止性への影響分離）と両立する呼び出し規約を ADR で定める。

## 未決事項

- **`explain` 診断コードの先頭 2 桁割当**：`emet explain` の診断コードは `tett23/golem` とほぼ同じく `E` と 5 桁の数字を採る方針だが、先頭 2 桁のカテゴリ割当は言語と検査系の仕様がもうすこし固まった段階で決める（[emet CLI 仕様の提案](research/cli-specification-proposal.md)）。
- **テスト自動分割パラメータとワークスティーリングの不変条件**：微小テストの結合閾値や、TLA+ または Lean 4 で検証するワークスティーリングおよび並列スケジューラの不変条件は、しばらくテストランナーの実装と運用を進めて挙動を確かめた後に決める（[標準テストライブラリの仕様調査](research/testing-library-specification.md)）。
