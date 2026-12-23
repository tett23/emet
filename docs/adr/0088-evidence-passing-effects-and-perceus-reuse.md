# ADR 0088: 代数的エフェクトの Evidence Passing 変換と Perceus 再利用最適化

Status: superseded [{"part":"「実装すること」の 1（代数的エフェクトの Generalized Evidence Passing）と、受けいれ条件 A1 とテスト設計の `adr0088_i1`、`adr0088_i3` が `evidence_passed_funcs` と `tail_resumptive_direct_calls` を確かめる部分","by":["docs/adr/0161-leave-effect-handlers-to-mimoid.md"],"kind":"replace"}]

## 文脈

現在の `emet` コンパイラ（[src/compiler/mcore.rs](../../src/compiler/mcore.rs) 521-667 行）は型クラス辞書に対して `evidence` 特殊化を備えているものの、代数的エフェクトの実行は動的なハンドラ探索を伴い、またヒープ値の寿命管理も最適化された再利用解析を持っていない。
一方、Koka は Generalized Evidence Passing によって行多相エフェクトを O(1) の evidence vector 参照へ変換し、Perceus（厳密参照カウントとコンパイル時再利用解析）および OCaml 5 の局所割当と一意性解析と同等の手法によって、GC 負荷や不要なヒープ確保を大幅に削減している。

本 ADR は 6 言語比較調査（[調査報告](https://github.com/tett23/mimoid/blob/main/docs/research/2026-12-16-six-languages-comparison.md)）に基づき、`mCore` および `mSSA` パイプラインへ代数的エフェクトの Evidence Passing 変換と Perceus 再利用最適化を導入する仕様を定める。

## 調査した事項

現行 `39ca02d` と Koka および OCaml 5 の研究資料を比較し、次の点を確認した。

- `src/compiler/mcore.rs` にはすでに型クラス用の `evidence_specs` 特殊化パイプラインがあり、エフェクト行変数 `| e` に対応する evidence vector を引き回す設計へ自然に拡張できる。
- [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) でハンドラによるサンク解放を修正したとおり、エフェクト捕捉と再開の境界における寿命管理を静的解析（Perceus / 局所割当）へ統合することで、安全性と性能を同時に高められる。

## 実装すること

### 1. 代数的エフェクトの Generalized Evidence Passing（`src/compiler/mcore.rs`, `src/compiler/mssa.rs`）

- エフェクト行変数 `<| e>` を含む関数に対し、ハンドラ配列を表す `EvidenceVector` 引数を自動挿入する Evidence Passing 変換パスを `mcore` 降下へ追加する。
- 単発再開（tail-resumptive）なエフェクト操作（例：`State`、`Reader`、`ST` 操作）を検出し、継続捕捉を行わない直接関数呼び出しへ最適化する。

### 2. Perceus 参照カウントおよびインプレース再利用解析

- `mcore` / `mssa` に厳密参照カウント挿入と drop-reuse 解析（同サイズの dead cell を直後のコンストラクタ確保へ再利用する `reuse` プリミティブ）を導入する。
- [ADR 0087](0087-qtt-multiplicities-and-dependent-pattern-extensions.md) の線形数量 `1`（一意性）と連携し、参照カウントが 1 と静的に保証される場合は分岐無しの無条件インプレース更新へ降下する。
- 非脱出の短命束縛に対する局所（スタック相当）割当パスを追加する。

## 実装しないこと

- 言語の意味論（ハンドラの評価順、未捕捉エフェクトの禁止、参照透過性）を変更する最適化。すべての最適化は意味論保存でなければならない。

## 不変条件

- I1: Evidence Passing および tail-resumptive 最適化後の実行結果が、元の評価器（`src/eval.rs`）と完全に一致する。
- I2: Perceus の参照カウントおよび再利用変換がダングリング参照や二重解放、リークを起こさず、既存 `formal/Termination.lean` の有界停止性を保つ。
- I3: エフェクト多用ベンチマークおよび通常のコンパイルとテストにおいてメモリ確保回数または実行時間が改善または同等以下であり、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算を満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `<State Int \| e>` を使うループと多相ハンドラの組み合わせ | Evidence Passing 後の出力が評価器と一致し、tail-resumptive で継続確保を省く | I1 |
| 平衡木 `Map.insert` やリスト `map` における Perceus 再利用パス | 同一セルの再利用が有効になり、元データの共有時は破壊的書き換えを起こさない | I2 |
| 全テストスイートと `wasm32-wasip1` ビルドおよび予算検証 | すべて通過し予算超過しない | I3 |

## 受けいれ条件

- A1: Generalized Evidence Passing と tail-resumptive 最適化が `mcore` / `mssa` で動作する。
- A2: Perceus 参照カウントと再利用解析、および非脱出局所割当が動作し、既存全テストおよび新規ベンチと回帰テストを通過する。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md) を更新し、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`wasm32-wasip1` ビルド、および予算検査が通過する。

## テスト設計

- `tests/adr0088.rs` に次のテストを先行追加して実装する。
  - `adr0088_i1_evidence_passing_and_tail_resumptive_semantics_parity`
  - `adr0088_i2_perceus_reuse_preserves_sharing_and_avoids_leaks`
  - `adr0088_i3_effect_benchmark_wasi_docs_and_budgets_preserved`

## トレードオフ

- `mcore` / `mssa` の最適化パスが増えるためコンパイル時コストはわずかに増すが、実行時のハンドラ探索とヒープ確保コストを大幅に削減できる。

## 参考文献

- [6 言語比較調査（tett23/mimoid）](https://github.com/tett23/mimoid/blob/main/docs/research/2026-12-16-six-languages-comparison.md)
- [ADR 0081: ハンドラで捨てられた評価中サンクの解放](0081-release-busy-thunks-dropped-by-handlers.md)
- Koka Papers (Generalized Evidence Passing for Effect Handlers, Perceus: Garbage Free Reference Counting with Reuse)
- OCaml 5 Research (Oxidizing OCaml with Modal Memory Management)
