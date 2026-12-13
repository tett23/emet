# Emet の PR CI 分割と Rust コンパイル時間の調査

2026-12-13

## 概要

[Emet ADR 0053](../adr/0053-split-pr-ci-rust-jobs.md) の分割構成で確認できた非文書 PR CI の初回成功は3件で、クリティカルパスは243〜260秒だった。3件とも最長ジョブは fuzz だった。[Emet ADR 0030](../adr/0030-lsp-and-ci-performance-budgets.md) の計測スクリプトで集計した直近20件の p95 は527秒で、この20件には分割前の実行が17件含まれる。分割後の予算判定には同じ構成での計測がさらに必要になる。

最長となった fuzz ジョブでは、Cargo のビルドに184〜198秒、libFuzzer の実行に31秒かかった。次の計測では、現行の fuzz matrix の各 runner でビルドとスモーク実行を別ステップにし、全ターゲットのビルド時間を比較する。ローカルの Rust コンパイラプロファイルでは LLVM 処理に119秒かかった。Linux で同じ傾向が出るかは、fuzz と同じ条件のコンパイラプロファイルで確かめる。

```mermaid
flowchart LR
    A["GitHub Actions のジョブとログ"] --> B["クリティカルパスと最長ステップ"]
    C["macOS の cargo --timings"] --> D["crate・テストターゲット別の時間"]
    E["nightly rustc のプロファイル"] --> F["コンパイラ工程別の時間"]
    B --> G["Linux runner で fuzz のビルドと実行を分けて測る"]
    D --> G
    F --> G
```

## 方法

GitHub Actions の成功した非文書 PR の初回実行を、2026-12-13 18:13 JST までに取得した。CI の時間は計測スクリプトに従い、`classify` の実行時間に、その後の最長ジョブの実行時間を足した。キュー待ちは含めない。20件の p95 は昇順の19番目である。最長 fuzz ジョブについては Actions のジョブ API からステップ時間も取得した。

ローカル計測には、分割が入った `7794039` のソースを新規ディレクトリに展開して使った。環境は macOS 27.0、Apple M1 Max、メモリ64 GB、Cargo の並列数4。各コマンドの `CARGO_TARGET_DIR` は新規ディレクトリとし、インクリメンタルコンパイルを無効にした。既存の Cargo のレジストリと Git 依存キャッシュを使用した。stable は Rust 1.100.0、nightly は fuzz の指定と同じ `nightly-2026-11-01` を使った。

## 結果

### GitHub Actions

| 初回実行 | `classify` (秒) | 最長ジョブ | ジョブ (秒) | スモークステップ (秒) | Cargo / libFuzzer (秒) | クリティカルパス (秒) | 最長ネイティブ Rust ジョブ (秒) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | --- |
| [49080234823](https://github.com/tett23/emet/actions/runs/49080234823) | 6 | `fuzz (x509_der_pem)` | 237 | 216 | 184 / 31 | 243 | `rust-wasi-tests` (202) |
| [49081006558](https://github.com/tett23/emet/actions/runs/49081006558) | 5 | `fuzz (mcor_decode)`、`fuzz (lsp_protocol)` | 245 | 222（`mcor_decode`） / 221 | 189 / 31（`mcor_decode`） | 250 | `rust-integration (1)` (215) |
| [49082424460](https://github.com/tett23/emet/actions/runs/49082424460) | 5 | `fuzz (crypto_and_os)` | 255 | 230 | 198 / 31 | 260 | `rust-wasi-tests` (205) |

スモークステップは `cargo fuzz run` を呼び、ビルドが必要なら同じステップでコンパイルする。libFuzzer に渡す実行時間の設定は30秒である。3件の代表ジョブはキャッシュ復元に成功したが、Cargo は毎回 `emet` をコンパイルし、ビルドの完了までに184〜198秒かかった。libFuzzer は3件とも31秒で終了した。

### Rust コンパイラ

| `rustc -Ztime-passes` の工程 | 経過時間 (秒) |
| --- | ---: |
| `type_check_crate` | 2.781 |
| `MIR_borrow_checking` | 8.873 |
| `monomorphization_collector_graph_walk` | 19.810 |
| `codegen_to_LLVM_IR` | 45.397 |
| `codegen_crate` | 154.849 |
| `LLVM_passes` | 119.102 |
| `LLVM_thinlto` | 37.294 |
| `link` | 0.227 |
| `total` | 208.031 |

nightly のライブラリテストのビルド1回で計測した。Cargo 全体の経過時間は222.34秒だった。Cargo のタイミングレポートでは `emet` のライブラリテストのコンパイルが208.07秒、依存 crate `mimoid` が13.99秒だった。テストプロファイルは `opt-level = 3` である。工程には包含関係と並行実行があるため、表の時間は合算できない。

stable の `cargo test --all-targets --no-run` は343.67秒で完了した。Cargo が報告した55ユニットのうち通常のライブラリ `emet` は103.01秒、結合テスト `adr0029` は75.33秒、`adr0028` は72.66秒、`adr0027` は71.11秒だった。各コマンドは1回測った。nightly のライブラリテストにはプロファイラを有効にしており、stable の全ターゲットとはコンパイル対象と計測条件が異なる。

WASI の補助計測では、ホスト側のビルドが1分37秒で完了し、最初の3テストターゲットの計19テストが通った。他の Rust ビルドが並行していたため、4番目のターゲットの実行中に補助計測を打ち切った。WASI ジョブ全体の時間には GitHub Actions の実測値を使う。

## 次の分割案

### 同じ runner で fuzz のビルドとスモーク実行を分ける

12ターゲットの matrix を維持し、各ジョブ内で `cargo fuzz build <target>` とスモーク実行を別ステップにする。現在使っている nightly、cargo-fuzz、サニタイザー、コンパイルオプションをそろえる。辞書、コーパス、実行時間、メモリ上限、異常終了時の成果物を維持する。同じバイナリを使うことと、スモークステップで再コンパイルが発生しないことをログで確かめる。

分割前のログと比較し、各ターゲットのツールチェーン準備、キャッシュ復元、コンパイル、スモーク実行、キャッシュ保存の時間を測る。この案で各ターゲットのビルドの偏りを継続して測り、次に比較するターゲットのグループを決める。同じ計測の中で、Linux の最長ターゲットについても `-Zself-profile` と `-Ztime-passes` を一度採取し、時間が LLVM 処理、crate のコンパイル、リンクのどこにかかるかを確かめる。

### fuzz ビルドの共有を比較する

比較候補は、1ジョブ内で複数の fuzz ターゲットをビルドして順に実行する構成と、ビルドジョブから実行ジョブへバイナリを渡す構成である。前者では同じ runner の `fuzz/target` を使い、共通 crate のビルドを再利用できるか測る。4ターゲットを直列で実行すると、30秒の実行枠だけで計120秒になる。ビルドの重複を減らしても、実行時間がクリティカルパスを延ばす場合がある。

後者では、同じ workflow run で作ったバイナリを Actions の artifact で各実行ジョブに渡す。ビルドを一つのジョブに集中させる構成を基準とし、ビルド時間が長ければ複数グループも比較する。実行環境を揃えてバイナリの互換性とターゲットの対応を確認する。時間はビルド、アップロード、ダウンロード、実行を含めて比べる。3件の現行構成で、この区間に対応する最長 fuzz ジョブは237〜255秒であり、分割案を比較する基準になる。この構成を採る場合は、`classify` の後が一段であることを前提にした計測を、ジョブ依存関係の最長経路を合算する方式へ改める必要がある。[Emet ADR 0053](../adr/0053-split-pr-ci-rust-jobs.md) の分割ジョブ間でビルド出力を共有しない条件にかかるため、採用には後続 ADR が必要になる。

### ネイティブジョブは最長経路が移ってから再検討する

今回の3件では、ネイティブ Rust の最長ジョブは202〜215秒だった。通常の結合テストでは、シャード1はシャード0より毎回45〜59秒長かった。ローカルの stable のレポートでも、各シャードのテストターゲット20件のコンパイル時間の合計はシャード0が346.52秒、シャード1が418.75秒だった。

同じレポートで、コンパイル時間の降順にターゲットを並べ、合計が小さい方のシャードへ順に振り分けると、試算は382.89秒と382.38秒になった。この合計は重み付けのための指標であり、並行ビルドやテスト実行を含む実行時間は Actions で測る。結合テストが最長になったときは、Linux runner のコンパイルと実行時間を使って割り当てを決め、シャード数を2のままにした再配置を比較する。採用する場合は、名前の偶数番目と奇数番目で分ける [Emet ADR 0053](../adr/0053-split-pr-ci-rust-jobs.md) の規則を後続 ADR で更新する。

WASI を呼ぶ5件のテストではビルド出力をジョブ内で再利用している。WASI が最長になったときは、内側の Cargo 呼び出しを計測する。debug と release のビルド、`RUSTFLAGS` の違い、Clippy を記録し、再分割によるビルドの重複と並行実行できる時間を比較する。

### 比較条件

同じソース、runner 種別、ツールチェーン、fuzz 入力、実行時間で現行方式と候補を比べる。ビルド成果物を復元できる場合とできない場合をそれぞれ記録する。一次比較では3件以上の対応する試行について最長経路、runner の実行時間の合計、artifact サイズを記録し、失敗時の成果物と12ターゲットの実行を確認する。予算判定には構成を揃えた非文書 PR の初回成功20件を使い、p95 が300秒以下かを確かめる。

## 再現と計測範囲

次のコマンドを `7794039` の展開先で実行する。ターゲットディレクトリを用意する前に Rust ツールチェーンをインストールし、オフラインで使える Cargo の依存キャッシュを用意する。

```sh
profile_dir=$(mktemp -d)
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4

CARGO_TARGET_DIR="$profile_dir/nightly" /usr/bin/time -p \
  cargo +nightly-2026-11-01 rustc --offline --locked --profile test --lib --timings -- \
  -Ztime-passes -Zself-profile="$profile_dir" >"$profile_dir/rustc.log" 2>&1

CARGO_TARGET_DIR="$profile_dir/stable-all" /usr/bin/time -p \
  cargo test --offline --locked --all-targets --no-run --timings \
  >"$profile_dir/stable-all.log" 2>&1

rustup target add wasm32-wasip1
ln -s "$profile_dir/stable-wasi-host" target
CARGO_TARGET_DIR="$profile_dir/stable-wasi-host" /usr/bin/time -p \
  sh scripts/ci/native-test-targets.sh run wasi >"$profile_dir/stable-wasi-host.log" 2>&1
```

WASI の結合テストはソースルート直下の `target/` も参照するため、新規展開先で `CARGO_TARGET_DIR` へのシンボリックリンクを設けた。

CI の直近20件は `sh scripts/ci/ci-latency.sh collect tett23/emet` で再計測できる。表のジョブとステップは `gh api "repos/tett23/emet/actions/runs/$run_id/attempts/1/jobs?per_page=100"` で取得した。Cargo と libFuzzer の内訳は、表の順に [x509_der_pem](https://github.com/tett23/emet/actions/runs/49080234823/job/150973693494)、[mcor_decode](https://github.com/tett23/emet/actions/runs/49081006558/job/150975847991)、[crypto_and_os](https://github.com/tett23/emet/actions/runs/49082424460/job/150980247668) のログから取得した。

現地の計測データは `/private/tmp/emet-rust-profile.vQPi9R/profile/` の `rustc.log`、`*.mm_profdata`、各 Cargo の `cargo-timings/` と、`/private/tmp/emet-ci-profile.nwZ5SY/` の Actions JSON にある。工程別の表は `-Ztime-passes` の出力から作成した。`-Zself-profile` の生データも採取した。nightly の計測値にはプロファイラの負荷が含まれる。ubuntu-24.04 の runner でのコンパイル時間は Actions の実測を使う。

## fuzz ビルド共有の比較結果

[Emet ADR 0055](../adr/0055-share-pr-fuzz-builds.md) の12ジョブ構成を [PR #64](https://github.com/tett23/emet/pull/64) で導入した。[実装時の成功 run](https://github.com/tett23/emet/actions/runs/49095854739) は分類が4秒、最長 fuzz ジョブが242秒で、クリティカルパスは246秒だった。ビルドは143〜190秒、スモーク実行は31〜32秒だった。

6ジョブ候補は、各ペアの2件目で共通 crate を再利用した。冷条件で fuzz ジョブの延べ実行時間はおよそ半分になったが、5ターゲットで libFuzzer の実行回数が採用基準を下回った。実運用はビルドとスモーク実行を別々に計測する12ジョブ構成とする。

### 比較方法

[試行用 PR #65](https://github.com/tett23/emet/pull/65) では2構成をそれぞれ3回実行した。runner は ubuntu-24.04、nightly は `nightly-2026-11-01`、cargo-fuzz は0.13.2、各ターゲットのスモーク時間設定は30秒とした。各組の分類と非 fuzz ジョブを共有し、各構成について分類時間にネイティブジョブと当該 fuzz ジョブの最長時間を足した。

[冷条件](https://github.com/tett23/emet/actions/runs/49095664465) は基点 `63d6f0e` の出力ディレクトリを新規作成し、cargo-fuzz のインストールも含めた。各構成の初回ジョブが出力をアーカイブするステップは、次の条件を準備するための処理なので時間集計から除いた。この run では旧ステータスと旧 matrix を検査するネイティブジョブ2件が失敗したため、その2件の時間は [PR #64 の成功 run](https://github.com/tett23/emet/actions/runs/49095854739) の同名ジョブを用いた。補完後のネイティブ最長値209秒は、冷条件で成功したネイティブジョブだけの最長値と同じだった。

[復元条件](https://github.com/tett23/emet/actions/runs/49096861272) は、冷条件の各ジョブが保存した18件のアーカイブ（計2,972,044,200バイト）を実行前に展開した。共有する Actions のキャッシュ枠を消費しないよう、試験用 artifact を利用した。復元のダウンロードと展開は時間に含めた。ソースに同じコメント変更を入れた `2990f11` を両構成で使用した。

### 計測値

| 条件 | 構成 | クリティカルパス3件 (秒) | 中央値 (秒) | 最大 (秒) | fuzz ジョブ延べ実行時間の中央値 (秒) | 実行回数が基準を下回ったターゲット |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| 冷 | 12ジョブ | 353、360、354 | 354 | 360 | 3620 | 基準 |
| 冷 | 6ジョブ | 348、348、352 | 348 | 352 | 1801 | 5 |
| 復元 | 12ジョブ | 246、250、238 | 246 | 250 | 2547 | 基準 |
| 復元 | 6ジョブ | 244、257、257 | 257 | 257 | 1324 | 7 |

冷条件で基準を下回った各ターゲットは、12ジョブ構成の最小値と6ジョブ構成の中央値を次に示す。

| ターゲット | 12ジョブ最小 (回) | 6ジョブ中央値 (回) |
| --- | ---: | ---: |
| `json_decode` | 1807324 | 1771937 |
| `tls_record` | 5981 | 5910 |
| `dns_decode` | 464474 | 312114 |
| `crypto_and_os` | 502966 | 486382 |
| `x509_der_pem` | 1276457 | 1210108 |

復元条件の6ジョブ構成は、12ジョブ構成に比べてクリティカルパスの中央値が11秒長く、最大値が7秒長かった。実行回数が基準を下回ったのは `syntax_fmt`、`peg_payload`、`json_decode`、`embed_cabi`、`tls_record`、`mcor_decode`、`x509_der_pem` だった。両条件それぞれ18件のペアジョブすべてで、2件目のビルドログに `Fresh emet` が記録された。

### Linux の Rust コンパイラプロファイル

[独立したプロファイル試行](https://github.com/tett23/emet/actions/runs/49096861388) では、新規ディレクトリに `lsp_protocol` をビルドした。`RUSTC_WRAPPER` は `emet` crate のみに `-Ztime-passes` と `-Zself-profile` を付与した。`rustc` の145.899秒のうち `LLVM_passes` が130.472秒、`codegen_to_LLVM_IR` が4.522秒だった。試行の artifact に工程ログと `.mm_profdata` がある。ログの工程には重なりがあり、上の比較表はプロファイラを有効にしていないジョブから作った。

### 計測範囲

試行用 workflow の [冷条件の定義](https://github.com/tett23/emet/blob/63d6f0e41873a81a4f3dbb7cf5ca70dfc3571ad0/.github/workflows/adr-0055-comparison.yml) と [復元条件の定義](https://github.com/tett23/emet/blob/2990f11456aa7104e4cc5e9a4c1a9bcdbdd62b45/.github/workflows/adr-0055-comparison.yml) に各ジョブの割り当てがある。「再現と計測範囲」で示した Actions API で各 run の初回ジョブとステップを取得し、libFuzzer の `Done … runs` をターゲット別に集計した。比較 workflow の run は本番の予算集計から外している。実装 PR を含む本番の直近20件の p95 は527秒だった。最終構成での p95 判定は、同じ構成による非文書変更の初回成功が20件揃った後に行う。

## 夜間 fuzz とネイティブ CI の分割結果

[Emet ADR 0057](../adr/0057-move-fuzz-to-nightly-ci.md) の [実装 PR #71](https://github.com/tett23/emet/pull/71) では、通常の CI から fuzz を移した後のクリティカルパスが245秒だった。
分類が5秒、最長の `rust-wasi-tests` が240秒だった。
[手動 fuzz](https://github.com/tett23/emet/actions/runs/49100840363) は実装 PR の SHA `31afc162c92c2cd8fb92598be16141d77ee3e456` を選び、12ターゲットすべてが600秒の設定で成功した。
初回の定期実行と、最終構成に揃えた非文書 PR 初回成功20件の p95 は引き続き受けいれ条件になる。

### 比較方法

通常の結合テストと WASI の変更は別の workflow で比較した。
各比較で3組を実行し、候補と対照は同じソースと同じ種類の ubuntu-24.04 runner を使った。
対象外のジョブの時間は同じ run の値を両構成に使い、分類時間と各構成の最長ジョブを合算した。
ネイティブの Cargo 依存キャッシュは復元だけに使い、ビルド出力は各ジョブで生成した。
比較 workflow の結果は本番の予算集計から外した。

### 通常の結合テストの配分

[Linux のタイミング計測](https://github.com/tett23/emet/actions/runs/49100646298) では、結合テスト42件についてコンパイル時間と実行時間の和をターゲットごとに3回測った。
[Emet ADR 0058](../adr/0058-balance-native-integration-shards.md) の配分にその中央値を重みとして使うと、現行の重みの和102.53秒と143.43秒は122.49秒と123.47秒になった。
この和は配分の指標であり、並行に動く Cargo 全体の時間は別に測った。

[結合テスト比較](https://github.com/tett23/emet/actions/runs/49101041432) の結果は次のとおりだった。

| 構成 | 遅い方の結合テストジョブ3件 (秒) | 同中央値 (秒) | CI クリティカルパス3件 (秒) |
| --- | --- | ---: | --- |
| 名前順の偶奇 | 207、176、174 | 176 | 213、208、208 |
| Linux 実測重み | 149、186、190 | 186 | 208、208、208 |

重みの差は縮まったが、遅い方のジョブの実測中央値は10秒増えた。
実運用では名前順の偶奇で配分する。

### WASI の分割

[Emet ADR 0059](../adr/0059-split-wasi-integration-checks.md) の [WASI 比較](https://github.com/tett23/emet/actions/runs/49100907394) では、`adr0037` と残り4ターゲットを二つのジョブに分けた場合を測った。
分類は6秒で、WASI を除いた最長ジョブは183秒だった。

| 構成 | CI クリティカルパス3件 (秒) | 中央値 (秒) | 最大 (秒) | WASI ジョブ延べ時間の中央値 (秒) |
| --- | --- | ---: | ---: | ---: |
| 1ジョブ | 251、202、210 | 210 | 251 | 204 |
| 2ジョブ | 213、189、200 | 200 | 213 | 360 |

いずれの構成でも内側の Cargo 呼び出しは各試行で12件だった。
ログで `Compiling emet` を出した呼び出しは1ジョブで各5件、分割後は6〜7件だった。
分割によって中央値と最大値が短くなったため、延べ時間の増加を確認した上で2ジョブを採用した。
[実装 PR #73 の通常 CI](https://github.com/tett23/emet/actions/runs/49101521630) は、`rust-wasi-core` が216秒、`rust-wasi-regressions` が151秒で、分類を含むクリティカルパスは226秒だった。

## WASI と LSP のホストビルド削減

[Emet ADR 0060](../adr/0060-remove-redundant-host-builds-from-ci.md) は、WASI コアのホスト検査を標準ライブラリだけでビルドし、LSP の決定的な回帰テストを通常の結合テストへ移す。
これにより LSP の専用ジョブは release バイナリで既存の4項目を計測する。

[比較 run](https://github.com/tett23/emet/actions/runs/49103828520) は、現行構成と候補構成を ubuntu-24.04 runner で3組実行した。
対照は `9e04e20`、候補の実装は `1dba564` で、製品ソース、Cargo マニフェスト、ロックファイル、ビルドスクリプト、ツールチェーン設定は同じだった。
Cargo の依存ソースキャッシュを復元する条件を揃え、ビルド出力は各ジョブで生成した。
両構成に共通のジョブは同じ run の計測値を使った。分類は7秒で、共通ジョブでは `rust-wasi-regressions` の184秒が最長だった。

| 指標 | 現行の3件 (秒) | 候補の3件 (秒) | 中央値 (秒) |
| --- | --- | --- | --- |
| PR CI のクリティカルパス | 191、221、223 | 191、213、191 | 221 → 191 |
| WASI コア | 180、214、216 | 91、88、86 | 214 → 88 |
| LSP 予算 | 157、197、165 | 75、67、74 | 165 → 74 |
| 遅い方の通常の結合テストジョブ | 169、169、176 | 176、206、179 | 169 → 179 |
| 変更対象4ジョブの延べ時間 | 617、703、707 | 470、498、495 | 703 → 495 |

回帰テストを移した先の実行時間は増えたが、クリティカルパスの中央値と最大値はともに短くなった。
全29ジョブが成功したため、候補構成を採用する。
比較 workflow の実行は本番の予算履歴から外し、最終構成の非文書 PR の初回成功20件で p95 を確認する。

## 参照

- Emet の [CI ワークフロー](../../.github/workflows/ci.yml)、[計測スクリプト](../../scripts/ci/ci-latency.sh)、[fuzz スモークランナー](../../fuzz/run.sh)
- Rust の [コンパイラプロファイリングガイド](https://rustc-dev-guide.rust-lang.org/profiling.html) と [Cargo のタイミングレポート](https://doc.rust-lang.org/cargo/reference/timings.html)
- Rust Fuzz Book の [cargo-fuzz ガイド](https://rust-fuzz.github.io/book/cargo-fuzz/guide.html)
- GitHub Actions の [workflow artifact](https://docs.github.com/en/actions/concepts/workflows-and-actions/workflow-artifacts)
