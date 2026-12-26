# ADR 0176: peg-hs を HEAD（b4d5179）へ更新し、`emet check` のメモリーを減らす

Status: accepted-pending

## 文脈

Emet は、`scripts/setup-peg-hs.sh` が作る `peg-hs` の版を `758ba17ac10421e1ed44ac19466b00e566a635e8` に固定している（[ADR 0125](0125-sync-peg-hs-758ba17.md)）。
この版の `libpeghs` で解析すると、関数を 1600 段つないだプログラムの `emet check` が 1 GB を超える。
[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の A3 と [ADR 0155](0155-select-class-instances-by-type.md) の A5 は、このプログラムを常駐メモリ 1 GB 以内で検査することを求めているので、どちらもまだ満たせない。

この版の `libpeghs` には、解析の途中で永久に止まることがある不具合もある。
原因は、`libpeghs` が既定で使う非移動型 GC と、ビルドに使う GHC 9.10.3 の組み合わせである（[peg-hs ADR 0158](https://github.com/tett23/peg-hs/blob/b4d51798e4fbe344ccf54e8e5231fa6a3d793d49/docs/adr/0158-default-libpeghs-to-the-copying-gc.md)）。

peg-hs の `main` の先頭 `b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` は、既定をコピー GC に戻して、この不具合を避けている。
この ADR は、Emet の指定をこの版に上げる。

## 調査した事項

### 版の間の変更

`758ba17..b4d5179` の変更は、`docs/` の外では 10 ファイルだけである。
Emet に関わるものを、次の表に分けた。

| 項目 | 変更 | Emet への影響 |
| --- | --- | --- |
| GC の設定 | `packages/peg-clib/cbits/peghs.c` が、既定の `--nonmoving-gc` を外した（[peg-hs ADR 0158](https://github.com/tett23/peg-hs/blob/b4d51798e4fbe344ccf54e8e5231fa6a3d793d49/docs/adr/0158-default-libpeghs-to-the-copying-gc.md)） | メモリーが減り、上の停止が起きない |
| `peg-hs parse` | GHC で解析器を作るときに、作業ディレクトリのモジュールを使わない（[peg-hs ADR 0157](https://github.com/tett23/peg-hs/blob/b4d51798e4fbe344ccf54e8e5231fa6a3d793d49/docs/adr/0157-isolate-ghc-import-path-of-parse.md)） | なし。Emet はソースの解析に `--interpret` を付けるので、GHC で作る処理を通らない |
| C の API | `packages/peg-clib/include/peghs.h` と `packages/peg-clib/src/` は同じ | なし |
| CBOR の形 | `packages/peg-runtime/` は同じ | なし |
| 文法の読み方 | `packages/peg-grammar/` は同じ | なし |
| 作り方 | `scripts/build-peghs.sh` は同じ | なし |

残りの変更は、peg-hs の README、CHANGELOG、ヘルプ、試験である。

### メモリー

二つの版の `libpeghs` を、それぞれ `scripts/setup-peg-hs.sh` で作り、同じ `emet`（コミット `f78e9ce`）で比べた。
計算機は `Apple M1 Max`、OS は macOS 27.0（arm64）である。
`ulimit -s 8176` の下で、二つの版を交互に指定して `/usr/bin/time -l emet check` を 3 回ずつ動かした。
入力は 70,347 バイトの 1600 段のプログラムで、`PEG_HS` と `GHCRTS` を外し、各版の動的ライブラリを `LIBPEGHS` で指定した。

| libpeghs | 常駐メモリーの最小値（バイト） | 最大値（バイト） |
| --- | ---: | ---: |
| `758ba17` | 1240530944 | 1357725696 |
| `b4d5179` | 738410496 | 739000320 |

6 回とも終了コードは 0 だった。
`758ba17` は 3 回とも 1 GB を超え、`b4d5179` は 3 回とも 1 GB 未満だった。

### 試しに上げた結果

`b4d5179` の CLI と動的ライブラリを用意し、ローカルの試行用ブランチで関連テストを動かした。
初回のログは、親テストの集計で 263 件の成功と 1 件の失敗を記録している。
失敗した固定版テストは、仕様書に残す [ADR 0125](0125-sync-peg-hs-758ba17.md) の見出しとファイル名を、古い版への設定参照として検出した。
試行用ブランチでは、この履歴リンクを検査対象から外した。
修正後、`cargo test --offline --locked --test adr0125` で、固定版と CLI・動的ライブラリの解析結果を確かめる 2 件が通った。
1600 段の子プロセス試験も、`b4d5179` の動的ライブラリを指定して再実行し、9.62 秒で通った。

### mimoid が使う版

mimoid は、[mimoid ADR 0254](https://github.com/tett23/mimoid/blob/main/docs/adr/0254-update-peg-hs-head-b4d5179.md) で、`libpeghs` の版を `b4d5179` に上げた。
Emet が使う mimoid のコミット `fb775e01a6c0bed3d04fa6cf4c68834269005757` も、CI で `b4d5179` を使っている。
この ADR の後は、Emet と mimoid が同じ版の `peg-hs` を使う。

## 実装すること

- `scripts/setup-peg-hs.sh` の `peg_hs_rev` を、`b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` にする。
- `README.md`、`README.ja.md`、`docs/specifications.md` の版の表記を同じ値にし、`docs/specifications.md` の ADR の一覧にこの ADR を足す。
- `tests/adr0089.rs`、`tests/adr0096.rs`、`tests/adr0118.rs`、`tests/adr0125.rs`、`tests/adr0128.rs` にある版の値と、配置先のパスを直す。`tests/adr0125.rs` の固定版の試験は、名前を `adr0176_i1_…` に変える。
- 1600 段のプログラムを子プロセスで検査し、常駐メモリーが 1 GiB を超えたのを観測したら打ち切る回帰試験を、`tests/adr0154.rs` に足す。
- 1600 段と 60 回のプログラムを `b4d5179` で計った記録を、`docs/benchmarks/` に置く。
- [ADR 0125](0125-sync-peg-hs-758ba17.md) のステータスに、`不変条件の I1` をこの ADR が置き換えたことを記録する。

## 実装しないこと

- `Cargo.toml` と `Cargo.lock` の mimoid の版を変えること。
- `src/peg_json.rs` と、文法 `grammar/Emet.hpeg` を変えること。
- GHC の実行時の設定を Emet から渡すこと。

## 不変条件

- I1: `scripts/setup-peg-hs.sh`、README、仕様書、試験が指す `peg-hs` の版は、どれも `b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` である。`PEG_HS` か `LIBPEGHS` の配置先に `REVISION` があれば、その中身も同じである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| スクリプト、README、仕様書、試験の版の表記 | `b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` か、その短縮形 `b4d5179` | I1 |
| `758ba17` の `REVISION` がある配置先を `LIBPEGHS` に指定する | 試験が落ちる | I1 |
| `REVISION` が無い配置先を `LIBPEGHS` に指定する | 版を確かめずに進む | I1 |

## 受けいれ条件

- A1: `b4d5179` の `libpeghs` で、1600 段のプログラムの `emet check` が、スタック 8 MB、最大常駐メモリー 1 GB（1,000,000,000 バイト）以内で終わる。
- A2: 既存の試験が、版の表記のほかに期待する値を変えずに、`b4d5179` で通る。

A1 を満たせば、[ADR 0154](0154-pass-dictionaries-for-growing-types.md) の A3 と [ADR 0155](0155-select-class-instances-by-type.md) の A5 の、1600 段の条件も満たす。

## テスト設計

- I1 は、`tests/adr0125.rs` にある固定版の試験を `adr0176_i1_pinned_peg_hs_rev_matches_setup_docs_and_revision_file` に改めて確かめる。
- A1 の最大常駐メモリーは、上の「メモリー」の手順で `/usr/bin/time -l` を使って計る。
- `tests/adr0154.rs` の `adr0154_i1_a3_adr0176_a1_long_chain_uses_no_stack` は、8 MB のスタックで型検査が終わることを確かめる。子プロセスの常駐メモリーを 20 ms ごとに `ps` で読み、1 GiB を超えた場合か 60 秒に達した場合に打ち切る。
- A2 は、CI の全ての試験で確かめる。

## トレードオフ

コピー GC は、古い世代の GC の間、Haskell の全てのスレッドを止める。
[peg-hs ADR 0158](https://github.com/tett23/peg-hs/blob/b4d51798e4fbe344ccf54e8e5231fa6a3d793d49/docs/adr/0158-default-libpeghs-to-the-copying-gc.md) の計測では、38 KB の入力を解析し直す使い方で、1 回の CPU 時間は 677 ms から 621 ms に減った。
Emet で一番長く止まる時間は計っていない。

`758ba17` のまま、`emet` が環境変数 `GHCRTS` で GC を選ぶ案は採らない。
利用者が設定した `GHCRTS` を上書きするか、二つを混ぜることになり、版を上げるより複雑になるためである。

スクリプトの内容が変わるので、CI の `peg-hs` のキャッシュは一度作り直しになる。
手元で `758ba17` を使っている人も、新しい配置先に作り直す必要がある。

## 参考文献

- [ADR 0125: peg-hs を HEAD（758ba17）へ更新する](0125-sync-peg-hs-758ba17.md)
- [ADR 0154: 型引数が際限なく大きくなる関数に、複製の代わりにインスタンスの辞書を渡す](0154-pass-dictionaries-for-growing-types.md)
- [ADR 0155: 利用者のクラスのインスタンスを型で選び、文脈をメソッドの本体に渡す](0155-select-class-instances-by-type.md)
- [peg-hs ADR 0158](https://github.com/tett23/peg-hs/blob/b4d51798e4fbe344ccf54e8e5231fa6a3d793d49/docs/adr/0158-default-libpeghs-to-the-copying-gc.md)
- [mimoid ADR 0254](https://github.com/tett23/mimoid/blob/main/docs/adr/0254-update-peg-hs-head-b4d5179.md)
