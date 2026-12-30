# [ADR 0183](../adr/0183-reduce-evaluator-instructions-without-changing-steps.md) の命令数と応答の比較

## 概要

golem が 6 冊の本を組むときに Emet へ送った要求を記録し、変更の前と後の Emet で再現した。
呼び出しの命令数は、chemistry で 38.8%、emet-generative-art で 69.1% 減り、受けいれ条件 A3 の 30% を満たした。
6 冊の応答は、ステップの数を含めて、すべてバイト単位で一致した。
ほかに、解放しない名前が占めるメモリー（A4）と、呼び出しの後にサンクが残るか（A5）を記録する。

## 測定経路

```mermaid
flowchart TD
  Book["見本の本とマニュアル"] --> Build["記録の道具を入れた Emet を持つ golem"]
  Build --> Record["要求、応答、構文木の記録"]
  Record --> Base["変更前の Emet で再現"]
  Record --> Changed["変更後の Emet で再現"]
  Base --> Judge["命令数の比較と、応答のバイト単位の比較"]
  Changed --> Judge
```

## 環境と方法

- **マシン**: Apple M1 Max（10 コア、64 GB）、macOS 27.0（arm64）、Rust 1.100.0。
- **変更前**: Emet 03351bf。
- **変更後**: Emet e6b2817。
  この版は、9a51fd4 に [ADR 0183](../adr/0183-reduce-evaluator-instructions-without-changing-steps.md) の変更を足したものである。
- **記録した版**: Emet 9a51fd4 に、枝 `poc/ir-optimisation` の `src/ffi_record.rs` と、その呼び出しを足したもの。
  評価器のコード（`src/eval.rs` と `src/eval/`）は 03351bf と同じである。
  golem 18f4bb02 の公開関数の一覧の問い合わせが 9a51fd4 の C ABI を使うので、03351bf では記録できない。
- **本**: golem 18f4bb02 の見本 5 冊とマニュアル。
- **再現の道具**: 同じ枝の `src/bin/emet-replay.rs`。
  変更前と変更後の両方に、この道具と、命令数を読む `src/ir_counts.rs` だけを足した。
- **指標**: 呼び出しごとに `proc_pid_rusage` で読んだ退役命令数の合計。
- **回数**: 変更前と変更後を交互に 3 回ずつ動かし、中央値を採った。
- **負荷**: 1 分のロードアベレージは 27〜40 であった。

## 呼び出しの命令数

単位は G（10 億）である。
揺れは、3 回の値の最大と最小の差を、中央値で割った値の、前と後の大きいほうである。

| 本 | 呼び出し | 前 | 後 | 増減 | 揺れ | 違う応答 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| chemistry | 66 | 203.51 | 124.51 | −38.8% | 0.2% | 0 |
| emet-generative-art | 100 | 8.770 | 2.712 | −69.1% | 0.5% | 0 |
| emet-book | 20 | 1.698 | 0.796 | −53.1% | 0.3% | 0 |
| regex-engine | 18 | 0.783 | 0.307 | −60.8% | 0.4% | 0 |
| green-inks | 14 | 0.440 | 0.148 | −66.5% | 1.7% | 0 |
| manual | 49 | 0.548 | 0.149 | −72.8% | 4.6% | 0 |

「違う応答」は、記録した応答と、バイト列か戻り値が違う数で、前と後のどちらでも 0 であった。
変更前と変更後の応答をつないだファイルも、`cmp` で一致した。

再現のプロセスの最大の常駐メモリーは、chemistry で 681 から 485 MB に、emet-generative-art で 548 から 168 MB に減った。
この差と、プロジェクトの読み込みの命令数の差には、[ADR 0180](../adr/0180-share-parsed-modules-between-entry-points.md) の効き目が混じる。
9a51fd4 は [ADR 0180](../adr/0180-share-parsed-modules-between-entry-points.md) を含み、03351bf は含まないからである。
[ADR 0180](../adr/0180-share-parsed-modules-between-entry-points.md) は評価器を変えないので、呼び出しの命令数の差は [ADR 0183](../adr/0183-reduce-evaluator-instructions-without-changing-steps.md) の効き目とみなした。

golem のビルド全体の命令数は、この版では測っていない。

## 解放しない名前のメモリー

新しい構成子と型の名前を 100 個含むソースを、同じプロセスで 1,000 回読み込み、そのたびに関数を一つ呼んだ。
名前は 50 個から 100,076 個に増えた。
占めるメモリーは 3,200 から 6,479,264 バイトに増え、増えた量は A4 の上限 16 MB より小さい。
この値は、文字列の長さと表の容量から計算したもので、プロセスの常駐メモリーではない。

## 呼び出しの後に残るサンク

`lazy` のリストを使う三つの関数を、値を返すとき、診断で終わるとき、0 から 299 までの上限で止まるときに分けて呼び、`PENDING_LAZY_LIST` を調べた。
どの場合も、サンクは残らなかった。
プログラムを戻した時点でこの変数が空であることは、サンクをわざと残した状態から戻すテストで確かめた。

## 再現

1. `poc/ir-optimisation` の `src/ffi_record.rs` と `src/ir_counts.rs` を 9a51fd4 に置き、`git diff 03351bf 79e9c0d -- src/ffi.rs src/parser_backend.rs src/lib.rs` を当てて、`cargo build --release --locked --lib` で `libemet.a` を作る。
2. golem の `third_party/emet` の `libemet.a` と同じく `rust_eh_personality` の名前を変え、golem の実行ファイルをこれとリンクする。
3. 本のフォルダーで、`EMET_RECORD=<記録のフォルダー> golem build --target pdf --format json --no-notices` を動かす。
4. 03351bf と e6b2817 のそれぞれに、`src/ir_counts.rs`、`src/bin/emet-replay.rs`、`src/lib.rs` の `pub mod ir_counts;` を足し、`cargo build --release --locked --bin emet-replay` で道具を作る。
5. `emet-replay --write <応答のファイル> <記録>.rec` を交互に動かし、`calls=` の後の命令数と `different=` の数を読む。

名前とサンクの値は、`cargo test --locked --lib kept_program_tests -- --nocapture` が出し、確かめる。
記録は 6 冊で合わせて約 194 MB あるので、リポジトリに入れていない。
