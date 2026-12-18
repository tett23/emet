# ADR 0106: peg-hs を HEAD（7b924e0）へ更新する

Status: accepted

## 文脈

上流の `tett23/peg-hs` が `7b924e0cf395b12bd7a2484c07a510199daa4201` まで進み、`peg-hs ADR 0136` の完了（`mimoid 6d3f431` 固定・`I1`〜`I3` 検証・`A3` ベンチマーク記録）が取り込まれた。Emet が固定しているリビジョン（`15f8709aed4616c6bd5f67639d371250540cf0a8`、[ADR 0104](0104-sync-peg-hs-15f8709.md)）を最新 HEAD へ追従し、仕様書・README・整合テストを同期する。

## 調査した事項

- `tett23/peg-hs` の `15f8709aed4616c6bd5f67639d371250540cf0a8..7b924e0cf395b12bd7a2484c07a510199daa4201` には次の変更が含まれる:
  - `865082e` / `7b924e0`: `peg-hs ADR 0136` 完了（`mimoid 6d3f431` 固定、`I1`/`I2`/`I3` 検証、`A3` ベンチマーク記録）
- Emet 側の固定箇所は [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、[docs/specifications.md](../../docs/specifications.md)、[tests/adr0089.rs](../../tests/adr0089.rs)、[tests/adr0096.rs](../../tests/adr0096.rs) である。

## 実装すること

- [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5) の `peg_hs_rev` を `7b924e0cf395b12bd7a2484c07a510199daa4201` に更新する。
- [tests/adr0089.rs](../../tests/adr0089.rs)、[tests/adr0096.rs](../../tests/adr0096.rs)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、[docs/specifications.md](../../docs/specifications.md) の固定リビジョン表記を `7b924e0cf395b12bd7a2484c07a510199daa4201` へ同期し、ADR 一覧へ本 ADR を追記する。
- 新しい `peg-hs`（`7b924e0`）で `scripts/gen-highlight.sh`・ユニットテスト・関連結合テストを実行して既存機能との互換性を確認する。

## 実装しないこと

- `grammar/Emet.hpeg` の文法規則そのものの変更。

## 不変条件

- I1: [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5) と [tests/adr0089.rs](../../tests/adr0089.rs)・[tests/adr0096.rs](../../tests/adr0096.rs)・ドキュメントが参照する `peg-hs` リビジョンがすべて `7b924e0cf395b12bd7a2484c07a510199daa4201` で一致する。
- I2: `peg-hs` `7b924e0` を用いた構文解析・ハイライト生成・エラー回復が既存の回帰テストをすべて満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `scripts/setup-peg-hs.sh` とテスト・文書の固定版 | `7b924e0cf395b12bd7a2484c07a510199daa4201` で一致 | I1 |
| `peg-hs` `7b924e0` での `adr0062` / `adr0068` / `adr0074` / `adr0075` / `adr0089` / `adr0096` | すべて通過する | I2 |

## 受けいれ条件

- A1: 上記テスト、`cargo test --lib --locked`、`cargo clippy --all-targets --locked -- -D warnings`、および `adr-guard` 検査がすべて通過する。

## テスト設計

既存の `tests/adr0062.rs`、`tests/adr0068.rs`、`tests/adr0074.rs`、`tests/adr0075.rs`、`tests/adr0089.rs`、`tests/adr0096.rs` を更新後の `peg-hs` `7b924e0` で実行して `I1`・`I2` を検証する。

## トレードオフ

`peg-hs ADR 0136` 完了版へ追従することで上流のパーサ生成・検証状態と一致する一方、CI キャッシュ鍵（`scripts/setup-peg-hs.sh` ハッシュ）更新により初回 CI 時に `peg-hs` の再ビルドが発生する。

## 参考文献

- `tett23/peg-hs` コミット `7b924e0cf395b12bd7a2484c07a510199daa4201`（`ADR 0136` 完了）
- [ADR 0104: peg-hs を HEAD（15f8709）へ更新する](0104-sync-peg-hs-15f8709.md)
