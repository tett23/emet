# ADR 0162: ほかの ADR の wasm の試験を CI で動かし、`wasmtime` が無ければ失敗させる

Status: accepted-pending {"depends":["docs/adr/0157-run-standard-functions-on-every-backend.md"]}

## 文脈

emet の試験の一部は、ビルドした wasm を `wasmtime` で動かし、ほかの経路と値を比べる。
これらの試験は、`wasmtime` が見つからなければ、wasm の部分だけを飛ばして成功する。
CI の実行環境には `wasmtime` が無いので、wasm の値の誤りは、CI では見つからない。

[ADR 0157](0157-run-standard-functions-on-every-backend.md) は、標準ライブラリの関数の試験のために、`wasmtime` を CI に入れると決めた。
ほかの ADR の試験は、その ADR の範囲の外にした。
この ADR は、残りの試験も CI で動かし、`wasmtime` が無いことを失敗として扱うと決める。

## 調査した事項

main の `81cd4c4` を読み、main の CI の実行 51090497141（`3859b87`）と、プルリクエストの CI の実行 51086200754 のログを調べた。

- `tests/` の 20 個の試験のファイルと、共通のモジュール `tests/haskell_project/mod.rs` が、`EMET_WASMTIME`、または `PATH` の `wasmtime` を探す。
- このモジュールは、`adr0142`、`adr0153`、`adr0155` が使う。`adr0142` と `adr0153` は、自分では `wasmtime` を探さない。このため、`wasmtime` を使う試験のファイルは 22 個になる。
- 22 個のファイルの 139 件の試験のうち、60 件が `wasmtime` を探す関数に届く。関数の呼び出しを、ソースコードの文字列でたどって数えた。
- `ab32fb5` には、このうち 18 個のファイルがあり、101 件のうち 32 件が届いた。二つの実行で、この 18 個は全て成功し、`0 ignored` だった。
- 二つの実行の、八つのジョブのログに、`wasmtime` の文字列は無い。
- main の `.github` と `scripts` には、`wasmtime` を入れる手順が無い。CI の実行環境の ubuntu-24.04（`20261129.29.1`）のソフトウェアの一覧にも、`wasmtime` は無い。

`81cd4c4` でのジョブごとの件数は、次のとおりである。

| ジョブ | ファイル | 件数 |
| --- | --- | --- |
| `rust-integration (0)` | `adr0077` 1、`adr0098` 1、`adr0103` 3、`adr0114` 2、`adr0118` 3、`adr0124` 1、`adr0128` 2、`adr0133` 1、`adr0135` 2、`adr0137` 1、`adr0142` 6、`adr0148` 5、`adr0153` 9 | 37 |
| `rust-integration (1)` | `adr0078` 1、`adr0119` 2、`adr0121` 2、`adr0123` 1、`adr0127` 2、`adr0131` 1、`adr0134` 2、`adr0136` 4、`adr0155` 8 | 23 |

手元の aarch64-apple-darwin で、wasmtime 50.0.1 を使い、`ab32fb5` にある 18 個のファイルを動かした。
使ったのは、`ab32fb5` に [ADR 0157](0157-run-standard-functions-on-every-backend.md) の段 1 を足した作業ツリーである。
18 個のファイルの 101 件は、全て成功した。
後から入った `adr0142`、`adr0148`、`adr0153`、`adr0155` は、この調査では動かしていない。
`adr0118` と `adr0128` の、peg-hs の clone が要る二件は、`EMET_PEG_HS_DIR` で clone（`758ba17`）を指して、`c2e0418` に同じ段 1 を足した作業ツリーで、別に動かした。
どちらも成功した。負荷の高い機械で、`adr0118` は 644 秒、`adr0128` は 1317 秒かかった。

`tests/adr0118.rs` と `tests/adr0128.rs` の一件ずつは、peg-hs の clone が、隣のディレクトリにも `EMET_PEG_HS_DIR` にも無ければ、何も確かめずに成功する。
CI の `scripts/ci/peg-hs-env.sh` は、peg-hs の実行ファイルと `libpeghs` だけを用意し、clone の場所を渡さない。
この二件の peg-hs の部分は、`wasmtime` を入れても、CI では動かない。
したがって、CI で wasm の部分が動くのは 58 件であり、上の 644 秒と 1317 秒は CI の時間に加わらない。

`rust-integration` は、今も予算の 300 秒を超えている。
プルリクエストの実行 51205485365 では、分割の 0 が 1449 秒、1 が 1182 秒だった。
実行 51192930199 では、1041 秒と 892 秒だった。

[ADR 0102](0102-test-skip-zero-budget.md) の予算は `#[ignore]` の数だけを数えるので、実行中に飛ばす試験を見つけない。

## 実装すること

### 共通の関数

`tests/support/wasmtime.rs` に、`wasmtime` の場所を返す関数を一つ置く。

```rust
/// The `wasmtime` executable: `EMET_WASMTIME`, or `wasmtime` on `PATH`. Panics when it
/// does not run, because a test must not pass without running its Wasm part.
pub fn wasmtime() -> PathBuf;
```

`wasmtime` を探す 20 個のファイルと `tests/haskell_project/mod.rs` は、`#[path]` でこの関数を読み、自分の探す処理を消す。
`wasmtime` が無いときに `None` を返す道と、それを受けて飛ばす道も消す。
[ADR 0157](0157-run-standard-functions-on-every-backend.md) の試験は、`tests/adr0157/common.rs` で `wasmtime` を探すので、このファイルも同じ関数を使う。
`common.rs` はネイティブの試験と共用なので、wasm の行を動かすときだけ関数を呼ぶ。
`wasmtime` の無い `rust-stdlib (native)` を失敗させないためである。

手元でも、`wasmtime` が無ければ試験は失敗する。
失敗の文面に、`EMET_WASMTIME` で場所を指せることを書く。

### CI

二つの `rust-integration` のジョブに、`scripts/ci/install-wasmtime.sh` を動かす手順を足し、`EMET_WASMTIME` に結果を入れる。
手順は、`rust-stdlib (wasm)` のジョブと同じにする。
版と SHA-256 は、[ADR 0157](0157-run-standard-functions-on-every-backend.md) のスクリプトに書いた一か所の値を使う。
このスクリプトは [ADR 0157](0157-run-standard-functions-on-every-backend.md) の段 1 で入るので、この ADR は段 1 の後に実装する。

`rust-windows` と `rust-musl` は、`wasmtime` を使うファイルを動かさないので変えない。

### 飛ばす試験の再発を防ぐ検査

`scripts/ci/test-native-test-targets.sh` に、次の検査を足す。
`tests/` の下の全ての `.rs`（下のディレクトリを含む）のうち、`tests/support/wasmtime.rs` のほかに文字列 `"wasmtime"` があれば、そのファイルの名前を出して失敗する。

### 文書

[仕様](../specifications.md)の CI の節に、`rust-integration` が `wasmtime` を使うことと、無ければ試験が失敗することを書く。

## 実装しないこと

- peg-hs の clone が無いときに飛ばす二件を直すこと。CI に peg-hs の clone を置く方法と、長い実行時間の扱いを、別に決める必要がある。
- プルリクエストの CI の、300 秒の予算の超過を直すこと。
- 今ある試験の、期待の値を変えること。`wasmtime` で動かして初めて失敗する試験があれば、原因を別の issue か ADR で直してから、この ADR を実装する。
- [ADR 0157](0157-run-standard-functions-on-every-backend.md) の決定を変えること。同 ADR は、ほかの ADR の試験を範囲の外に置いただけであり、CI で動かすことを禁じていない。
- `cargo test` で動かす試験を増やすこと。

## 不変条件

- I1: `wasmtime` を動かせないとき、試験が wasm の部分に届けば、その試験は失敗する。
- I2: `wasmtime` を動かせるとき、`wasmtime` を使う全てのファイルの wasm の部分が動く。peg-hs の clone が無いときの、`adr0118` と `adr0128` の一件ずつは除く。
- I3: `wasmtime` を探す処理は、`tests/support/wasmtime.rs` だけにある。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `EMET_WASMTIME=/nonexistent` で `adr0136` を動かす | wasm を使う 4 件が失敗する | I1 |
| `wasmtime` 50.0.1 で、`wasmtime` を使う全てのファイルを動かす | 全て成功する | I2 |
| `tests/` に `"wasmtime"` を直に書いたファイルを足す | 検査が、ファイルの名前を出して失敗する | I3 |

## 受けいれ条件

- A1: CI の二つの `rust-integration` のジョブが、`wasmtime` を入れて成功する。
- A2: 増えた時間を、最初の 3 回の実行のログから `docs/benchmarks/` に記録する。CI の時間の予算は、今と同じく `bin/budget-check` で確かめ、満たさないことは issue で追う。

## テスト設計

- I1: `tests/adr0162.rs` の `adr0162_i1_missing_wasmtime_fails` が、`EMET_WASMTIME` に無い場所を入れた子プロセスで `wasmtime()` を呼び、子プロセスが失敗し、文面に `EMET_WASMTIME` があることを確かめる。子プロセスにするのは、環境変数の変更が、同じプロセスのほかの試験に及ばないようにするためである。
- I2: `wasmtime` を使う今ある試験を使う。
- I3: `scripts/ci/test-native-test-targets.sh` の検査を、違反するファイルを置いた一時ディレクトリと、置かない一時ディレクトリで動かす。

## トレードオフ

`rust-integration` は、この ADR の前から予算の 300 秒を超えていて、wasm の部分を動かすと、さらに延びる。
延びる時間は、CI では計っていない。
`adr0119` や `tests/haskell_project/mod.rs` のように、`wasmtime` が無くても wasm をビルドしている試験では、増えるのは実行の時間だけである。
`adr0103` や `adr0148` のように、`wasmtime` があるときだけビルドする試験では、ビルドの時間も増える。
[ADR 0157](0157-run-standard-functions-on-every-backend.md) は、同じ超過を理由に、標準ライブラリの試験を `rust-integration` に足さなかった。
この ADR は、予算の超過を広げてでも、wasm の値の誤りを CI で見つけることを選ぶ。
専用のジョブに分ければ延びは避けられるが、22 個のファイルのそれぞれを、ネイティブの部分と wasm の部分に分ける必要がある。
同じ試験のバイナリを二つのジョブでビルドする時間も増えるので、分けない。

環境変数で飛ばすことを許す方法は採らない。
手元だけで許しても、CI の設定が外れたときに、今と同じく黙って飛ばすためである。
代わりに、手元で試験を動かす人は、`wasmtime` を入れる必要がある。

## 参考文献

- [ADR 0030: LSP and CI performance budgets](0030-lsp-and-ci-performance-budgets.md)
- [ADR 0102: テストの skip 0 件予算](0102-test-skip-zero-budget.md)
- [ADR 0157: 標準ライブラリの純粋な関数を、全ての経路で動かす](0157-run-standard-functions-on-every-backend.md)
- [CI の実行 51090497141](https://github.com/tett23/emet/actions/runs/51090497141)
- [CI の実行 51086200754](https://github.com/tett23/emet/actions/runs/51086200754)
- [CI の実行 51192930199](https://github.com/tett23/emet/actions/runs/51192930199)
- [CI の実行 51205485365](https://github.com/tett23/emet/actions/runs/51205485365)
