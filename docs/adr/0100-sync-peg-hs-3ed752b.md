# ADR 0100: peg-hs を HEAD（3ed752b）へ更新する

Status: accepted-pending

## 文脈

`tett23/peg-hs` の上流 `origin/main` は [ADR 0096](0096-sync-peg-hs-head-and-highlight-generation.md) で固定した `5d4e8fc` から進み、パーサー常駐メモリと木割り当ての最適化（`tett23/peg-hs ADR 0149`）を含む `3ed752b7a09c9a9a02783a45ac112732677bf84f` に達している。
そこで本 ADR は、`emet` が固定参照する `peg-hs` リビジョンを `3ed752b` へ引き上げ、パーサーと生成ハイライト定義の整合を確認する仕様を定める。

## 調査した事項

- `tett23/peg-hs` の `origin/main` 最新コミットが `3ed752b7a09c9a9a02783a45ac112732677bf84f` であることを確認した。
- 現在の `emet` では [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、[docs/specifications.md](../specifications.md)、および [tests/adr0089.rs](../../tests/adr0089.rs#L11)（と [tests/adr0096.rs](../../tests/adr0096.rs)）が `5d4e8fcb3013691b0b10afc52bbdef66b0ac9b24` を参照している。

## 実装すること

- [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5) の `peg_hs_rev` を `3ed752b7a09c9a9a02783a45ac112732677bf84f` へ更新する。
- [README.md](../../README.md)、[README.ja.md](../../README.ja.md)、[docs/specifications.md](../specifications.md)、[tests/adr0089.rs](../../tests/adr0089.rs)、および [tests/adr0096.rs](../../tests/adr0096.rs) の `peg-hs` 固定リビジョン記載を `3ed752b7a09c9a9a02783a45ac112732677bf84f`（短縮 `3ed752b`）へ更新する。
- 新しい `peg-hs`（`3ed752b`）で `scripts/gen-highlight.sh` の出力一致および既存パーサー・CST・LSP テストが通過することを確かめる。

## 実装しないこと

- `tett23/mimoid` 側の固定リビジョンの変更。

## 不変条件

- I1: [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh) と各文書・検証テストが `3ed752b7a09c9a9a02783a45ac112732677bf84f` を参照する。
- I2: `3ed752b` の `libpeghs` および `peg-hs` CLI を用いて、`adr0063`、`adr0068`、`adr0074`、`adr0075`、`adr0089`、および `adr0096` がすべて通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `scripts/setup-peg-hs.sh` の `peg_hs_rev` | `3ed752b7a09c9a9a02783a45ac112732677bf84f` | I1 |
| `3ed752b` を用いた `adr0063` / `adr0068` / `adr0074` / `adr0096` テスト | すべて通過する | I2 |

## 受けいれ条件

- A1: `3ed752b` への更新後、全テスト、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、および PR CI が通過する。

## テスト設計

- [tests/adr0089.rs](../../tests/adr0089.rs) および [tests/adr0096.rs](../../tests/adr0096.rs) の固定リビジョン検証を `3ed752b7a09c9a9a02783a45ac112732677bf84f` へ更新し、全回帰テストで検証する。

## トレードオフ

- `setup-peg-hs.sh` のハッシュ更新に伴い初回キャッシュ構築が発生するが、キャッシュキーが `peg_hs_rev` を含むため安全に共存する。

## 参考文献

- [ADR 0089: peg-hs を上流の現在 HEAD（cd37a7c）へ更新する](0089-sync-peg-hs-head.md)
- [ADR 0096: peg-hs を HEAD（5d4e8fc）へ更新し highlight 生成機能に追従する](0096-sync-peg-hs-head-and-highlight-generation.md)
- `tett23/peg-hs` `docs/adr/0149-reduce-parser-live-residency-and-tree-allocations.md`
