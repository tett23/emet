# ADR 0108: mimoid を HEAD（b631478）へ、peg-hs を HEAD（3ec8b81）へ更新する

Status: accepted-pending

## 文脈

上流の `tett23/mimoid` が `b6314784cd68d07c44837608b78df65d9150c761` まで進み、`mimoid ADR 0123` から `0130` までの実装完了と `ffe00cc` の計測報告が取り込まれた。
また、上流の `tett23/peg-hs` も `3ec8b813e6fa09bebc828864abd2239418058e99` まで進み、`peg-hs ADR 0152` による green tree からの純粋 CBOR 直接符号化が取り込まれた。
Emet が現在固定している `mimoid`（`45927339e2e2198ea44bd4cac23609f2fff18eec`、[ADR 0105](0105-windows-native-and-slash-import-paths.md)）および `peg-hs`（`7b924e0cf395b12bd7a2484c07a510199daa4201`、[ADR 0106](0106-sync-peg-hs-7b924e0.md)）を両方の最新 HEAD へ追従し、追従に必要な型修正、仕様書、README、および整合テストを同期する。

## 調査した事項

`tett23/mimoid` の `45927339e2e2198ea44bd4cac23609f2fff18eec..b6314784cd68d07c44837608b78df65d9150c761` には次の変更が含まれる。

- `740198e` / `9e83e77`: `mimoid ADR 0123`（`peg-hs 7b924e0` への更新と nightly 検査の追加）
- `b182276` / `a720436`: `mimoid ADR 0124`（Haskell の `INLINE` プラグマ対応と正格 `let`、および `FrontendFunc.inline_hint` と `InlineHint` 列挙型の追加）
- `e6ae7f7`: `mimoid ADR 0125`（`State#` 幽霊トークン消去と `UnboxedTuples`、および `UnboxedSums` の非ボックス化）
- `e066e23`: `mimoid ADR 0126`（静的 UTF-8 `Text` リテラルと `ByteString.Builder` 一括コピー最適化）
- `13824bf`: `mimoid ADR 0127`（Perceus RC 借用推論の拡張とフリーリスト初期化の最小化）
- `0278bc9`: `mimoid ADR 0128`（`readWord32Array#`、`writeWord32Array#`、および `copyMutableByteArray#` のネイティブ PrimOp 化）
- `32ad8b1` / `9eecb7d`: `mimoid ADR 0129`（MCOR の Perceus RC 漏れ、循環 `MakeImmortal`、および大アリティマスクによるヒープ残留の解消）
- `809e294` / `fb04a00`: `mimoid ADR 0130`（非ボックス和および非ボックスタプルのスクルティニ強制と非リフトフィールドのサンク化抑止）
- `ffe00cc`: `mimoid ADR 0130` 適用後の速度とヒープ計測報告（[2026-12-18-post-adr0130-speed-and-heap-measurement.md](https://github.com/tett23/mimoid/blob/ffe00cc/docs/research/2026-12-18-post-adr0130-speed-and-heap-measurement.md)）

`tett23/peg-hs` の `7b924e0cf395b12bd7a2484c07a510199daa4201..3ec8b813e6fa09bebc828864abd2239418058e99` には次の変更が含まれる。

- `0f7b009` / `819e45e`: `peg-hs ADR 0136` に基づく `mimoid` Emet パーサのボトルネック調査と改善提案
- `53e7d6d` / `3ec8b81`: `peg-hs ADR 0152` 完了（`Peg.Runtime.Cbor` と `Peg.Runtime.Entry` における純粋 Builder での green tree からの直接 CBOR 符号化）

Emet 側の追従箇所を実読および `rg` で確認した結果は次のとおりである。

- `mimoid` のピン留め箇所は [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、[fuzz/Cargo.lock](../../fuzz/Cargo.lock)、[README.md](../../README.md#L121)、[README.ja.md](../../README.ja.md#L126)、[docs/specifications.md](../../docs/specifications.md#L422)、[tests/adr0027.rs](../../tests/adr0027.rs#L71)、および [tests/adr0038.rs](../../tests/adr0038.rs#L20) である。
- `mimoid::frontend_ir` の公開 API 変更は `InlineHint` 列挙型および `FrontendFunc.inline_hint` フィールドの追加のみであり、[src/haskell_import.rs](../../src/haskell_import.rs) 内の `FrontendFunc` 構築 5 箇所（1210 行目、1236 行目、1270 行目、1727 行目、1787 行目）へ `inline_hint: InlineHint::None` を補う必要がある。
- [src/ffi.rs](../../src/ffi.rs) 等が参照する `FrontendValType`、`AbiFuncSig`、`FrontendHostEffect`、および `CompileOptions` に互換性を壊す変更はなく、また [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L206) の `FrontendFunc` は Emet 独自の型であるため変更不要である。
- `peg-hs` のピン留め箇所は [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5)、[README.md](../../README.md#L42-L45)、[README.ja.md](../../README.ja.md#L45-L48)、[docs/specifications.md](../../docs/specifications.md#L59)、[tests/adr0089.rs](../../tests/adr0089.rs#L11)、および [tests/adr0096.rs](../../tests/adr0096.rs#L11-L12) である。

## 実装すること

`mimoid` への追従として、次の変更を行う。

- [Cargo.toml](../../Cargo.toml#L14-L15) の `mimoid` および `mimoid-hs` の `rev` を `b6314784cd68d07c44837608b78df65d9150c761` へ更新し、[Cargo.lock](../../Cargo.lock) と [fuzz/Cargo.lock](../../fuzz/Cargo.lock) を再ロックする。
- [src/haskell_import.rs](../../src/haskell_import.rs) の `mimoid::frontend_ir::FrontendFunc` 構築 5 箇所へ `inline_hint: InlineHint::None` を追加する（`use mimoid::frontend_ir::InlineHint` を含む）。
- [README.md](../../README.md#L121)、[README.ja.md](../../README.ja.md#L126)、[docs/specifications.md](../../docs/specifications.md#L422)、[tests/adr0027.rs](../../tests/adr0027.rs#L71)、および [tests/adr0038.rs](../../tests/adr0038.rs#L20) の `mimoid` リビジョン表記を `b6314784cd68d07c44837608b78df65d9150c761` へ同期する。

`peg-hs` への追従として、次の変更を行う。

- [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5) の `peg_hs_rev` を `3ec8b813e6fa09bebc828864abd2239418058e99` へ更新する。
- [README.md](../../README.md#L42-L45)、[README.ja.md](../../README.ja.md#L45-L48)、[docs/specifications.md](../../docs/specifications.md#L59)、[tests/adr0089.rs](../../tests/adr0089.rs#L11)、および [tests/adr0096.rs](../../tests/adr0096.rs#L11-L12) の `peg-hs` リビジョン表記（短縮ハッシュ `3ec8b81` を含む）を同期し、[docs/specifications.md](../../docs/specifications.md) の ADR 一覧へ本 ADR を追記する。
- 更新後の `peg-hs`（`3ec8b81`）で `scripts/gen-highlight.sh` を含む既存機能との互換性を検証する。

## 実装しないこと

- `grammar/Emet.hpeg` の文法規則そのものの変更。
- Emet 内部の [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L206) の `FrontendFunc` への `inline_hint` 追加や、Emet ソースコード向けのインライン化ヒント生成の実装。

## 型とデータ構造

`mimoid ADR 0124` で `mimoid::frontend_ir` に追加された `InlineHint` と `FrontendFunc.inline_hint` の定義は次のとおりである。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InlineHint {
    #[default]
    None,
    Inlinable,
    Always,
    Never,
}

pub struct FrontendFunc {
    // 既存フィールド（name, is_pub, params, param_types, ret_type,
    // constraints, erased_params, unique_params, assumes）に続けて追加
    pub inline_hint: InlineHint,
    pub body: FrontendExpr,
}
```

[src/haskell_import.rs](../../src/haskell_import.rs) が生成する境界ラッパー関数およびリスト変換関数（`emit_emet_to_hs_wrapper`、`emit_hs_ret_only_wrapper`、`emit_hs_to_emet_external_wrapper`、`ensure_list_hs_to_emet`、`ensure_list_emet_to_hs`）では、すべて `inline_hint: InlineHint::None` を設定する。

## 不変条件

- I1: [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、[fuzz/Cargo.lock](../../fuzz/Cargo.lock)、[tests/adr0027.rs](../../tests/adr0027.rs#L71)、[tests/adr0038.rs](../../tests/adr0038.rs#L20)、およびドキュメントの `mimoid` リビジョンが `b6314784cd68d07c44837608b78df65d9150c761` で一致し、[scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5)、[tests/adr0089.rs](../../tests/adr0089.rs#L11)、[tests/adr0096.rs](../../tests/adr0096.rs#L11-L12)、およびドキュメントの `peg-hs` リビジョンが `3ec8b813e6fa09bebc828864abd2239418058e99` で一致する。
- I2: `peg-hs` `3ec8b81` を用いた構文解析、ハイライト生成、およびエラー回復が既存の回帰テストをすべて満たす。
- I3: `mimoid` `b631478` を用いたコード生成、Haskell モジュール取り込み（[src/haskell_import.rs](../../src/haskell_import.rs) および [tests/adr0103.rs](../../tests/adr0103.rs)）、および既存ユニットテストがすべて通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`、両 `Cargo.lock`、`scripts/setup-peg-hs.sh`、テスト、および文書の固定版 | `mimoid` は `b6314784cd68d07c44837608b78df65d9150c761`、`peg-hs` は `3ec8b813e6fa09bebc828864abd2239418058e99` で一致する | I1 |
| `peg-hs` `3ec8b81` での `adr0062`、`adr0068`、`adr0074`、`adr0075`、`adr0089`、および `adr0096` の実行 | すべて通過し、ハイライト生成とエラー回復が維持される | I2 |
| `mimoid` `b631478` での `haskell_import` 境界ラッパー生成、`adr0103`、およびユニットテストの実行 | `InlineHint::None` 設定済みの境界関数を含めすべて通過する | I3 |

## 受けいれ条件

- A1: `cargo test --lib --locked`、`cargo clippy --all-targets --locked -- -D warnings`、関連結合テスト（`adr0027`、`adr0038`、`adr0062`、`adr0068`、`adr0074`、`adr0075`、`adr0089`、`adr0096`、`adr0103`）、および `adr-guard` 検査がすべて通過する。

## テスト設計

既存の結合テスト（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0062.rs`、`tests/adr0068.rs`、`tests/adr0074.rs`、`tests/adr0075.rs`、`tests/adr0089.rs`、`tests/adr0096.rs`、`tests/adr0103.rs`）と `cargo test --lib --locked` を更新後の `mimoid` `b631478` および `peg-hs` `3ec8b81` で実行して `I1`、`I2`、および `I3` を検証する。

## トレードオフ

`mimoid ADR 0124` から `0130` および `peg-hs ADR 0152` を同時に取り込むことで、Haskell パーサおよびランタイムの性能改善と不具合修正をまとめて享受できる一方、`Cargo.toml` と `scripts/setup-peg-hs.sh` の更新により初回 CI 時に依存クレートおよび `peg-hs` の再ビルドが発生する。
また、`src/haskell_import.rs` のラッパー関数には `InlineHint::None` を固定するため、境界ラッパー自体のインライン化最適化は将来の必要に応じた拡張に委ねる。

## 参考文献

- `tett23/mimoid` コミット `b6314784cd68d07c44837608b78df65d9150c761`（`mimoid ADR 0123`〜`0130` 完了）
- `tett23/mimoid` コミット `ffe00ccbd0c1a8817b5017a3934e6374847855a3`（`ADR 0130` 後の速度およびヒープ計測報告）
- `tett23/peg-hs` コミット `3ec8b813e6fa09bebc828864abd2239418058e99`（`peg-hs ADR 0152` 完了）
- [ADR 0105: Windows ネイティブ完全対応と import パス区切りの `/` 統一](0105-windows-native-and-slash-import-paths.md)
- [ADR 0106: peg-hs を HEAD（7b924e0）へ更新する](0106-sync-peg-hs-7b924e0.md)
