# peg-hs に切り替えた後の LSP didChange の遅さ（2026-12-14）

## 概要

[ADR 0063](../adr/0063-parse-sources-with-peg-hs.md) の第 2 段（既定の構文解析を peg-hs に切り替え、手書きのパーサーを消した `feat/adr-0063-stage2`）で、`didChange` の中央値は `0.73` ms から約 `200` ms に延び、[ADR 0030](../adr/0030-lsp-and-ci-performance-budgets.md) の予算 `16` ms を 12 倍ほど超えた。
この文書は、その時間の内訳を計測とプロファイラで分け、対応の案を emet と peg-hs のどちらで行うものかとともに並べる。

結論から書くと、時間のほぼすべては peg-hs の文法インタプリタの中にある。
macOS の `sample` では、`didChange` の処理のサンプルの約 96% が `libpeghs` の `peghs_parse` の中にあり、emet 側（CBOR の解読、構文木から `Module` への変換、型検査）は合わせて約 3% だった [M3]。
プロセスの起動は原因ではない。
外部の `peg-hs` を毎回起動する経路は `210.8` ms、プロセスの中で `libpeghs` を呼ぶ経路は `199.2` ms で、差は約 `12` ms しかない [M1]。

インタプリタの中では、次の三つが時間を食っている。

- **同じ入力を 2 回解析している。** `libpeghs` の `peghs_parse` は、構文木（CST）を作る解析と、AST の値を作る解析を別々に走らせる。emet は CST と構文の誤りしか使わず、AST を読まない。GHC のプロファイルでは、文法の読み込みを除いた時間の約 46% が AST のための 2 回目の解析だった [G1, C1, C2]。
- **GC が重い。** `libpeghs` は GHC の実行時システム（RTS）を既定の割り当て領域で起動する。4 KB の入力に 1 回あたり約 360 MB を割り当て（CLI の `+RTS -s`）、`sample` ではサンプルの約半分が RTS の GC だった。`GHCRTS=-A64m` で `168` ms、`-A256m` で `120` ms に縮んだ [M2, M3]。
- **解析そのものが遅い。** GC を減らす設定（`GHCRTS="-A256m -H512m"`）でも、4 KB の入力で約 100 ms かかる。1 バイトあたり約 50 µs で、入力の長さにほぼ比例する [M4]。文法から生成して `-O2` でコンパイルしたパーサーは、同じ入力を約 5 倍速く解析した [M5]。

このため、peg-hs 側の対策（2 回目の解析を止める、RTS の割り当て領域を広げる）を両方入れても、試作で測ると 4 KB の文書で `95.8` ms が残り、予算に届かない。
予算に届く案は、emet の LSP が最上位の宣言ごとに解析の結果を使い回す増分の解析である。
1 宣言（約 40 バイト）を解析し直すだけなら、今のインタプリタでも 1 回あたり 1〜2 ms で済む見込みである [M4]。
各案の効果、置き場所、確からしさは「対応の案」の表にまとめた。

## 測定経路

```mermaid
flowchart TD
  Edit["didChange（1 文字の置き換え）"] --> Update["LspServer::update_document"]
  Update --> Recover["recover_parsed_prefix → parse_module"]
  Recover --> Backend{"parser_backend::select_backend"}
  Backend -->|"libpeghs（プロセス内）"| Lib["peghs_parse<br/>CST の解析 + AST の解析 + CBOR"]
  Backend -->|"外部 CLI"| Cli["peg-hs parse --interpret --format cbor<br/>（起動のたびに文法を読む）"]
  Lib --> Decode["decode_peg_cbor（約 651 KB）"]
  Cli --> Decode
  Decode --> Conv["cst_to_module"]
  Conv --> Check["型検査、publishDiagnostics"]
  classDef hot fill:#fdd,stroke:#c00
  class Lib,Cli hot
```

赤い箱が、計測で時間の大半を占めると確かめた段である。
ほかの段の時間は `sample` のサンプル数から見積もった。

## 環境と方法

計測は 2026-12-14 に、Apple M1 Max（10 コア、64 GB）、macOS 27.0 で行った。
emet は `feat/adr-0063-stage2` の `07706e2` を、`CARGO_PROFILE_RELEASE_DEBUG=true cargo build --release --locked --bin emet`（rustc 1.100.0）でビルドした。
peg-hs は emet が固定する `6643a4119444992d3e0ea0818041db06abeb0fe6` で、`scripts/setup-peg-hs.sh` と同じ手順で作った CLI（`-with-rtsopts=-A64m` 付き）と `libpeghs.dylib`（GHC 9.10.3、threaded RTS）を使った。

`didChange` の時間は、[scripts/bench/lsp-budget.sh](../../scripts/bench/lsp-budget.sh) と同じ操作（[tests/fixtures/lsp_bench_202.emet](../../tests/fixtures/lsp_bench_202.emet)、4,273 バイト、トップレベル関数 100 本、ウォームアップ 3 回の後の 15 回の中央値）で測った。
経路は環境変数で選んだ。
`LIBPEGHS` に `libpeghs.dylib` を指定すると `libpeghs` の経路、`LIBPEGHS` を空にして `PEG_HS` に CLI を指定すると CLI の経路になる。
入力の長さを変える計測では、同じ形の関数を `n` 本並べた文書を作り、最終行の 1 文字を置き換えた。
このために、`lsp-budget.sh` の入力と編集する行を環境変数で変えられるようにした写しを手元で使った（コミットしていない）。

プロファイルは二つ採った。
emet のプロセスには、`didChange` を 100 回続けて送りながら `/usr/bin/sample <pid> 8 1` を当てた。
peg-hs には、同じ版を `cabal build exe:peg-hs --enable-profiling --profiling-detail=toplevel-functions` でビルドし、`peg-hs parse --interpret --format cbor grammar/Emet.hpeg <入力> +RTS -p` で GHC のコストセンターのプロファイルを採った。

## 結果

### 経路と RTS の設定による違い

同じ `lsp_bench_202.emet` で、`didChange` の中央値を経路と RTS の設定ごとに測った [M1, M2]。

| ケース | 指標と単位 | 反復数 | 値 | 切り替え前との比 |
| --- | --- | ---: | ---: | ---: |
| 切り替え前（手書きのパーサー、[ADR 0063](../adr/0063-parse-sources-with-peg-hs.md) 第 2 段の作業での計測） | 中央値（ms） | 15 | 0.73 | 1 |
| CLI（`peg-hs` を毎回起動） | 中央値（ms） | 15 | 210.8 | 289 |
| `libpeghs`、RTS は既定 | 中央値（ms） | 15 | 199.2 | 273 |
| `libpeghs`、`GHCRTS=-A16m` | 中央値（ms） | 15 | 200.5 | 275 |
| `libpeghs`、`GHCRTS=-A64m` | 中央値（ms） | 15 | 168.3 | 231 |
| `libpeghs`、`GHCRTS=-A256m` | 中央値（ms） | 15 | 120.1 | 165 |
| `libpeghs`、`GHCRTS="-A256m -H512m"` | 中央値（ms） | 15 | 101.7 | 139 |
| `libpeghs`、AST の解析を外した試作（RTS は既定） | 中央値（ms） | 15 | 140.5 | 192 |
| `libpeghs`、AST の解析を外した試作、`GHCRTS=-A64m` | 中央値（ms） | 15 | 95.8 | 131 |

AST の解析を外した試作の 2 行は [M6] による。
プロファイルでは AST の解析が時間の約 46% を占めたが、外して縮んだのは約 30% だった。
差の理由は確かめていない。

`libpeghs` の経路を同じ設定で繰り返すと、`197.6`〜`229.1` ms の幅で揺れた。
表の差のうち 10 ms 程度は揺れの中にある。

### 入力の長さとの関係

`libpeghs` の経路で、文書の長さを変えて `didChange` の中央値を測った [M4]。

| 関数の本数 | バイト数 | 既定の RTS（ms） | `GHCRTS=-A256m`（ms） |
| ---: | ---: | ---: | ---: |
| 5 | 212 | 6.1 | 4.8 |
| 25 | 1,052 | 54.4 | 25.4 |
| 50 | 2,102 | 100.0 | 52.6 |
| 100 | 4,202 | 229.1 | 125.1 |
| 200 | 8,402 | 430.0 | 246.2 |

時間は入力の長さにほぼ比例し、既定の RTS で 1 KB あたり約 50 ms かかる。
編集した場所によらず、毎回文書の全体を解析し直している。
[ADR 0030](../adr/0030-lsp-and-ci-performance-budgets.md) の計測入力（202 行）より長い文書では、この比例のとおり遅くなると見込む。

### 構文エラーのある文書

構文エラーのある文書では、`didChange` はさらに遅い。
`recover_parsed_prefix`（`src/lsp.rs`）は、まず文書の全体を解析し、構文エラーがあると、最上位の宣言の境界で文書の先頭部分を二分探索して、境界ごとに先頭部分を解析し直す。
`lsp_bench_202.emet` の 102 行目を `fn050 x = fn049 x + )` にした文書では、`libpeghs` の経路で `didChange` の中央値が `692.3` ms だった（構文エラーの無い同じ文書では `199.2` ms）[M7]。
編集の途中の文書は構文エラーを含むことが多いので、エディタでの体感はこちらの値に近い可能性がある。

### プロファイラで見た内訳

`sample` では、8 秒間のメインスレッドのサンプル 5,307 個のうち、5,291 個が `update_document` の下にあり、そのうち 5,104 個（96.2%）が `LoadedPegGrammar::parse_bytes` の中の `peghs_parse` の呼び出しの下だった [M3]。
同じ `parse_bytes` の中の CBOR の解読（`decode_peg_cbor`）は 160 個（3.0%）で、`cst_to_module` は数個だった。
8 秒間に約 40 回の `didChange` を処理したので、emet 側の処理は 1 回あたり約 4 ms にあたる。
`update_document` の外（JSON の読み書き、型検査の残り）は 16 サンプルしかなかった。

`peghs_parse` の下のサンプルを関数の自己時間でライブラリごとに足すと、次のとおりだった。

| 場所 | 自己時間のサンプル | 主な関数 |
| --- | ---: | --- |
| GHC の RTS | 2,593 | `evacuate1`（1,202）、`scavenge_block1`（620）、`alloc_for_copy`（272） |
| `libdyld`（スレッド局所変数の参照） | 581 | `_tlv_get_addr`。呼び出し元は RTS の GC の関数 |
| peg-hs の文法インタプリタ（`peg-grammar`） | 663 | `Peg.Grammar.Interpret` の `go15` など |
| peg-hs の実行時ライブラリ（`peg-runtime`） | 415 | メモ表と構文木の組み立て |
| `containers`、`text` など | 約 300 | `IntMap` の挿入など |

GC（RTS と、GC から呼ばれる `_tlv_get_addr`）だけで、`peghs_parse` の下の約 6 割を占める。

GHC のプロファイルでは、`interpretValueRecoverWith` の下に、同じ入力を読む解析が二つ並んでいた [G1]。
一つは CST を作る `interpretRecoverWith`、もう一つは AST の値を作る `runParserRecover` である [C1]。

| 段 | 4 KB の入力（全体の %） | 文法の読み込みを除いた割合 | 17 KB の入力（全体の %） |
| --- | ---: | ---: | ---: |
| 文法の読み込み（`loadGrammar`。`libpeghs` では 1 回だけ） | 29.2 | 対象外 | 12.4 |
| CST を作る解析（`interpretRecoverWith`） | 27.3 | 39 | 36.8 |
| AST を作る解析（`runParserRecover`） | 32.5 | 46 | 35.0 |
| CBOR への書き出し（`hPutCbor`） | 7.1 | 10 | 13.2 |

emet は AST を使わない。
`cst::try_parse_module` は `out.cst` と `out.errors` だけを `cst_to_module` に渡し、ホストのコールバックの経路では `ast` に `null` を入れて返している [C2]。
したがって、AST のための解析と、その CBOR の書き出しは、emet にとって捨てる仕事である。

自己時間の上位は、`memo`（メモ表、時間の 15〜17%、割り当ての 27〜28%）、`evalBody`、インタプリタの `parsers`、パーサーの `fmap` と `>>=` だった。
特定の一か所に集中してはおらず、インタプリタの作りそのものの費用が広く散らばっている。

### インタプリタとコンパイルしたパーサー

`peg-hs parse` は、`--interpret` を付けないと文法から Haskell のパーサーを生成してコンパイルし、そのパーサーで解析する [C3]。
同じ入力をコンパイルしたパーサーで解析した時間（プロセスの起動と CBOR の書き出しを含む）は次のとおりだった [M5]。

| パーサー | 4 KB（s） | 33 KB（s） | 割り当て（4 KB） |
| --- | ---: | ---: | ---: |
| インタプリタ（CLI、`-A64m`、文法の読み込みを含む） | 0.19 | 1.66 | 364 MB |
| 生成したパーサー、`peg-hs parse` の既定（`-O0`、既定の RTS） | 0.28 | 2.25 | 890 MB |
| 生成したパーサー、`-O2`、既定の RTS | 0.066 | 0.57 | 115 MB |
| 生成したパーサー、`-O2`、`-A64m` | 0.038 | 0.58 | 115 MB |

インタプリタ、`-O0`、`-O2` の三つのパーサーの出力の CBOR は、同じバイト列だった。
`peg-hs parse` は生成したパーサーを `-O0` でコンパイルする [C3] ので、既定ではインタプリタより遅い。
`-O2` でコンパイルすると、インタプリタの約 5 分の 1 の時間で済む。
ただし、`-O2` でも 4 KB に約 40 ms（プロセスの起動を含む）かかり、全体を毎回解析する限り予算には届かない。

### LSP の起動

`didChange` の予算の外だが、同じ原因で LSP の起動も遅くなっている。
初期化から `didOpen` の診断までに、標準ライブラリのモジュールを約 490 回解析する。
`libpeghs` の経路で約 `2.0` s、CLI の経路では約 `37` s かかった [M1]。

## 対応の案

効果は、上の計測から見積もった値である。
確からしさは、計測で直接確かめた案を「高」、計測からの外挿の案を「中」、作りの検討だけの案を「低」とした。

| # | 案 | 置き場所 | 見込む効果（4 KB の文書） | 確からしさ | 費用と注意 |
| --- | --- | --- | --- | --- | --- |
| A | `peghs_parse` に、AST を作らず CST と誤りだけを返す形式を足す | peg-hs（C ライブラリの API）、emet（その形式で呼ぶ） | 約 199 → 140.5 ms（約 30% 減） | 高（試作で計測） | API の追加なので peg-hs の ADR が要る。CLI の `--format cbor` にも同じ選択肢が要る |
| B | `libpeghs` の RTS の既定の割り当て領域を `-A64m` 程度に広げる | peg-hs（`peghs.c` の `rts_opts`） | 約 15%。A と合わせて 95.8 ms（約 52% 減） | 高（計測） | 常駐メモリが数十 MB 増える。`-A256m` はさらに速いがエディタの常駐としては重い |
| C | CBOR の形を詰める（範囲を長さだけにする、種類の名前を番号にする、`label: null` を省く） | peg-hs（形式）、emet（解読） | CBOR の書き出し（解析の約 10%）と emet の解読（約 4 ms）の大半 | 中 | 今の 651 KB は入力の約 150 倍。[peg-hs ADR 0134](https://github.com/tett23/peg-hs/blob/main/docs/adr/0134-expose-the-green-syntax-tree.md) の green tree に寄せるのが自然 |
| D | emet の LSP で、最上位の宣言ごとに解析の結果を使い回す（増分の解析） | emet（LSP）。peg-hs には、宣言の並びから解析を始める入口だけを頼む | 1 宣言の編集で 1〜2 ms。文書の長さによらない | 中（1 宣言の解析時間は計測、使い回しは未実装） | 境界の決め方、位置のずらし、全体の解析との一致の検査が要る。emet の ADR が要る |
| E | 生成して `-O2` でコンパイルした Emet 専用のパーサーを、`libpeghs` の代わりに使う | peg-hs（生成したパーサーをライブラリにする手順）、emet（ビルドと配布） | 解析が約 5 倍速くなる | 中（CLI で計測） | emet のビルドに GHC が要るか、文法の版ごとの事前ビルドが要る。文法 `grammar/Emet.hpeg` を実行時にバックエンドへ渡して解析する [ADR 0063](../adr/0063-parse-sources-with-peg-hs.md) の作りから外れる |
| F | インタプリタのメモ表と割り当てを減らす | peg-hs | 未見積もり | 低 | 自己時間が広く散らばっており、一か所の修正では縮まない。[peg-hs ADR 0129](https://github.com/tett23/peg-hs/blob/main/docs/adr/0129-selectively-disable-repetition-memoisation.md)（繰り返しのメモ化を選んで外す、未実装）が関わる |
| G | 標準ライブラリの解析結果を、版の hash を鍵にしてキャッシュする | emet | LSP の起動の 2 s（CLI では 37 s）の大半 | 中 | `didChange` には効かない |
| H | `_tlv_get_addr` の費用を、静的な `libpeghs.a` へのリンク（`--features peghs`）で減らせるか確かめる | emet（ビルドの選択）、peg-hs | 最大で `peghs_parse` の下の約 11% | 低（未確認） | 動的ライブラリの RTS がスレッド局所変数を毎回関数で引いているという推測による |

### 勧める順序

まず A と B を peg-hs で入れる。
どちらも小さな変更で、計測で効果を確かめてある。
ただし、二つを合わせても 4 KB の文書で 95.8 ms 残り、文書が長くなれば比例して延びるので、予算の問題は解けない。

予算を満たす本筋は D である。
emet の文法は、最上位の要素を `SepNl` で区切った並び（`Module <- Seps? (Item (Seps Item)*)? Seps? Sp !.`）として読み、誤りのある宣言は `SkipDecl` で次の区切りまで読み飛ばす。
このため、前の版の構文木の `Item` の境界を使えば、編集した範囲を含む宣言だけを解析し直し、ほかの宣言の部分木を使い回せる。
peg-hs の LSP は、自分の記法（`.hpeg`）について同じ作りを [peg-hs ADR 0071](https://github.com/tett23/peg-hs/blob/main/docs/adr/0071-incremental-parsing-in-the-language-server.md) で決めており、参考になる。
D を入れれば、`didChange` の時間は編集した宣言の大きさで決まり、インタプリタのままでも予算に収まる見込みである。

E は、D の後でも全体の解析（ファイルを開いたとき、`emet` のコマンドでのコンパイル）が遅すぎる場合の選択肢として残す。
emet のビルドと配布の作りを大きく変えるので、先に D の効果を確かめてから判断するのがよい。

この文書を書いた後、リポジトリの持ち主は、E を GHC ではなく mimoid でコンパイルする形で進め、D も別に進めると決めた。
決めた内容は、emet と peg-hs の ADR として提案している（2026-12-14 の時点でレビュー待ち）。

### 案 D の注意点

D には、確かめていない前提が三つある。

- **境界の決め方。** 括弧の中や、字下げで続く行の途中は、最上位の区切りではない。境界は文字列からではなく、前の版の構文木の `Item` の位置から取り、解析し直した範囲の終わりが前の版の境界と一致したときだけ使い回す。一致しなければ範囲を広げ、最後は全体を解析し直す。
- **位置のずらし。** 今の CST は、節ごとに文書の先頭からの位置（オフセット、行、桁）を持つ。使い回す部分木は、編集の後ろにあるものの位置をずらす必要がある。Rust の側でずらす費用は小さいと見込むが、未計測である。
- **全体の解析との一致。** 使い回した結果が、全体を解析し直した結果と一致することを、テストと fuzz で確かめる必要がある。手書きのパーサーの時代の `recover_parsed_prefix` は先頭から解析し直していたので、この検査はまだ無い。

## 限界

- 切り替え前の `0.73` ms は、この調査では測り直していない。`feat/adr-0063-stage2` の作業での計測の値である。
- 計測は 1 台の Mac でだけ行った。[ADR 0030](../adr/0030-lsp-and-ci-performance-budgets.md) の予算の合否は CI で決まり、CI での値は未計測である。
- 案 A の試作は、`libpeghs` の `parse` が `interpretValueRecover` の代わりに `interpretRecover` を呼び、`ast` を常に `null` にするように手元で書き換えたもので、peg-hs のテストは通していない。
- 案 C、D、E、G の効果は、計測からの見積もりであり、実装して測ってはいない。
- 案 H の `_tlv_get_addr` の原因は推測であり、未確認である。
- `didChange` のほかの予算（`semanticTokens/full`、`hover`、`completion`）は、`semanticTokens/full` を `libpeghs` で `0.153` ms と測ったほかは測っていない。

## 参考文献

- [M1] 計測。`LIBPEGHS=<libpeghs>/lib/shared/libpeghs.dylib EMET_BIN=target/release/emet sh scripts/bench/lsp-budget.sh didChange` と、`LIBPEGHS` を空にして `PEG_HS` に CLI を指定した同じコマンド。CLI の呼び出しは、引数と時刻を記録してから CLI を起動するシェルの写しで数えた（初期化と `didOpen` までに 490 回、その後は `didChange` 1 回につき 1 回）。
- [M2] 計測。[M1] の `libpeghs` の経路に `GHCRTS` を付けたもの。`libpeghs` は `rts_opts_enabled = RtsOptsAll` で RTS を起動するので、`GHCRTS` を読む（peg-hs `6643a41` の `packages/peg-clib/cbits/peghs.c`）。
- [M3] プロファイル。`/usr/bin/sample <pid> 8 1`。`didChange` を 100 回続けて送る間の emet のメインスレッド。`LIBPEGHS` は [M1] と同じ。
- [M4] 計測。`fnNNN :: Int -> Int` と `fnNNN x = fn(NNN-1) x + 1` を `n` 本並べた文書で、最終行の 1 文字を置き換えた `didChange` の中央値（15 回）。
- [M5] 計測。`peg-hs parse --format cbor [--ghc-arg -O2 --ghc-arg -rtsopts] grammar/Emet.hpeg <入力>` が `$XDG_CACHE_HOME/peg-hs/parse/<hash>/parse-json` に作るパーサーを、`parse-json cbor <入力> +RTS [-A64m] -s` で直接動かした。
- [M6] 計測。peg-hs `6643a41` の `packages/peg-clib/src/Peg/CLib.hs` の `parse` を、`interpretRecover` を呼んで `ast` を `null` にするよう書き換え、`scripts/build-peghs.sh` で作った `libpeghs.dylib` を [M1] と同じコマンドで 3 回ずつ測った（既定の RTS で `140.1`、`140.9`、`140.5` ms、`-A64m` で `95.4`、`95.8`、`98.2` ms）。表には 3 回の中央値を書いた。
- [M7] 計測。`lsp_bench_202.emet` の 102 行目を `fn050 x = fn049 x + )` に書き換えた文書で、[M4] と同じく最終行の 1 文字を置き換えた `didChange` の中央値（15 回）。
- [G1] プロファイル。peg-hs `6643a41` を `cabal build exe:peg-hs --enable-profiling --profiling-detail=toplevel-functions` でビルドし、`peg-hs parse --interpret --format cbor grammar/Emet.hpeg <入力> +RTS -p` で採った。入力は `lsp_bench_202.emet` と同じ形の 4,202 バイトと 16,802 バイトの文書。
- [C1] peg-hs `6643a4119444992d3e0ea0818041db06abeb0fe6`、`packages/peg-grammar/src/Peg/Grammar/Interpret.hs` の `interpretValueRecoverWith`（CST の解析と AST の解析を別々に走らせる）と、`packages/peg-clib/src/Peg/CLib.hs` の `parse`（`interpretValueRecover` を呼ぶ）。
- [C2] emet `07706e2`、`src/cst.rs` の `try_parse_module`（`out.cst` と `out.errors` だけを使う）とホストのコールバックの応答（`"ast"` に `null`）。
- [C3] peg-hs `6643a41`、`packages/peg-cli/app/Command/Parse.hs` の `build`（生成したパーサーを `ghc --make -O0` でコンパイルし、`--ghc-arg` をその後ろに足す）。
