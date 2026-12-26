# ADR 0175: wasm32-wasip1 で Haskell の出力を WASI に書く

Status: proposed

## 文脈

`wasm32-wasip1` の成果物で、Haskell の `putStrLn` を呼ぶプログラムは、`wasmtime` だけでは始まらない。
成果物が `golem_host.rt_hput_bytes` を読み込み、`wasmtime` はこの関数を持たないためである。
Emet の `main` の結果は WASI の `fd_write` で書くので、同じ成果物の中で、出力の道が二つに分かれている。

この読み込みは、[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) が決めた契約である。
実行側のホストが `golem_host` の関数を用意する前提で、[ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md) と [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) の試験が、読み込みがあることを確かめている。

このため、[ADR 0159](0159-evaluate-imported-haskell-values-once.md) の循環の誤りの前に書いた出力が残ることを、`wasm32-wasip1` の試験で確かめられない。

この ADR は、WASI だけで動かせるプログラムの読み込みを、WASI の関数に置き換える。

## 調査した事項

調べた emet は `b9e5d916`、mimoid は、その固定の `cf377023`、`wasmtime` は 50.0.1 である。

### mimoid の設定

mimoid には、`golem_host` の効果を WASI の関数で書く設定が既にある。
`CompileOptions::rt_host_effects` を `RtHostEffects::Wasi` にすると、効果は次のように置き換わる（`crates/mimoid-wasm/src/wasm/wasi_host.rs` の `wasi_host_fn`）。

| 種類 | ホスト効果 | `Wasi` のときの動き |
| --- | --- | --- |
| 標準入出力 | `rt_putstr`、`rt_hput_bytes`、`rt_hget_some_into`、`rt_hclose`、`rt_hcheck`、`rt_hwait`、`rt_handle_encoding`、`rt_handle_set_encoding` | WASI の関数か、中の状態で行う |
| 引数、環境変数、待ち | `rt_arg_into`、`rt_env_into`、`rt_thread_delay` | WASI の関数で行う |
| ファイル | `rt_does_file_exist`、`rt_file_size`、`rt_hopen` など 20 個 | いつも `-3` を返す |
| ほか | 上に無い `rt_` の効果 | コンパイルの誤り `host effect '…' has no WASI implementation` |

既定は `Import` で、`golem_host` を読み込む。
`tett23/mimoid ADR 0196` は、emet の契約を変えないために、既定を変えなかった。
emet は、この設定を渡していない（`src/compiler/mod.rs` の `mimoid_options_from_build_config`）。

### 試した結果

二つの設定で、Haskell の入出力を呼ぶプログラムを `wasmtime run` で動かした。

| 呼ぶ関数 | 読み込む `golem_host` の関数（`Import`） | `Wasi` の結果 |
| --- | --- | --- |
| `putStrLn "before"` | `rt_hput_bytes` | `before` を書く |
| `hPutStrLn stderr "err"` | `rt_hput_bytes` | 標準エラー出力に `err` を書く |
| `Data.ByteString.getContents` と `hPut stdout` | `rt_hget_some_into`、`rt_hclose`、`rt_hput_bytes` | 標準入力を、そのまま書く |
| `getArgs` | `rt_arg_into`、`rt_hput_bytes` | `[]` を書く |
| `doesFileExist` | `rt_does_file_exist`、`rt_hput_bytes` | `False` を書く |
| `readFile` | `rt_file_size`、`rt_read_file_into`、`rt_hput_bytes` | `mimoid: runtime error 9: uncaught exception` を書き、終了コード 70 で終わる |

`Import` では、どのプログラムも `unknown import` で始まらない。

Emet の `8b6e14a` で、出力の後に循環する試験を実行した。
ネイティブでは、標準出力に `before` を書き、束縛名を含む診断と終了コード `70` が得られた。
wasm は、標準の Wasmtime 実行で `golem_host::rt_putstr` の未定義を報告した。
mimoid の `languages/haskell/tests/adr0301.rs` にあるホスト関数を Node の WASI 実行に供給すると、同じ試験が通った。

固定が `3707622` の版で、いつも `Wasi` にして試験も動かした。
循環の誤りの前に出力する試験は通り、`tests/adr0117.rs` と `tests/adr0120.rs` の読み込みの試験は、`golem_host` が無いので失敗した。

### ファイルを調べる関数

いつも `Wasi` にすると、`doesFileExist` が黙って誤る。
`System.Directory` の `doesFileExist` は、結果が `1` のときだけ `True` を返すので（`languages/haskell/lib/System/Directory.hs`）、`-3` は `False` になる。
ファイルがあっても「無い」と答え、誤りは出ない。
`readFile` などは、`-3` を例外にするので、黙っては誤らない。

## 決定

`wasm32-wasip1` の実行形式は、入口から届く `golem_host` の効果が、上の表の「標準入出力」と「引数、環境変数、待ち」の行のものだけなら、WASI の関数を使う。

ほかの `golem_host` の効果に一つでも届くなら、今と同じく、全ての効果を `golem_host` から読み込む。
ホストの無い `wasmtime` では、今と同じく始まらないので、ファイルの有無を黙って誤ることは無い。
mimoid が後で足した効果も、emet の表に足すまでは、この扱いになる。

埋め込み API（`EmbedCompileOptions`）と `wasm32-unknown-unknown` は変えない。
呼び出し側がホストの関数を用意する使いかたのためである。

この決定は、[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) の `wasm32-wasip1` の契約のうち、WASI だけで動かせるプログラムの部分を置き換える。

## 実装すること

この変更は、mimoid の `cf377023` と同じ WASI ホスト効果を持つコミットを Emet が固定した後に入れる。
以前の固定 `3707622` の `wasi_host_fn` が扱う標準入出力は、`rt_putstr`、`rt_hput_bytes`、`rt_hget_some_into` の三つに限られる。
Emet の `7db3ae0` が固定する `fb775e01` は `cf377023` に32ビットのビルド修正を加えた版であり、WASI ホスト効果の実装は同じである。

1. 入口から届く `golem_host` の効果を集める。到達の計算は、`src/compiler/backend_support.rs` のものを使う。
2. 届く効果が決定の範囲に収まるとき、mimoid に渡す `rt_host_effects` を `Wasi` にする。
3. CLI が複数の mcore バイナリーをつなぐ場合も、実行形式の入口から届く効果を使って判定する。公開関数 `link_mcore_binaries_with_mimoid` は、呼び出し側が渡した `CompileOptions` を引き続き使う。
4. `docs/specifications.md` の `golem_host` の契約の項を、同じ変更で直す。

## 不変条件

- I1: 届く `rt_` の効果が決定の範囲に収まる `wasm32-wasip1` の成果物は、`golem_host` を読み込まない。
- I2: ほかの `golem_host` の効果に届く成果物は、読み込みが今と同じである。
- I3: I1 の成果物の標準出力、標準エラー出力、終了コードは、ネイティブと一致する。
- I4: 埋め込み API の成果物は、バイト単位で今と同じである。

## 事例

| プログラム | 結果 | 不変条件 |
| --- | --- | --- |
| Haskell の `putStrLn "before"` の後で、Haskell の値が循環する | `wasmtime` で `before` を書き、終了コード 70 で終わる | I1, I3 |
| `Data.ByteString` の `getContents` の値を `hPut stdout` に渡す | 標準入力を、そのまま標準出力に書く | I1, I3 |
| `getArgs` の長さを返す | `wasmtime run` に渡した引数の数になる | I1, I3 |
| `doesFileExist` だけを呼ぶ | `golem_host.rt_does_file_exist` を読み込む | I2 |
| `doesFileExist` と `putStrLn` を呼ぶ | 二つの効果とも `golem_host` から読み込む | I2 |

## 受けいれ条件

- A1: 事例が、`wasmtime` か、成果物の読み込みの検査で、表のとおりになる。
- A2: `tests/adr0117.rs` と `tests/adr0120.rs` が、変えずに通る。どちらの読み込みの試験も、ファイルの効果に届く。
- A3: 同じ mimoid の固定で変更の前後をビルドし、`tests/adr0120.rs` の Haskell 依存を含む入力を、同じ `EmbedCompileOptions` で埋め込み API に渡す。変更の前後の wasm がバイト単位で一致する。

## 確かめかた

I1 と I2 は、成果物の読み込みの名前を調べる。
I3 は、同じプログラムをネイティブと `wasmtime` で動かして比べる。
I4 は、変更の前後の成果物を比べる。

emet の到達の計算と、mimoid が最適化の後に残す効果は、一致しないことがある。
emet の計算のほうが広ければ、読み込みは今のまま残り、結果は誤らない。
どのくらい残るかは、まだ確かめていない。

## トレードオフ

**読み込みが、プログラムの中身で変わる。**
`doesFileExist` を一つ足すと、`putStrLn` も `golem_host` を要るようになる。
一つの成果物の中で二つの道を混ぜないほうが、足りない関数を始動のときに示せる。

**標準出力を `golem_host` で横取りするホストは、横取りできなくなる。**
横取りするには、WASI の `fd_write` を差し替えるか、埋め込み API を使う。

**効果の名前の表を、emet にも持つ。**
mimoid の表は公開されていないためである。
表が古くても、読み込みが残るだけで、結果は誤らない。

採らなかった案は、次のとおりである。

| 案 | 採らない理由 |
| --- | --- |
| いつも `Wasi` にする | `doesFileExist` が、黙って `False` を返す |
| 今のままにする | Haskell の出力を使うプログラムを、`wasmtime` だけで動かせない |
| ファイルの効果も WASI で書く | 前もって開いたディレクトリの扱いを決める必要があり、mimoid の変更になる。この ADR の後でもできる |
| ファイルの効果をビルドの誤りにする | `golem_host` を用意するホストで今動くプログラムが、通らなくなる |
