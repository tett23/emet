# ADR 0089: peg-hs を上流の現在 HEAD（cd37a7c）へ更新する

Status: accepted-pending

## 文脈

指示者は、Emet で使用する `tett23/peg-hs` の固定リビジョンを上流の現在の HEAD へ更新するよう求めた。
[ADR 0062](0062-sync-peg-hs-and-mimoid-head.md) 以降、Emet は `6643a4119444992d3e0ea0818041db06abeb0fe6` を固定して使用してきたが、上流では split metagrammar 検証強化や `ADR 0138..0143` を含む更新が `main` へ取り込まれている。

## 調査した事項

- `tett23/peg-hs` の `origin/main` 最新コミットが `cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582` であることを確認した。
- 現在の Emet では [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh) 5 行目の `peg_hs_rev`、ならびに [README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [docs/specifications.md](../specifications.md) 54 行目で `6643a4119444992d3e0ea0818041db06abeb0fe6` を参照している。

## 実装すること

- [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh) の `peg_hs_rev` を `cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582` へ更新する。
- [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の `peg-hs` リビジョン記載およびセットアップ例を `cd37a7cb4eae498d3e0ea0818041db06abeb0fe6`（短縮表記 `cd37a7c`）へ更新する。
- 新しい `peg-hs` リビジョンから CLI と `libpeghs` をビルドし、`grammar/Emet.hpeg` を用いた正常入力および構文エラー回復入力のパース、ならびに既存テストスイートが通ることを確かめる。

## 実装しないこと

- `tett23/mimoid` 側の固定リビジョンの同時変更（本 ADR は `peg-hs` のみを対象とする）。

## 不変条件

- I1: `scripts/setup-peg-hs.sh` が `cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582` を参照し、新規プレフィックスへ CLI と `libpeghs` および `REVISION` を正しく配置する。
- I2: 更新後の `peg-hs`（`cd37a7c`）の CLI および `libpeghs` を用いて、`grammar/Emet.hpeg` によるパース、エラー回復、LSP、および評価テストがすべて通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `scripts/setup-peg-hs.sh` の固定リビジョン検査 | `cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582` が設定されている | I1 |
| 新 `libpeghs` / CLI での `adr0063`、`adr0074`、および `adr0075` テスト | すべて通過する | I2 |

## 受けいれ条件

- A1: `scripts/setup-peg-hs.sh` と各文書が `cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582` へ更新されている。
- A2: `cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582` の `peg-hs` を用いたテスト、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、および PR CI が通過する。

## テスト設計

- `tests/adr0089.rs` に次のテストを先行追加して実装する。
  - `adr0089_i1_setup_script_and_docs_pin_cd37a7c`
  - `adr0089_i2_cd37a7c_parser_parses_and_recovers_emet_source`

## トレードオフ

- `scripts/setup-peg-hs.sh` のリビジョンを更新するとローカルおよび CI キャッシュの初回ビルドが 1 度だけ発生するが、キャッシュキーは `peg_hs_rev` ハッシュを含むため既存のキャッシュと衝突しない。

## 参考文献

- [ADR 0062: peg-hs と mimoid を現在の上流 HEAD にそろえる](0062-sync-peg-hs-and-mimoid-head.md)
- [tett23/peg-hs cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582](https://github.com/tett23/peg-hs/commit/cd37a7cb4eae498d3a05cc8a9c91c4b210ad9582)
