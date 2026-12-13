# ADR 0065: PR CI のクリティカルパスに並ぶ musl、WASI、結合テストのジョブを短くする

Status: superseded-pending [{"part":"rust-musl のキャッシュ","by":["docs/adr/0066-keep-the-musl-target-cache-and-save-it-only-on-main.md"]}]

## 文脈

[Emet ADR 0058](0058-balance-native-integration-shards.md) は、結合テストの二つのジョブを、ターゲットごとのコンパイル時間と実行時間の和で配分する案だった。
[CI 分割と Rust コンパイル時間の調査](../research/2026-12-13-pr-ci-split-and-rust-profiling.md) の試行では、遅い方のジョブの中央値が名前順の偶奇で176秒、重み付きで186秒になり、CI のクリティカルパスはどちらも208秒だった。
各構成3件で、遅い方のジョブは149〜207秒にばらついた。
`main` は今も名前順の偶奇で配分している。

その後の通常 CI では、最長ジョブは結合テストに限られない。
次の7件の初回実行のうち、最長は `rust-musl` が3件、`rust-wasi-regressions` が3件、`rust-integration (1)` が1件だった。
結合テストの配分だけを変えても、クリティカルパスはほかの二つのジョブで決まる。
この ADR は、三つのジョブをまとめて短くし、PR CI のクリティカルパスの p50 と最大値で採否を決める。

## 調査した事項

### ジョブ時間

2026年12月13日に、Actions のジョブ API とジョブログからステップごとの時間を取得した。
表の秒数はジョブの開始から完了までで、キュー待ちを含まない。

| 実行 | 分類 | `rust-musl` | `rust-wasi-regressions` | `rust-integration (1)` | `rust-integration (0)` | `rust-test` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [49126991821](https://github.com/tett23/emet/actions/runs/49126991821) | 4 | 229 | 154 | 174 | 136 | 140 |
| [49124328816](https://github.com/tett23/emet/actions/runs/49124328816) | 6 | 159 | 191 | 182 | 131 | 148 |
| [49111085497](https://github.com/tett23/emet/actions/runs/49111085497) | 6 | 189 | 218 | 212 | 138 | 185 |
| [49104975068](https://github.com/tett23/emet/actions/runs/49104975068) | 7 | 141 | 189 | 170 | 153 | 134 |
| [49127573093](https://github.com/tett23/emet/actions/runs/49127573093) | 10 | 230 | 128 | 218 | 141 | 141 |
| [49124919870](https://github.com/tett23/emet/actions/runs/49124919870) | 3 | 163 | 156 | 173 | 133 | 153 |
| [49111505895](https://github.com/tett23/emet/actions/runs/49111505895) | 5 | 186 | 167 | 175 | 132 | 167 |

上の4件は PR、下の3件は `main` への push である。
分類の時間と最長ジョブの時間を足したクリティカルパスは、176〜240秒だった。
`rust-test` の134〜185秒は、三つのジョブを短くしたあとの下限になる。

### `rust-musl` の内訳

`rust-musl` で最も長いステップは、静的 musl の `adr0007` と `adr0010` を実行するステップで、69〜115秒かかった。

| ジョブ | キャッシュ復元 | musl ターゲット追加 | バイナリのビルド | musl のテスト | WASI の追加とビルド | キャッシュ保存 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [151121007877](https://github.com/tett23/emet/actions/runs/49126991821/job/151121007877) | 16 | 13 | 27 | 115 | 35 | 18 |
| [151112630807](https://github.com/tett23/emet/actions/runs/49124328816/job/151112630807) | 21 | 13 | 18 | 70 | 22 | 8 |
| [151070814167](https://github.com/tett23/emet/actions/runs/49111085497/job/151070814167) | 10 | 14 | 23 | 94 | 32 | 11 |
| [151051439114](https://github.com/tett23/emet/actions/runs/49104975068/job/151051439114) | 10 | 13 | 17 | 69 | 22 | 0 |
| [151122907322](https://github.com/tett23/emet/actions/runs/49127573093/job/151122907322) | 16 | 14 | 28 | 114 | 35 | 18 |
| [151114431564](https://github.com/tett23/emet/actions/runs/49124919870/job/151114431564) | 24 | 12 | 23 | 70 | 22 | 9 |
| [151072153834](https://github.com/tett23/emet/actions/runs/49111505895/job/151072153834) | 9 | 14 | 22 | 94 | 30 | 12 |

テストのステップの時間は、ほぼコンパイルである。
151121007877 と 151122907322 のログでは、Cargo が `test` プロファイルのビルドに1分53秒を報告し、二つのテストの実行は合わせて1秒未満だった。
バイナリのビルドは `dev` プロファイルで、[テストのプロファイル](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/Cargo.toml#L20-L21) は `opt-level = 3` である。
同じジョブの中で、Emet のライブラリを二つのプロファイルで2回コンパイルしている。

ジョブの最後の WASI 静的ライブラリのステップは、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings` と、`RUSTFLAGS="-D warnings"` を付けた `cargo build --locked --target wasm32-wasip1 --lib` を実行し、アーカイブを確かめる。
[WASI コアの検査](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/tests/adr0037.rs#L222-L260) も同じ引数で Clippy とビルドを実行し、アーカイブとシンボルを検査する。
`rust-wasi-core` は [CI ワークフロー](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/.github/workflows/ci.yml) で同じ条件のもとに走るため、この検査は二つのジョブで重複している。

`rust-musl` だけが `target/` をキャッシュに含め、約812 MBを復元している。
キャッシュの鍵にはソースのハッシュが入るため、ソースを変える PR では復元キーからの部分一致になり、ログを確かめた3件ではどれも `Compiling emet` が出た。
Cargo の依存は mimoid の一つだけである。
復元と保存は合わせて10〜34秒だった。

### `rust-wasi-regressions` の内訳

`rust-wasi-regressions` の時間は、ホスト向けテストのビルドと、テストの中から呼ぶ WASI 向けの Cargo に分かれる。

| ジョブ | テストのステップ | `test` プロファイルのビルド | `adr0038` の実行 | `adr0039` の実行 |
| --- | ---: | ---: | ---: | ---: |
| [151121007851](https://github.com/tett23/emet/actions/runs/49126991821/job/151121007851) | 138 | 91 | 26.43 | 19.57 |
| [151070814169](https://github.com/tett23/emet/actions/runs/49111085497/job/151070814169) | 202 | 133 | 40.04 | 28.57 |

`adr0040` と `adr0041` の実行はそれぞれ0.05秒未満だった。
`adr0038` と `adr0039` の実行時間の大半は、テストの中で呼ぶ `wasm32-wasip1` 向けの Cargo である（[adr0038](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/tests/adr0038.rs#L336-L385)、[adr0039](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/tests/adr0039.rs#L905-L935)）。
内側の Cargo は `dev` プロファイルでビルドするので、ホスト側のテストプロファイルはこの時間に関わらない。

ローカルでも二つのプロファイルを比べた。
環境は x86_64 の Linux、4コア、Rust 1.100.0 で、毎回新しい `CARGO_TARGET_DIR` を使った。
四つのターゲットの `cargo test --no-run` は、`test` プロファイルで83.5秒、`dev` プロファイルで25.7秒だった。
`dev` プロファイルで四つを実行すると全テストが通り、`adr0038` が29.12秒、`adr0039` が23.18秒だった。
CI と同じ runner での比較ではないため、採否は Actions の計測で決める。

### `rust-integration` の内訳

二つの結合テストジョブでは、コンパイルの時間はほぼ等しく、テストの実行時間が大きく違った。

| ジョブ | 組 | `test` プロファイルのビルド | テストの実行の合計 | 5秒を超えたターゲット |
| --- | --- | ---: | ---: | --- |
| [151121007795](https://github.com/tett23/emet/actions/runs/49126991821/job/151121007795) | 1 | 106 | 47.62 | `adr0004` 34.73、`adr0012` 10.97 |
| [151122907296](https://github.com/tett23/emet/actions/runs/49127573093/job/151122907296) | 1 | 144 | 59.85 | `adr0004` 44.01、`adr0012` 14.33 |
| [151070814183](https://github.com/tett23/emet/actions/runs/49111085497/job/151070814183) | 1 | 139 | 56.27 | `adr0004` 39.82、`adr0012` 14.67 |
| [151112630833](https://github.com/tett23/emet/actions/runs/49124328816/job/151112630833) | 1 | 110 | 48.11 | `adr0004` 34.82、`adr0012` 10.97 |
| [151121007827](https://github.com/tett23/emet/actions/runs/49126991821/job/151121007827) | 0 | 111 | 2.19 | なし |
| [151122907396](https://github.com/tett23/emet/actions/runs/49127573093/job/151122907396) | 0 | 124 | 2.54 | なし |
| [151112630818](https://github.com/tett23/emet/actions/runs/49124328816/job/151112630818) | 0 | 111 | 2.22 | なし |

ターゲットごとのコンパイル時間の和では、[Emet ADR 0058](0058-balance-native-integration-shards.md) の調査どおり組1が組0より約72秒重い。
実際のビルドの差はその和ほど開かなかった。
Cargo は Emet のライブラリを一度だけビルドし、各テストターゲットを並行にコンパイルするため、ターゲットの和はジョブの時間を表さない。
一方、`cargo test` はテストの実行ファイルを順に走らせるので、実行時間は足し算で表せる。
偏りの主因は、`adr0004` と `adr0012` が同じ組にあることだった。

[Emet ADR 0058 の比較](https://github.com/tett23/emet/actions/runs/49101041432) の重み付き構成を読み直すと、`adr0004` と `adr0012` は別の組に分かれていた。
`adr0004` の組は、3件でビルドが135秒、130秒、103秒、実行が39.90秒、39.11秒、29.07秒だった。
同じ組成のビルドが3件で32秒ずれている。
実行時間で組を分けて見込める短縮は十数秒で、このずれより小さい。
3組の比較で重み付き構成が遅く見えたのは、この揺れの中に差が埋もれたためだという可能性がある。

## 実装すること

### `rust-musl`

WASI 静的ライブラリのステップと `wasm32-wasip1` の追加を `rust-musl` から外す。
同じ引数の Clippy、ビルド、アーカイブの検査は `rust-wasi-core` が続ける。

PR のイベントでは、`adr0007` と `adr0010` を `cargo test --locked --profile dev --target x86_64-unknown-linux-musl --test adr0007 --test adr0010` で実行する。
`RUSTFLAGS` はバイナリのビルドと同じ `-C target-feature=+crt-static` とし、バイナリのために作ったライブラリをテストでも使う。
ホストのターゲットで同じ順に試すと、テストの段階でライブラリは `fresh` と報告され、二つのテストのコンパイルは1.3秒、`dev` での実行は6.9秒だった。
`main` への push では、現在の `test` プロファイルのコマンドを続ける。
テストプロファイルは `dev` を継ぐので、デバッグアサーションと整数あふれの検査は、どちらのプロファイルでも有効である。

`rust-musl` のキャッシュは、ほかのネイティブジョブと同じ `~/.cargo/registry` と `~/.cargo/git` に絞り、`target/` を復元も保存もしない。
バイナリのビルド、`ldd` による `libc`、`libssl`、`libcrypto`、`libresolv` の検査は変えない。

### `rust-wasi-regressions`

PR のイベントでは、[ターゲット選択スクリプト](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/scripts/ci/native-test-targets.sh) が `wasi-regressions` の四つを `cargo test --locked --profile dev` で起動する。
スクリプトは環境変数 `EMET_TEST_PROFILE` を読み、未設定なら現在のコマンドを、`dev` なら `--profile dev` を付けたコマンドを使い、それ以外の値ではエラーにする。
ワークフローは PR のときだけ `dev` を設定する。
`main` への push と、ローカルの `run wasi` は従来のプロファイルを使う。
テストの中から呼ぶ WASI 向けの Cargo の引数は変えない。

### `rust-integration`

通常の結合テストを、テストの実行時間だけを重みとして二つのジョブに配分する。
重みの表はリポジトリに置き、ターゲット名とミリ秒の整数を記録する。
値は、ubuntu-24.04 の通常 CI で `test` プロファイルのジョブログに出る `test result: ... finished in` の秒数を3件以上集め、中央値をミリ秒に丸め、最小を1ミリ秒とする。
コンパイル時間は重みに含めない。
表の更新では、計測したコミットと Actions の実行 ID を残す。

表にないターゲットの重みは、表にある現行ターゲットの重みの中央値とする。
表にあるターゲットが一つもないときは、すべての重みを1とする。
重複した名前や正の整数でない重みを持つ表はエラーとする。
ターゲットを重みの降順、同じ重みでは C ロケールの名前の昇順に並べ、先頭から重みの合計が小さい方のジョブへ入れ、合計が同じなら組0を選ぶ。
重みがすべて1のとき、この規則は名前順の偶奇と同じ割り当てになる。
LSP と WASI の専用ターゲットの扱いは変えない。

### 置き換える決定

この ADR は [Emet ADR 0058](0058-balance-native-integration-shards.md) の全体を置き換える。
[Emet ADR 0053](0053-split-pr-ci-rust-jobs.md) のうち、ステータスが [Emet ADR 0058](0058-balance-native-integration-shards.md) に割り当てている「通常の結合テストの割り当て」を置き換える。
同じく [Emet ADR 0053](0053-split-pr-ci-rust-jobs.md) の「静的 musl ジョブの担当とキャッシュの範囲」（ジョブ表の `rust-musl` の行と、静的 musl のキャッシュは現行の範囲を使うという規則）を置き換える。
[Emet ADR 0037](0037-wasm32-wasip1-staticlib-support.md) のうち、`rust-musl` ジョブに `wasm32-wasip1` のビルド検証を組み込む決定を置き換える。
採択の時点で、[Emet ADR 0058](0058-balance-native-integration-shards.md) を `superseded` にし、[Emet ADR 0053](0053-split-pr-ci-rust-jobs.md) と [Emet ADR 0037](0037-wasm32-wasip1-staticlib-support.md) のステータスの該当部分をこの ADR に向ける。

## 実装しないこと

`[profile.test]` の値、`rust-test` と `rust-integration` で使うプロファイルは変えない。
`adr0037` から `adr0041` のテストの中身と、テストの中から呼ぶ Cargo の重複は対象外とする。
ジョブ間でのビルド成果物の受け渡し、ジョブの依存関係の追加、`sccache` などのコンパイルキャッシュ、rustup のターゲットのキャッシュも扱わない。
一つのテストターゲットの中のテストを複数のジョブに分けること、結合テストのジョブ数の変更、runner の種別の変更、LSP 予算ジョブ、夜間の fuzz、300秒の予算値、クリティカルパスの算出方法も範囲外とする。

## 不変条件

- I1: Cargo メタデータの通常の結合テストのターゲットは、二つの通常ジョブのちょうど一方に割り当てる。
- I2: ターゲットの集合と重みの表が同じなら、メタデータの列挙順にかかわらず同じ割り当てになる。
- I3: 重みの表にターゲットが一つもないとき、割り当ては名前順の偶奇による割り当てと一致する。
- I4: LSP と WASI の専用ターゲットは、通常ジョブの割り当てに入らない。
- I5: 重複した名前か、正の整数でない重みを持つ表では、スクリプトが非ゼロで終了し、割り当てを出力しない。
- I6: PR のイベントでは、`rust-musl` のテストと `rust-wasi-regressions` のテストが `--profile dev` で起動し、`main` への push では `--profile` を付けずに起動する。
- I7: `rust-musl` は `wasm32-wasip1` を追加もビルドもせず、`rust-wasi-core` は `-D warnings` の Clippy、`-D warnings` のライブラリのビルド、アーカイブの検査を実行する。
- I8: 非文書変更のすべてのイベントで、`rust-musl` は `+crt-static` の musl バイナリをビルドし、4ライブラリの動的依存の検査と musl の `adr0007` と `adr0010` を実行する。
- I9: PR のイベントの `rust-musl` では、テストの段階で Emet のライブラリを再コンパイルしない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 通常ターゲットが空 | 二つの通常ジョブの割り当てが空になる | I1 |
| 同じ重みのターゲット二つ | 名前順で一つずつ組0と組1に入る | I1, I2 |
| 表にないターゲットを一つ含む | 中央値の重みで一方のジョブに入る | I1, I2 |
| メタデータの順序を逆にする | 割り当てが変わらない | I2 |
| 空の表と現行の47ターゲット | 名前順の偶奇と同じ割り当て | I3 |
| 通常ターゲットと専用ターゲットが混在 | 通常ジョブには通常ターゲットだけが入る | I4 |
| 同じ名前が2行ある表、重みが0の表 | 非ゼロで終了する | I5 |
| `EMET_TEST_PROFILE` が未設定、`dev`、`release` | 従来のコマンド、`--profile dev`、エラー | I6 |
| `pull_request` と `push` のワークフロー定義 | テストのコマンドがそれぞれ I6 のとおり | I6 |
| `rust-musl` のジョブ定義 | `wasm32-wasip1` を含まず、`+crt-static`、`ldd` の検査、二つのテストを含む | I7, I8 |
| バイナリのビルド直後に PR のテストのコマンドを実行 | ライブラリの成果物が `fresh` になる | I9 |

## 受けいれ条件

- A1: 同じソースと ubuntu-24.04 の runner で、現行構成と候補構成の組を10組以上実行する。各組は一つの workflow run の中で両構成のジョブを同じ分類の後に並行して開始し、組ごとに両構成のジョブの定義順を入れ替える。組は時間を空けて実行し、連続した再試行で埋めない。
- A2: 両構成とも、比較の前に同じ基点から用意したキャッシュを復元し、比較中の保存は比較専用の鍵に限って本番のキャッシュを変えない。保存のステップの時間は各構成の定義どおりに計測に含める。
- A3: 各組の各構成の PR CI のクリティカルパスを、分類の時間とその構成の最長ジョブの時間の和として求める。p50 は昇順の ⌈n/2⌉ 番目、最大は全組の最大値とする。基盤の障害で失敗した組は除外して理由を記録し、除外後も10組以上を確保する。
- A4: 候補構成の p50 が現行構成の p50 より短く、かつ候補構成の最大が現行構成の最大を超えない場合に限り、候補構成を採用する。
- A5: 結合テストの配分は、同じ組の中で遅い方の結合テストジョブの p50 が短くなり、その最大が増えない場合に限って採用する。満たさない場合は、ほかの変更を採用しても名前順の偶奇を残す。
- A6: 比較結果には、各ジョブのキャッシュの復元と保存、`Finished` の行が示すビルド時間、テストの実行時間の合計、内側の Cargo を含む `adr0038` と `adr0039` の実行時間を記録する。
- A7: 採用した構成で、通常の結合テスト、WASI、musl のテストのターゲットがそれぞれ一度ずつ実行されたことをログで確かめ、採用後の最初の `main` への push で `test` プロファイルのテストが通ることを確かめる。
- A8: 採用後、非文書変更 PR の初回成功が20件揃った時点で、既存の計測スクリプトで p95 が300秒以下かを確かめる。

## テスト設計

- `adr0065_i1_i2_i3_run_time_partition` は、空、同点、表にないターゲット、入力順の反転、空の表での偶奇との一致を検査する。
- `adr0065_i4_dedicated_targets` は、LSP と WASI の専用ターゲットが通常ジョブに入らないことを検査する。
- `adr0065_i5_invalid_weight_table` は、重複した名前、0、負の値、整数でない値の表で非ゼロ終了と空の出力を確かめる。
- `adr0065_i6_test_profile_by_event` は、`EMET_TEST_PROFILE` の三つの値に対するコマンドと、ワークフローの PR と push での設定を検査する。
- `adr0065_i7_i8_musl_job_contents` は、`rust-musl` と `rust-wasi-core` のジョブ定義を読み、I7 と I8 の文字列の有無を確かめる。[Emet ADR 0053](0053-split-pr-ci-rust-jobs.md) の `adr0053_i2_i3_job_inputs` にある、`rust-musl` が WASI の検査を持つという確認は、このテストに移す。
- `adr0065_i9_musl_library_reuse` は、CI の `rust-musl` で PR のテストのコマンドを `--message-format=json` で走らせ、Emet のライブラリの成果物が `fresh` であることを確かめる。
- A1 から A6 は比較 workflow の run ID、ジョブ ID、ステップ時間で確かめる。A7 はターゲット一覧と実行ログ、A8 は既存の計測スクリプトと対象の run ID で確かめる。比較 workflow の run は本番の予算集計から外す。

## トレードオフ

PR では、musl の二つのテストと WASI の回帰テストが最適化なしのビルドで走る。
最適化の有無で結果が変わる不具合は、PR では見つからず、`main` への push で初めて見つかる場合がある。
ネイティブの `adr0007` と `adr0010` は、結合テストのジョブで引き続き `test` プロファイルで走る。

`rust-musl` は `target/` のキャッシュをやめるので、mimoid を毎回コンパイルする。
ソースを変える PR では Emet 自身を毎回コンパイルしていたため、失うのは mimoid のビルドで、得るのは1件あたり10〜34秒の復元と保存である。
この差し引きは A6 の記録で確かめる。

三つのジョブを短くしても、`rust-test` の134〜185秒と結合テストのビルドの106〜144秒は残る。
見込める短縮は、最長ジョブが `rust-musl` か `rust-wasi-regressions` だった実行で大きく、結合テストが最長だった実行では十数秒にとどまる。
採用後は、新しく最長になったジョブとその内訳を記録して次の改善箇所を決める。

## 参考文献

- [Emet ADR 0053](0053-split-pr-ci-rust-jobs.md)、[Emet ADR 0055](0055-share-pr-fuzz-builds.md)、[Emet ADR 0057](0057-move-fuzz-to-nightly-ci.md)、[Emet ADR 0058](0058-balance-native-integration-shards.md)、[Emet ADR 0059](0059-split-wasi-integration-checks.md)、[Emet ADR 0060](0060-remove-redundant-host-builds-from-ci.md)
- [CI 分割と Rust コンパイル時間の調査](../research/2026-12-13-pr-ci-split-and-rust-profiling.md)
- [CI ワークフロー](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/.github/workflows/ci.yml)
- [結合テストターゲットの選択](https://github.com/tett23/emet/blob/9ce2f9a70eae2c017148ebd1cd09dc69d87e028d/scripts/ci/native-test-targets.sh)
- [Cargo のプロファイル](https://doc.rust-lang.org/cargo/reference/profiles.html)
- [Cargo のテストコマンド](https://doc.rust-lang.org/cargo/commands/cargo-test.html)
