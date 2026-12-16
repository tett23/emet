# ADR 0086: 行多相レコードと `DerivingVia` および構造的 `deriving` 機構の導入

Status: accepted-pending

## 文脈

現在の `emet` は [ADR 0077](0077-row-kind-and-row-parameterized-types.md) により `Kind::Row` と開いたエフェクト行を備えているが、`Row` は `EffRow` 専用（[src/typesys.rs](../../src/typesys.rs) 554, 680-779 行）にとどまり、Koka のような行多相な構造的レコード（拡張可能レコード）を持たない。
また、`deriving` 節は `register_deriving`（[src/typesys.rs](../../src/typesys.rs) 13181 行、[src/explain.rs](../../src/explain.rs) 408-411 行）において `Eq`, `Ord`, `Show` の 3 クラスに固定されており、GHC の `DerivingVia` や `GHC.Generics`、および Lean 4 の構造に基づく自動導出に相当する拡張機構が無い。

本 ADR は 6 言語比較調査（[調査報告](https://github.com/tett23/mimoid/blob/main/docs/research/2026-12-16-six-languages-comparison.md)）に基づき、`Kind::Row` をレコード型へ一般化するとともに、`Generic` 表現および `DerivingVia` による型クラス自動導出を導入する仕様を定める。

## 調査した事項

現行 `39ca02d` と GHC および Koka の一次仕様を比較し、次の点を確認した。

- `Kind::Row`（`src/typesys.rs:554`）は型コンストラクタの引数として扱う基盤がすでにあり、レコード型 `Record :: Row -> Type` として共通の行単一化ロジックを再利用できる。
- `register_deriving`（`src/typesys.rs:13181`）は AST の `deriving` リストを受け取る構造が整っているため、`Generic`、`Generically`、`DerivingVia`（`via` 節）、および標準クラス導出を追加しやすい。

## 実装すること

### 1. 行多相レコード型 `Record (r :: Row)`

- 匿名構造的レコード構文 `{ x :: Int, y :: String }` および開いた行多相レコード型 `{ x :: Int | r }`（`Record` カインド `Row -> Type`）をパーサ（`peg-hs` / CST）および型検査器へ導入する。
- フィールド射影 `r.x`、拡張 `{ r | z = True }`、更新 `{ r | x := 10 }`、およびパターン照合 `{ x, y | rest }` を型安全かつ重複ラベル禁止規則（または Koka 準拠のシャドウイング規則）で検査し、実行時はソート済みラベル配列または評価器値として評価する。

### 2. `Generic`、`Generically`、および `DerivingVia`

- `data` / `newtype` の構造を表す標準型クラス `Generic`（直積、直和、コンストラクタ名、フィールド名メタデータ表現）および `Generically a` ラッパを標準ライブラリへ追加する。
- `deriving (Semigroup, Monoid) via (Generically MyType)` のように `via <Type>` を指定できる `DerivingVia` 構文を追加し、表現同値 `Coercible`（`newtype` の実行時ゼロコスト変換）を介して安全に辞書を導出する。
- `deriving (Eq, Ord, Show, Generic, Functor, Foldable, Traversable)` の組み込み導出をサポートする。

## 実装しないこと

- 任意のコンパイル時任意 Rust/Emet マクロ実行による無制限の構文書き換え（`pragma` 禁止および停止性保証を維持するため、導出は型システム内の `Generic` と `Coercible` 規則に限定する）。

## 不変条件

- I1: 行多相レコード `{ x :: a | r }` を受け取る多相関数が、任意の追加フィールドを持つ具象レコードに対して型検査を通り、フィールドの読み取りと更新が正しく評価される。
- I2: `newtype` および `data` に対する `deriving (...) via ...` と `deriving (Generic, Functor)` が `Coercible` 検査を通った場合のみ受理され、表現の異なる型への `via` は型エラーとなる。
- I3: 既存の `deriving (Eq, Ord, Show)` および `EffRow` の振る舞いと互換性を保ち、`wasm32-wasip1` ビルドおよび [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算を満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `{ x :: Int \| r } -> Int` への `{ x = 1, y = "ok" }` 適用 | `1` を返し、`{ r \| y = "new" }` で元レコードを破壊せず更新できる | I1 |
| `newtype Meters = Meters Int deriving (Eq, Show)` と `deriving (Semigroup) via (Sum Int)` | `Meters` で `Semigroup` が動作し、表現が異なる `via String` は型エラーとなる | I2 |
| 既存 `tests/adr0003.rs` と `adr0077.rs`、および `scripts/ci/validate-budgets.sh` | すべて通過し予算超過しない | I3 |

## 受けいれ条件

- A1: `Record (r :: Row)` の構文、行単一化、射影と更新の評価、およびテストが通過する。
- A2: `Generic`、`Coercible`、`DerivingVia`、および `Functor` 等の標準導出が型検査、評価、およびテストを通過する。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md) を更新し、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`wasm32-wasip1` ビルド、および予算検査が通過する。

## テスト設計

- `tests/adr0086.rs` に次のテストを先行追加して実装する。
  - `adr0086_i1_row_polymorphic_record_projection_extension_and_update`
  - `adr0086_i2_deriving_via_coercible_and_generic_instances`
  - `adr0086_a1_a3_compat_wasi_docs_and_lsp_budget_preserved`

## トレードオフ

- `Kind::Row` をレコードとエフェクトで共有するため単一化器を少し一般化する必要があるが、言語全体の型概念を増やさずに Koka 並みの表現力を得られる。

## 参考文献

- [6 言語比較調査（tett23/mimoid）](https://github.com/tett23/mimoid/blob/main/docs/research/2026-12-16-six-languages-comparison.md)
- [ADR 0077: 行のカインドと、行をパラメータに取る型](0077-row-kind-and-row-parameterized-types.md)
- GHC User's Guide (`DerivingVia`, `GHC.Generics`), Koka Language Book (Extensible Records)
