# ADR 0180: 構文解析の結果を入口の間で共有し、読み込んだプログラムから公開関数の一覧を返す

Status: accepted-pending

## 文脈

ホストが同じソースを何度も Emet に渡すと、Emet はそのたびに構文解析の結果を作り直す。
golem は `.emet` のファイルを使う本を組むとき、関数のファイルごとに、読み込み、公開関数の一覧の問い合わせ、lint の問い合わせの 3 回、Emet を呼ぶ。
どの呼び出しも、プロジェクトのすべてのモジュールを読み直し、型を検査し直す。

この費用は、小さな本の組版の時間の大半を占める。
マニュアルの関数のファイル 14 個を取り込むだけの本では、組版の命令数が 26.7 から 27.7 G（G は 10 億）であった。
同じ本から取り込みを除くと、0.98 G であった。

しかも、同じソースを読み直して得る結果は、いつも同じである。
そこで、本 ADR は、結果を変えずに費用を減らす三つの変更を決める。

- 構文解析の結果である `Module` を、入口の間で共有する。
- peg-hs が返す CBOR を、中間の木を作らずに読む。
- 読み込んだプログラムから公開関数の一覧と診断を返す関数を、C ABI に足す。

## 用語

- **入口**: `emet_load_memory_project` や `emet_ide_query_cbor` のように、ホストが呼ぶ関数と、それに対応する Rust の公開 API。
- **コールバック**: ホストが `emet_set_parser_callback` で登録する、構文解析の関数（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
- **登録**: コールバックを一度登録してから、次に登録するか外すまでの間。
- **一般の復号器**: CBOR を `JsonValue` の木に変えてから `CstNode` に変える、今の復号の経路。

## 調査した事項

### 費用のかかる箇所

基準の版は、golem が固定している [c6a731c](https://github.com/tett23/emet/commit/c6a731cce594e5725c4b63f4ef3b4c71f9bfb1b5) である。
コードを読んで、次の三つを確かめた。

- [`parse_module_recover`](https://github.com/tett23/emet/blob/c6a731cce594e5725c4b63f4ef3b4c71f9bfb1b5/src/syntax.rs#L878) は、同じソースでも、呼ばれるたびにコールバックを呼び、`Module` を作り直す。
- [`decode_peg_cbor`](https://github.com/tett23/emet/blob/c6a731cce594e5725c4b63f4ef3b4c71f9bfb1b5/src/peg_json.rs#L1236) は、CBOR を一度 `JsonValue` の木にしてから、`CstNode` の木を作る。
- [`query_exports`](https://github.com/tett23/emet/blob/c6a731cce594e5725c4b63f4ef3b4c71f9bfb1b5/src/embed.rs#L670) は、読み込みと同じ検査をもう一度行う。
  要求の `closure_only`（[ADR 0035](0035-module-imports-exhaustiveness-and-load-time-effects.md)）は、この問い合わせには渡らない。

2026-12-30 の origin/main（[03351bf](https://github.com/tett23/emet/commit/03351bf)）でも、この三つは変わっていない。

### 試作の計測

三つの変更を、試作の枝 `poc/module-parse-cache` で一つずつ積み重ねて測った。
計測は 2026-12-30 に Apple M1 Max（10 コア、64 GB）の macOS 27.0 で行った。
ロードアベレージが 180 から 550 の間だったので、時間ではなく、`/usr/bin/time -l` の `instructions retired` で比べる。
測った本は、golem の `manual/functions/` の `book.emet`、`logo.emet`、`intro/` の 12 個を取り込み、本文が一行だけの本である。
どの値も、peg-hs の結果が golem のディスクのキャッシュにある状態で測った。

次の表の範囲は、すべての回の最小と最大である。
基準は 8 回測った。
そのうち最初の 2 回の CPU 時間は 7.1 秒と 7.2 秒で、のちの 6 回と離れているので、CPU の列から除いた。

| 版 | 命令数（G） | CPU（秒） | 最大の常駐メモリー（MB） |
| --- | --- | --- | --- |
| 基準 | 26.7–27.7 | 3.6–4.4 | 941–981 |
| `Module` の共有（[de116f2](https://github.com/tett23/emet/commit/de116f2559c46a3188c3b3031be13f789746a74b)）だけ | 8.4–9.3 | 1.3–1.6 | 972–977 |
| 加えて CBOR の直接の読み取り（[a643d57](https://github.com/tett23/emet/commit/a643d5782153278994e0aede9b81a3a829ae31d9)） | 5.4–6.8 | 0.9–1.4 | 899–939 |
| 加えて golem の文法の準備の遅延 | 5.0–5.2 | 0.7–0.8 | 889 |
| 加えて公開関数の一覧を返す関数（[f7e535b](https://github.com/tett23/emet/commit/f7e535b0676ba95a195deaf2624c6054f08a6b25)）と、golem でのその利用 | 3.1–3.3 | 0.5–0.6 | 863–864 |
| 加えて `ModuleUnit` での `Arc` の利用（[d69c9b1](https://github.com/tett23/emet/commit/d69c9b1cbf9e52af9efcfc6d0c04c3b951108172)） | 3.0–3.1 | 0.5–0.6 | 864–865 |

golem の側の変更は、golem の提案中の `root ADR 0860` で決める。

golem の使い手のマニュアルでは、基準が 252.0 と 260.3 G、すべての変更を入れた版が 227.4 と 227.9 G であった。
CPU 時間と常駐メモリーは回ごとの揺れが大きく、差を言えない。
経過時間は 118 と 124 秒から 139 と 150 秒になり、短くならなかった。

### 結果の一致

PDF の SHA-256 は、再現の本では表のすべての版で一致した。
マニュアルでは、PDF、`layout-map.json`、`pages.json` をつないだものの SHA-256 が、基準とすべての変更を入れた版で一致した。

診断は、誤りのある `.emet` を golem で組んだときと lint したときの出力 169 行を比べた。
入力は、構文、型、字句、`import` の誤りと、使われない `where` の束縛である。
すべての変更を入れた版の出力は、基準とバイト単位で一致した。
`Module` の共有だけの版では、比べていない。

### 測っていないこと

- CBOR の直接の読み取りだけを入れた版の費用。
- 共有する `Module` が使うメモリーの量と、LSP のように長く動くプロセスでの増え方。
- コールバックを使わない `emet` コマンドと `emet lsp` の費用。
- macOS の aarch64 のほかの環境。

## 実装すること

### `Module` を登録ごとに共有する

コールバックの登録ごとに、ソースの文字列をキーにして `Arc<Module>` を持つ表を置く。
構文解析の入口は、表に同じソースがあれば、コールバックを呼ばずにその `Module` を返す。

表に入れるのは、構文解析と `Module` への変換で診断が一つも出なかったソースだけとする。
診断はファイル名を持ち、同じソースが別の名前で渡されることがあるからである。
`Module` の中身は、ソースとコールバックだけで決まり、ファイル名にもエンジンの設定にもよらない。
そのため、設定の違うエンジンの間でも共有できる。

表のソースの長さの合計は、2 MiB までとする。
超えたら、最後に使ったのが古いものから捨てる。
一つで 2 MiB を超えるソースは、表に入れない。

二つのスレッドが同じソースを同時に初めて読むと、どちらもコールバックを呼ぶ。
結果は同じなので、待ち合わせはしない。

表は登録と一緒に捨てる。
構文解析の前に取り出した表へ結果を入れるので、途中で登録が替わっても、前の登録の結果は新しい表に入らない。

`ModuleUnit` は `Arc<Module>` を持ち、共有した `Module` を写さない。

### 決まった形の CBOR を直接読む

peg-hs は、構文エラーの無い結果を、いつも同じキーの順の CBOR で書く。
`decode_peg_cbor` は、まずこの形だけを受け付ける復号器を試し、`CstNode` の木を直接作る。
その復号器は、キーの順、`ast` が `null` であること、`errors` が空であること、整数と長さが最短の形であることを確かめる。
一つでも違えば、何も報告せずに、一般の復号器に任せる。

木は再帰せずに読み、深い入れ子でもスタックを使い切らない（[ADR 0068](0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)）。

### 読み込んだプログラムから公開関数の一覧を返す

C ABI に `emet_program_exports_cbor` を足す。
応答は、`emet_ide_query_cbor` の `exports` の問い合わせと同じ形の `exports` と `diagnostics` を持つ。
中身は読み込みのときに求めたもので、構文解析も型の検査も行わない。
`diagnostics` には、読み込みの検査で出た警告と notice が入る。

Rust の `LoadedProgram` には、同じ診断を返す `diagnostics()` を足す。

### 仕様書

`docs/specifications.md` の「字句、レイアウト、および構文規則」に、共有の条件と上限を書く。
「組み込みライブラリ API と C ABI」に、足した関数を書く。

## 実装しないこと

- 型の検査の結果は共有しない。
  すべての変更の後に残る費用の中で大きいが、`import` の先と設定によって結果が変わり、無効にする条件が増えるためである。
- 変換した `Module` をディスクに保存しない。
  この案は試していない。
  プロセスの中で共有した後に残る構文木の費用は、標本の割合から約 0.5 G と推定でき、保存の形式を守り続ける手間に見合わないと判断した。
- 既存の `exports` の問い合わせの振る舞いは変えない。
  読み込みに失敗するソースでも一覧を返すという、足す関数には無い働きがあるからである。
- コールバックを使わない経路（libpeghs と外部の `peg-hs`）では共有しない。

## 型とデータ構造

```rust
/// コールバックの登録と、その登録で得た `Module`。
struct Registered {
    host: HostParser,
    modules: Arc<ModuleCache>,
}

/// ソースの文字列から `Module` を引く表。Mutex で守る。
struct ModuleCache(Mutex<Entries>);

struct Entries {
    by_source: HashMap<Box<str>, Entry>,
    source_bytes: usize, // キーの長さの合計。2 MiB 以下
    clock: u64,
}

struct Entry {
    module: Arc<Module>,
    last_use: u64,
}

pub struct ModuleUnit {
    // ほかのフィールドは変えない
    pub(crate) ast: Option<Arc<Module>>, // 前は Option<Module>
}

impl LoadedProgram {
    pub fn diagnostics(&self) -> &DiagnosticBag;
}
```

```c
int32_t emet_program_exports_cbor(
    const EmetProgram *program,
    EmetBytes *out_resp_cbor
);
```

戻り値は、成功なら 0、`program` が NULL なら 2、内部のパニックなら -1 である。
応答の領域は、ほかの関数と同じく `emet_buffer_free` で解放する。

## 不変条件

- I1: 一つの登録の間、表に `Module` が残っているソースは、`Module` を得るためにはコールバックに渡らない。整形と LSP の字句は、構文木そのものが要るので、今までどおりコールバックに渡す。
- I2: 同じ入力への入口の応答は、値も診断も、表に `Module` があるときと無いときで等しい。
- I3: 構文解析で診断の出たソースは、表に残らない。
- I4: 新しい登録は、空の表で始まる。
- I5: 表のソースの長さの合計は、2 MiB を超えない。
- I6: `decode_peg_cbor` は、どのバイト列にも、一般の復号器と同じ結果を返す。
- I7: `emet_program_exports_cbor` の `exports` は、同じプロジェクトの入口のファイルへの `exports` の問い合わせの `exports` と等しい。
- I8: `emet_program_exports_cbor` は、コールバックを呼ばない。
- I9: `emet_program_exports_cbor` は、`program` が NULL なら 2 を返し、パニックしない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 同じプロジェクトを、別々のエンジンで二度読み込む | コールバックに渡るのは一度 | I1, I2 |
| 型の誤りがあるソースを二度読み込む | 二度とも同じ診断で、コールバックに渡るのは一度 | I1, I2 |
| 同じソースを、別のファイル名で読み込む | 診断の位置は、それぞれのファイル名を指す | I2 |
| 構文の誤りがあるソースを二度読み込む | 二度とも同じ診断で、コールバックは毎回呼ばれる | I2, I3 |
| 登録し直して、同じソースを読み込む | コールバックに一度渡る | I4 |
| 空のソース | ほかのソースと同じく共有する | I1, I5 |
| 合計がちょうど 2 MiB | 何も捨てない | I5 |
| 合計が 1 バイトあふれる | 最後に使ったのが最も古いものを捨てる | I5 |
| 一つで 2 MiB を超えるソース | 表に入れず、結果は変わらない | I2, I5 |
| 空のバイト列、途中で切れた CBOR、後ろに余分なバイトのある CBOR | 一般の復号器と同じ診断 | I6 |
| 最短でない長さ、違うキーの順、`null` でない `ast`、空でない `errors` | 一般の復号器と同じ結果 | I6 |
| 公開する宣言が無いプログラム | 空の `exports` | I7 |
| NULL の `program` | 戻り値は 2 | I9 |

## 受けいれ条件

- A1: 不変条件の表の行が、期待のとおりになる。
- A2: 既存のテストが、libpeghs のある CI ですべて通る。
- A3: golem を変えずに Emet だけを差し替えて、関数のファイル 14 個を取り込む本を組むと、命令数が基準の 30% 以下になる。
- A4: 同じ本と golem の使い手のマニュアルで、PDF と診断が基準と一致する。

A3 は、試作の計測で満たしている。
最も大きい 6.8 G と、最も小さい基準の 26.7 G を比べても、26% である。
A4 も、「結果の一致」に書いた範囲で満たしている。

A2 は未確認である。
計測したマシンに libpeghs が無く、`tests/adr0072.rs` の 2 件はそのために失敗し、残りは途中で止めた。
`tests/adr0075.rs` は動かしていない。
単体テスト 145 件と、動かした 13 個の統合テストのうち Windows 向けの 1 件を除くテストは通った。

## テスト設計

- `adr0180_i1_i2_i3_i4_modules_are_shared_within_a_registration`: 呼ばれた回数を数えるコールバックを登録し、表の最初の五つの行を確かめる。
  コールバックはプロセスに一つなので、専用の統合テストのファイルに置く。
- `adr0180_i5_kept_sources_stay_within_the_limit`: 小さな上限を渡した表で、空、ちょうど収まる、1 バイトあふれる、一つで上限を超える場合を確かめる。
- `adr0180_i6_clean_reader_agrees_with_the_general_decoder`: 決まった形の CBOR を、すべての位置で切ったものと、各バイトのビットを反転したものについて、一般の復号器の結果と比べる。
- `adr0180_i6_other_forms_go_to_the_general_decoder`: 最短でない長さ、違うキーの順、`ast` と `errors` のある CBOR を確かめる。
- `adr0180_i7_i8_i9_exports_of_a_program_match_the_query`: C ABI で読み込んだプログラムの一覧を、問い合わせの応答と比べる。
  公開する宣言が無いプログラムと NULL も確かめる。
- A3 と A4 は、手で計って記録する。
  golem の本と、命令数を数えられるマシンが要るためである。

試作には、ファイル名を替える行、空のソースの行、ちょうど 2 MiB の行、キーの順が違う行のテストが無い。
実装のときに足す。

## トレードオフ

ソースの文字列そのものをキーにすると、ソースの写しを最大 2 MiB 持つ。
ハッシュをキーにすればこの分は減るが、衝突したときに別のソースの `Module` を返す。
正しさを優先し、文字列を選んだ。

共有する `Module` は、プログラムを解放した後もメモリーに残る。
2 MiB はソースの長さの上限で、`Module` の大きさの上限ではない。
再現の本では最大の常駐メモリーは増えなかったが、上限まで使ったときの量は測っていない。

CBOR の読み手が二つになり、peg-hs の出力の形が変わると、速い経路は使われなくなる。
そのときも一般の復号器が同じ結果を返すので、正しさは変わらず、遅くなるだけである。
遅くなったことは、テストでは見つからない。

公開関数の一覧を返す関数を足す代わりに、読み込みの応答に一覧を含める案もある。
この案は、一覧を使わないホストにも変換の費用がかかり、既存の応答の形も変えるので採らない。

## 参考文献

- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- [ADR 0035: 取り込み解決、網羅性検査、および名前衝突診断の修正と閉包検査およびロード時エフェクト検証](0035-module-imports-exhaustiveness-and-load-time-effects.md)
- [ADR 0063: ソースの構文解析を peg-hs に置き換える](0063-parse-sources-with-peg-hs.md)
- [ADR 0068: 回復の一致をゆるめ、構文木を再帰なしでたどる](0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)
- [ADR 0129: プロセス全体のパーサコールバックの解放後参照防止と単体テストの分離](0129-isolate-parser-callback-and-synchronize-clear.md)
- [RFC 8949: Concise Binary Object Representation (CBOR)](https://www.rfc-editor.org/rfc/rfc8949.html)
