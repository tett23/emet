# ADR 0071: mimoid でコンパイルした peg-hs のパーサーを組み込む

Status: accepted-pending

## 文脈

[ADR 0063](0063-parse-sources-with-peg-hs.md) は、ソースの解析を peg-hs に置き換えた。
解析の手段は、ホストのコールバック、libpeghs、外部の `peg-hs parse --interpret --format cbor` の順に選ぶ。
libpeghs と外部 CLI は、どちらも文法をインタプリタで解く。

インタプリタは遅い。
調査（[docs/research/2026-12-14-lsp-didchange-after-peg-hs.md](../research/2026-12-14-lsp-didchange-after-peg-hs.md)）では、4 KB の文書の解析に libpeghs で約 200 ms かかり、時間は文書の長さに比例した。
文法から生成した Haskell のパーサーを GHC の `-O2` でコンパイルすると、既定の RTS で約 3 倍速かった（4 KB の入力で 0.19 s から 0.066 s、33 KB で 1.66 s から 0.57 s、インタプリタの時間は文法の読み込みを含む）。
しかし、GHC でコンパイルしたパーサーは GHC の実行時システムを要し、静的な musl のビルドと wasm32 では libpeghs と同じく使えない。

リポジトリの持ち主は、2026-12-14 に、生成した Haskell のパーサーを [mimoid](https://github.com/tett23/mimoid) でコンパイルして Emet に組み込むと決めた。
mimoid は Emet がすでに依存している Rust のコンパイラのバックエンドで、GHC の実行時システムを使わずにネイティブと wasm のコードを作る。
持ち主は、今の mimoid が足りなくてもこの経路を使い、実際に使う経路で peg-hs と mimoid を速くすると決めた。

この ADR は、mimoid でコンパイルしたパーサーを Emet の解析の手段に足し、既定にするまでの段を決める。
ただし、今の mimoid では MCOR を作れないので、実装は [peg-hs ADR 0136](https://github.com/tett23/peg-hs/blob/main/docs/adr/0136-compile-generated-parsers-with-mimoid.md) の `A2` を満たした後に始める（「実装を始める条件」の節）。
言語サーバーの予算（[ADR 0030](0030-lsp-and-ci-performance-budgets.md)）は、この ADR ではなく [ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) の使い回しで満たす。

## 調査した事項

調べたのは Emet の `feat/adr-0063-stage2` の `07706e2`、peg-hs `6643a4119444992d3e0ea0818041db06abeb0fe6`、mimoid `b620a21008682af91256ec03840c0c4cfae5c5f0` である。

### mimoid と Emet

Emet の `Cargo.toml` は、mimoid を `rev = "b620a21008682af91256ec03840c0c4cfae5c5f0"`、`default-features = false` で依存に入れている。
Emet の `src/embed.rs` は、mimoid の `EmitKind` を使って Emet のプログラムをコンパイルする。

mimoid の第 1 級のターゲットは、`x86_64-unknown-linux-gnu`、`x86_64-unknown-linux-musl`、`aarch64-unknown-linux-gnu`、`aarch64-apple-darwin`、`wasm32-unknown-unknown`、`wasm32-wasip1`、`wasm32-wasip2` の 7 つである（mimoid の `README.md`）。
Emet の CI が作る musl の実行ファイルは `x86_64-unknown-linux-musl` で、第 1 級に含まれる。
mimoid の仕様書では、`wasm32-wasip1` の `--emit staticlib` の出力は `_start` を除いた `.wasm` のモジュールである。
この `.wasm` を、rustc が作る Emet の wasm に静的にリンクできるかは確かめていない。
mimoid のクレートの API（`compile_mcore_binary` など）で、`build.rs` の中から MCOR をネイティブの静的なライブラリにでき、その C の ABI を Rust から呼べるかも、まだ確かめていない。

### mimoid は今は生成したパーサーをコンパイルできない

mimoid の `languages/haskell` を作り、`peg-hs gen grammar/Emet.hpeg` が作ったモジュール（9,385 行）を渡すと、構文エラーで失敗した。
peg-runtime の `Peg/Runtime/Internal.hs` も構文エラーで失敗し、`newSTRef` を使う 6 行のプログラムは `unknown function 'newSTRef'` で失敗した。
`newtype`、`class`、`instance` を一つずつ使う 5 行のプログラムは、コンパイルでき、aarch64-apple-darwin で動いた。
peg-hs の側の手順と、mimoid に足りないものの一覧は、[peg-hs ADR 0136](https://github.com/tett23/peg-hs/blob/main/docs/adr/0136-compile-generated-parsers-with-mimoid.md) に書いた。

### 今の解析の手段

`src/parser_backend.rs` の `select_backend` は、コールバック、libpeghs、外部 CLI の順に選ぶ。
ホストのコールバックの型 `EmetParserCallback` は、UTF-8 のバイト列を受け取り、`{ cst, ast, errors }` の CBOR を返す。
`cst::try_parse_module` は、そのうち `cst` と `errors` だけを使う。

## 実装すること

### 実装を始める条件

この ADR の実装は、[peg-hs ADR 0136](https://github.com/tett23/peg-hs/blob/main/docs/adr/0136-compile-generated-parsers-with-mimoid.md) の `A2` を満たした後に始める。
`A2` は、mimoid でコンパイルした Emet のパーサーが libpeghs と同じ値を返すことを求める。
それより前には `grammar/Emet.mcor` を作れず、この ADR の `I1` から `I5` と `build.rs` の経路を確かめられないためである。
`A2` を満たすまで、Emet は今の解析の手段を使い、言語サーバーの予算は [ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) で満たす。

### パーサーの MCOR をリポジトリに置く

`grammar/Emet.mcor` を置く。
このファイルは、[peg-hs ADR 0136](https://github.com/tett23/peg-hs/blob/main/docs/adr/0136-compile-generated-parsers-with-mimoid.md) の `scripts/build-mimoid-parser.sh` が `grammar/Emet.hpeg` から作る MCOR である。
MCOR はターゲットによらない。
peg-hs の版は `scripts/setup-peg-hs.sh` の版、mimoid の版は `Cargo.toml` の版と同じにする。

`scripts/regen-parser-mcor.sh` を置き、`grammar/Emet.hpeg` から `grammar/Emet.mcor` を作り直す。
文法を変えたプルリクエストは、同じ変更で `grammar/Emet.mcor` も作り直す。
CI の `parser-mcor` のジョブは、`regen-parser-mcor.sh` の出力がリポジトリの `grammar/Emet.mcor` と同じバイト列であることを確かめる。

### ビルドで MCOR からコードを作る

機能 `mimoid-parser` を足す。
この機能を有効にしたビルドでは、`build.rs` が mimoid のクレートの API で `grammar/Emet.mcor` をビルドのターゲットの静的なライブラリにし、Emet にリンクする。
ビルドに GHC、peg-hs、libpeghs は要らない。

対象のターゲットは、`x86_64-unknown-linux-gnu`、`x86_64-unknown-linux-musl`、`aarch64-unknown-linux-gnu`、`aarch64-apple-darwin` とする。
`wasm32-wasip1` では、今までどおりホストが解析する（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
そのほかのターゲットで機能 `mimoid-parser` を有効にしたビルドは、`build.rs` がエラーで止める。

### 解析の手段の順

機能 `mimoid-parser` を有効にしたビルドでは、解析の手段を次の順で選ぶ。

1. ホストが登録した解析のコールバック
2. 組み込みのパーサー（`grammar/Emet.mcor` から作ったもの）
3. libpeghs
4. 外部の `peg-hs parse --interpret --format cbor`

組み込みのパーサーは、[peg-hs ADR 0136](https://github.com/tett23/peg-hs/blob/main/docs/adr/0136-compile-generated-parsers-with-mimoid.md) の `peghs_parse_cbor_cst` を呼び、返った CBOR を今と同じく `decode_peg_cbor` で読む。
組み込みのパーサーが 0、1、2 のほかを返したときは、`E01014` を報告し、次の手段に回らない。

### 段

この ADR は二つの段で入れる。

- **第 1 段**：機能 `mimoid-parser` を足し、既定では無効にする。CI に、機能を有効にしたビルドとテストのジョブを足す。このジョブは、結果を報告するだけでプルリクエストを止めない。
- **第 2 段**：第 1 段のジョブが main で通り、受けいれ条件の A2 から A4 を満たした後、機能 `mimoid-parser` を既定にし、ジョブを必須にする。

libpeghs と外部 CLI の手段を消すかは、第 2 段の後に別の ADR で決める。

## 実装しないこと

- GHC でコンパイルしたパーサー（`peg-hs ffi`）は組み込まない。GHC の実行時システムの制約が残る。
- `wasm32-wasip1` で組み込みのパーサーを使うことは、この ADR ではしない。mimoid の wasm の出力を Emet の wasm にリンクできるかを確かめた後に、別の ADR で決める。
- `grammar/Emet.mcor` をビルドのたびに文法から作ることはしない。ビルドに peg-hs と mimoid の Haskell のコマンドが要るようになるためである。
- 言語サーバーの予算を、この ADR の受けいれ条件にしない。予算は [ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) で満たす。
- mimoid に足りない機能は、Emet のリポジトリでは扱わない。mimoid と peg-hs のリポジトリで扱う。

## 型とデータ構造

```rust
pub enum ParserBackend {
    Callback(HostParser),
    /// The parser compiled from `grammar/Emet.mcor` (feature `mimoid-parser`).
    #[cfg(feature = "mimoid-parser")]
    Builtin,
    LibPegHs(Arc<LoadedPegGrammar>),
    Cli(PegHsConfig),
}
```

## 不変条件

- `I1`: どのソースでも、組み込みのパーサーの CBOR から復号した `cst` と `errors` は、libpeghs の `PEGHS_CBOR_CST`（[peg-hs ADR 0135](https://github.com/tett23/peg-hs/blob/main/docs/adr/0135-parse-without-the-ast-and-widen-the-allocation-area-in-libpeghs.md)）から復号したものと等しい。
- `I2`: どのソースでも、組み込みのパーサーで `parse_module_recover` が返す `Module` と診断は、libpeghs で返すものと等しい。
- `I3`: 機能 `mimoid-parser` を有効にしたビルドの実行ファイルは、GHC の実行時システムの記号（`hs_init`）を含まない。libpeghs は実行時に読み込む（`src/parser_backend.rs` の `load_libpeghs`）ので、libpeghs の手段が残ってもこの条件は変わらない。
- `I4`: 機能 `mimoid-parser` を有効にした `x86_64-unknown-linux-musl` の実行ファイルは、静的にリンクされている。
- `I5`: `scripts/regen-parser-mcor.sh` の出力は、リポジトリの `grammar/Emet.mcor` と同じバイト列である。
- `I6`: コールバックが登録されているときは、組み込みのパーサーを呼ばない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空のソース | libpeghs と同じ構文木と診断 | I1, I2 |
| 構文エラーの無いソース | libpeghs と同じ `Module` | I1, I2 |
| 構文エラーのあるソース | libpeghs と同じ構文エラーと回復 | I1, I2 |
| UTF-8 でないバイト列（FFI から） | libpeghs と同じ診断 | I1 |
| コールバックを登録したプロセス | コールバックだけが呼ばれる | I6 |

## 受けいれ条件

- `A1`: 第 1 段の CI のジョブがあり、結果を報告する。
- `A2`: `tests/fixtures/adr0063/` のすべての記録で I1 と I2 を満たす。
- `A3`: 4 つのネイティブのターゲットで、機能 `mimoid-parser` を有効にしたビルドが I3 と I4 を満たす。
- `A4`: `tests/fixtures/lsp_bench_202.emet` の全体の解析の時間を、組み込みのパーサーと libpeghs で測り、`docs/benchmarks/` に記録する。組み込みのパーサーが遅くても第 2 段に進むが、その場合は mimoid か peg-hs に速くする ADR か課題を作る。

## テスト設計

- `tests/` に `ADR 0071 I1, I2: ...` を足し、`tests/fixtures/adr0063/` の記録と標準ライブラリのソースで、組み込みのパーサーと libpeghs の結果を比べる。機能 `mimoid-parser` を有効にしたジョブで走らせる。
- `ADR 0071 I3: ...` と `ADR 0071 I4: ...` は、CI のジョブで実行ファイルの記号と動的なリンクの有無（`nm`、`file`）を確かめるシェルの試験とする。
- `ADR 0071 I5: ...` は `parser-mcor` のジョブで確かめる。
- `ADR 0071 I6: ...` は、偽のコールバックを登録して組み込みのパーサーが呼ばれないことを確かめる単体テストとする。
- A4 は手で測り、記録のコミットで確かめる。

## トレードオフ

MCOR をリポジトリに置くと、文法を変えるたびに生成物を作り直す手間が増え、レビューで中身を読めないバイナリが差分に入る。
代わりに、ビルドに GHC と peg-hs と mimoid の Haskell のコマンドが要らなくなり、musl のジョブのキャッシュ（[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md)、[ADR 0070](0070-fit-peg-hs-into-ci-and-fuzzing.md)）にも手を入れずに済む。
作り直しの漏れは、`parser-mcor` のジョブ（I5）で拾う。

mimoid がパーサーをコンパイルできるようになる時期は、mimoid の進み具合で決まる。
それまでこの ADR の実装は始まらず、組み込みのパーサーは使えない。
持ち主が実際に使う経路で mimoid を速くすると決めたので、この状態を受け入れる。
その間の言語サーバーの予算は、[ADR 0072](0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) で満たす。

組み込みのパーサーを解析の手段に足すと、手段は四つになる。
手段を減らすのは第 2 段の後に回し、今は libpeghs と外部 CLI を比べる相手として残す。

## 参考文献

- [docs/research/2026-12-14-lsp-didchange-after-peg-hs.md](../research/2026-12-14-lsp-didchange-after-peg-hs.md)
- [peg-hs ADR 0135](https://github.com/tett23/peg-hs/blob/main/docs/adr/0135-parse-without-the-ast-and-widen-the-allocation-area-in-libpeghs.md)、[peg-hs ADR 0136](https://github.com/tett23/peg-hs/blob/main/docs/adr/0136-compile-generated-parsers-with-mimoid.md)
- mimoid `b620a21`、`README.md`（第 1 級のターゲット）、`docs/specifications.md`（`--emit` と MCOR）
