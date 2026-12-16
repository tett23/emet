# ADR 0087: 数量型（QTT `0` / `1` / `ω`）と依存パターン照合拡張（`with` 抽象、`absurd`、`OrPatterns`）

Status: accepted-pending

## 文脈

現在の `emet` は GADT、LIA 精製型、および Maranget 網羅性検査（[src/pattern.rs](../../src/pattern.rs) 1-33, 673-789 行）を備えているが、Idris 2 の Quantitative Type Theory（QTT）のような束縛数量（`0`, `1`, `ω`）の追跡を持たない。
そのため、型レベルの依存インデックスを実行時に消去することの静的保証や、線形資源（ちょうど 1 回消費される配列やバッファハンドル）の型検査ができない。
また、パターン照合において Agda の `with` 抽象（中間式の値でゴールやコンテキストを一般化する依存分岐）、`absurd` パターン（`()` による到達不能コンストラクタの明示的棄却）、および GHC の `OrPatterns` が無く、複雑な依存型や GADT の分岐記述が冗長になる。

本 ADR は 6 言語比較調査（[調査報告](https://github.com/tett23/mimoid/blob/main/docs/research/2026-12-16-six-languages-comparison.md)）に基づき、数量型（QTT）と依存パターン照合拡張を導入する仕様を定める。

## 調査した事項

現行 `39ca02d` と Idris 2、Agda、GHC の仕様を比較し、次の点を確認した。

- `src/pattern.rs` はすでに Maranget 行列による到達可能性と網羅性検査を実装しており、型矛盾で到達不能な枝を検出する基盤を持つため、`absurd` パターン（`()`）による明示的棄却検査と `OrPatterns` の展開を組み込める。
- 既存の `Array` / `STArray` 等の可変リソースや依存インデックス（`Vec n a`）では、消去対象（`0`）と線形資源（`1`）を型システムで区別できるとランタイムおよび証明双方の安全性が大きく向上する。

## 実装すること

### 1. 数量型（QTT: `0`, `1`, `ω`）

- 関数型および束縛に数量（multiplicity）注釈 `0`（実行時消去）、`1`（線形：ちょうど 1 回使用）、`ω`（非制限、既定）を導入し、線形矢印構文 `a %1 -> b` および消去束縛 `{0 n :: Nat} -> ...` をサポートする。
- Idris 2 の QTT 規則に従い、`0` 数量の変数を実行時パターン照合の分岐対象（scrutinee）に使うことを型エラーとして拒否し、線形変数（`1`）の未使用および二重使用を型エラーとする。
- `mcore` 降下時に数量 `0` の引数を自動消去（erasure）する。

### 2. 依存パターン照合拡張（`with` 抽象、`absurd` パターン、`OrPatterns`）

- Agda 準拠の `with <expr>` 抽象構文を関数定義および `case` へ導入し、中間式の結果に対する分岐とコンテキスト内の依存型インデックスの一般化を行う。
- 到達不能な引数位置に記述できる `absurd` パターン `()` を追加し、Maranget 検査および GADT / LIA 精製型検査でその枝が本当に非居住（uninhabited）であることを静的に検証する。
- GHC 準拠の `OrPatterns`（`case x of { Red | Green -> ... }`）を導入し、網羅性検査を保ったまま分岐を簡潔に書けるようにする。

## 実装しないこと

- 宇宙多相（Agda の `Level` / `Set_0 : Set_1` 階層）の同時導入（現行のプレネクスカインド多相 [ADR 0078](0078-prenex-kind-polymorphism.md) で十分カバーできているため本 ADR では見送る）。

## 不変条件

- I1: 数量 `0` の変数を実行時分岐に用いたプログラム、および数量 `1` の変数を 0 回または 2 回以上使用したプログラムは型検査で拒否される。
- I2: `0` 数量の型インデックス引数は `mcore` 降下時に消去され、実行時コードに依存しない。
- I3: `with` 抽象、`absurd` パターン `()`、および `OrPatterns` が Maranget 網羅性検査と整合し、到達可能な枝に対する `()` は型エラーとなる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `{0 n :: Nat} -> ...` で `case n of ...` する式と `a %1 -> (a, a)` | どちらも QTT 違反として型エラーになる | I1 |
| `0` 数量の引数を持つ `Vec` 関数の `mcore` 降下結果 | `0` 引数が消去されて正しい値を返す | I2 |
| `Vec (n + 1) a` の `Nil` 位置に `()` を書いた式と、`Bool` へ `()` を書いた式 | 前者は受理され、後者は到達可能枝として型エラーになる | I3 |

## 受けいれ条件

- A1: QTT 数量検査（`0`, `1`, `ω`）と `0` 引数消去が型検査器とコンパイラで動作する。
- A2: `with` 抽象、`()`（`absurd` パターン）、および `OrPatterns` がパーサ、型検査器、パターン網羅性検査、および評価器で動作する。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md) を更新し、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`wasm32-wasip1` ビルド、および予算検査が通過する。

## テスト設計

- `tests/adr0087.rs` に次のテストを先行追加して実装する。
  - `adr0087_i1_qtt_erasure_and_linearity_type_errors`
  - `adr0087_i2_zero_multiplicity_erased_in_mcore_lowering`
  - `adr0087_i3_with_abstraction_absurd_pattern_and_or_patterns`
  - `adr0087_a1_a3_wasi_docs_and_lsp_budget_preserved`

## トレードオフ

- 既存コードの無注釈引数はすべて既定値 `ω` として扱うため後方互換性を完全に保てる一方、型検査器の環境へ数量コンテキスト（`0` / `1` / `ω`）の加算とスケーリング演算を追加する必要がある。

## 参考文献

- [6 言語比較調査（tett23/mimoid）](https://github.com/tett23/mimoid/blob/main/docs/research/2026-12-16-six-languages-comparison.md)
- Idris 2 Documentation (Quantitative Type Theory), Agda User Manual (`with`-abstraction, Absurd patterns), GHC User's Guide (`LinearTypes`, `OrPatterns`)
