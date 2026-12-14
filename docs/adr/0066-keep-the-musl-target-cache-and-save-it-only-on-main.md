# ADR 0066: musl ジョブの target のキャッシュを残し、保存を main への push に限る

Status: superseded-pending [{"part":"rust-musl のジョブのキャッシュの段の数","by":["docs/adr/0070-fit-peg-hs-into-ci-and-fuzzing.md"],"kind":"supplement"}]

## 文脈

[Emet ADR 0065](0065-shorten-pr-ci-critical-path-jobs.md) は、`rust-musl` のキャッシュを `~/.cargo/registry` と `~/.cargo/git` に絞り、`target/` を復元も保存もしないと決める。
この決定では、`Cargo.lock` を変えない PR でも、依存の mimoid を毎回コンパイルすることになる。
`target/` のキャッシュをやめずに、PR ごとの保存だけをなくせば、mimoid の成果物を使いつつ、保存にかかる時間も減らせる。
この ADR は、0065 の `rust-musl` のキャッシュの決定を置き換える。

## 調査した事項

[CI ワークフロー](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/.github/workflows/ci.yml#L156-L165) の `rust-musl` は、`~/.cargo/registry`、`~/.cargo/git`、`target` をキャッシュする。
鍵は `rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock` のハッシュと、`src/**` と `build.rs` のハッシュをつないだものである。
ソースを変える PR では鍵が一致しないので、復元は前方一致の部分復元になり、ジョブの終わりに約812 MBのキャッシュを新しい鍵で保存する。

[run 49126991821 の `rust-musl`](https://github.com/tett23/emet/actions/runs/49126991821) では、復元と保存が成功し、そのうえで `Compiling emet` が4回、`Compiling mimoid` が3回出た。
この PR は `Cargo.lock` を変えていたので、鍵の前半も一致しなかった。
`Cargo.lock` を変えない PR なら、mimoid は復元した成果物で足りる。

Emet 自身は、ソースを変える PR ではキャッシュの有無にかかわらず再コンパイルになる。
同じジョブで Emet を2回コンパイルする分は、0065 のプロファイルの統一で減らす。
キャッシュで減らせるのは、依存の成果物と保存の時間である。

## 実装すること

`rust-musl` のキャッシュは `target/` を含めたまま、鍵を `rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock` のハッシュだけにする。
`src/**` と `build.rs` のハッシュは鍵から外す。

保存は `main` への push に限る。
PR のイベントでは、`actions/cache/restore` で復元だけを行う。
`main` への push では、同じ鍵で復元し、ジョブの終わりに保存する。
鍵がすでにあるときの保存の失敗は、ジョブを失敗させない。

[Emet ADR 0065](0065-shorten-pr-ci-critical-path-jobs.md) の「`rust-musl` のキャッシュは `~/.cargo/registry` と `~/.cargo/git` に絞り、`target/` を復元も保存もしない」という決定を、この節で置き換える。
0065 のそれ以外の決定は変えない。

## 実装しないこと

- ほかのネイティブジョブのキャッシュの範囲と鍵は変えない。
- `sccache` などのコンパイルキャッシュ、ジョブ間での成果物の受け渡しは扱わない。
- 古いキャッシュの削除は GitHub の既定の追い出しに任せる。

## 不変条件

- I1: `rust-musl` のキャッシュの鍵は `src/**` と `build.rs` のハッシュを含まず、`rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock` のハッシュを含む。
- I2: `rust-musl` のキャッシュの対象は `~/.cargo/registry`、`~/.cargo/git`、`target` の三つである。
- I3: `pull_request` のイベントでは、`rust-musl` はキャッシュを保存しない。
- I4: `main` への `push` のイベントでは、`rust-musl` はキャッシュを保存する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `rust-musl` のキャッシュの定義 | 鍵に `src/**` と `build.rs` が無く、`Cargo.lock` がある | I1 |
| `rust-musl` のキャッシュの対象 | 三つのパスがちょうどある | I2 |
| `pull_request` のときに走るステップ | 復元だけがあり、保存が無い | I3 |
| `push` のときに走るステップ | 復元と保存がある | I4 |

## 受けいれ条件

- A1: `Cargo.lock` を変えない PR の `rust-musl` のログで、`Compiling mimoid` が出ず、キャッシュの保存のステップが走らないことを確かめる。
- A2: 採用後の `main` への最初の push で、新しい鍵のキャッシュが保存されることを確かめる。
- A3: [Emet ADR 0065](0065-shorten-pr-ci-critical-path-jobs.md) の A1〜A4 の比較で、この ADR の構成を 0065 の新構成として測る。

## テスト設計

- `adr0066_i1_i2_musl_cache_key_and_paths` は、ワークフローの `rust-musl` のキャッシュの鍵と対象のパスを読み、I1 と I2 を確かめる。
- `adr0066_i3_i4_musl_cache_save_by_event` は、保存のステップの条件が `push` に限られ、PR のイベントでは復元のステップだけが走ることを確かめる。
- A1 と A2 は、対応する Actions の実行のログで確かめる。

## トレードオフ

PR の中で同じ PR を再実行しても、前の実行の Emet の成果物は使えない。
再実行で Emet を再コンパイルする時間は、PR ごとの約812 MBの保存をなくすことと引き換えにする。
`Cargo.lock` を変える PR では、mimoid も毎回コンパイルする。
約812 MBの復元にかかる時間は残るため、0065 の A6 の記録で差し引きを確かめる。

## 参考文献

- [Emet ADR 0065](0065-shorten-pr-ci-critical-path-jobs.md)
- [CI ワークフロー](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/.github/workflows/ci.yml#L156-L165)
- [run 49126991821](https://github.com/tett23/emet/actions/runs/49126991821)
