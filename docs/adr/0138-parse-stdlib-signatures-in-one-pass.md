# ADR 0138: 標準ライブラリの型シグネチャを一度の解析でまとめて読み、`emet check` の解析の回数を予算にする

Status: proposed

## 文脈

`emet check`（[ADR 0101](https://github.com/tett23/emet/blob/main/docs/adr/0101-add-check-subcommand.md)）は、コンパイルが通るかだけを速く確かめる入り口として加えた。
しかし、2 行のファイルを検査するだけで、手元の計測では 46 秒から 60 秒かかった。
`emet lint` も、8 行の見本 `examples/tests/Append.emet` に 43 秒かかった。
これらの時間は、ほかの作業で混んだ機械で測った目安である（「調査した事項」を参照）。

時間の大半は、外部の `peg-hs` を何百回も起動することに使われている。
[ADR 0063](https://github.com/tett23/emet/blob/main/docs/adr/0063-parse-sources-with-peg-hs.md) は、解析の手段をホストのコールバック、libpeghs、外部の `peg-hs parse --interpret --format cbor` の順に選ぶと決めた。
libpeghs が見つからない環境では、`parse_module` の一回の呼び出しが `peg-hs` の一回の起動になる。
そして型検査器は、標準ライブラリが公開する関数の型シグネチャを、シグネチャごとに別のソースとして解析している。

この ADR は、標準ライブラリの型シグネチャを一つのソースにまとめて一度で解析すると決める。
あわせて、最小のファイルを `emet check` したときの解析の回数を `docs/budgets.md` の予算にし、同じ退行を CI で見つける。
解析そのものの速さは、[ADR 0071](https://github.com/tett23/emet/blob/main/docs/adr/0071-embed-the-parser-compiled-by-mimoid.md)（mimoid でコンパイルしたパーサーの組み込み）が扱うので、この ADR では扱わない。

## 調査した事項

調査は 2026-12-22 に、macOS（10 コア）で emet `e8d33d3` のビルド（`~/.local/bin/emet`、`emet 0.1.0`）と `~/.local/bin/peg-hs`（`peg-hs 0.1.0.0`）で行った。
`LIBPEGHS` と `PEGHS_LIB_DIR` は設定しておらず、どの計測でも外部の `peg-hs` が使われた。
計測の間、機械のロードアベレージは 97 から 194 で、ほかの作業と CPU を分け合っていた。
そのため、時間の値は目安であり、回数の値だけが確かな比較に使える。

`peg-hs` の起動を数えるため、呼ばれるたびに引数と入力ファイルを記録してから本物の `peg-hs` を `exec` するシェルスクリプトを作り、`PEG_HS` に指定した。
`PEG_HS` は `PATH` より先に参照される（`src/peg_json.rs:1397-1407`）。

| 入力 | コマンド | 結果 |
| --- | --- | --- |
| `x :: Int` と `x = 1` の 2 行のファイル | `env PEG_HS=<記録用スクリプト> emet check two.emet` | 終了コード 0、`peg-hs` の起動 730 回、実時間 82.19 秒（記録用スクリプトの分を含む） |
| 同じファイル | `emet check two.emet`（記録なし、3 回） | 実時間 51.69 秒、59.83 秒、46.63 秒 |
| `examples/tests/Double.emet` | `env PEG_HS=<記録用スクリプト> emet check examples/tests/Double.emet` | `peg-hs` の起動 730 回、実時間 62.34 秒 |
| `examples/tests/Append.emet` | `emet lint examples/tests/Append.emet` | 実時間 43.29 秒 |

730 回の起動の入力は、730 個がすべて異なる内容だった（入力ファイルの `md5` の重複は 0 件）。
入力の内訳は次のとおりである。

- 643 件は `_std :: <型>` の 1 行だけのソースである（例: `_std :: Alternative f => f a`）。
- 86 件は標準ライブラリのモジュールのソースである。リポジトリの `stdlib/` の `.emet` ファイルも 86 個あり、`emet` はその 86 個を `src/stdlib.rs:7101-7205` の `EMBEDDED_STD_MODULES` に `include_str!` で埋め込んでいる。
- 1 件は検査したファイル自身である。

643 件の `_std :: <型>` は、`src/typesys.rs:5859-5876` の `stdlib_scheme_aliases` が作る。
この関数は、`crate::stdlib::all_exported_signatures()` のシグネチャを一つずつ `format!("_std :: {}\n", spec.signature)` にして `parse_module` に渡し、結果を `OnceLock` に保つ。
保つのはプロセスの中だけなので、`emet` を起動するたびに 643 回の解析が起きる。
外部の `peg-hs` を使う経路は、`src/parser_backend.rs:271-285` で選ばれ、`--interpret` を付けて起動する。

まとめて解析したときの時間を比べるため、記録した 643 件の入力を、名前を `_std1` から `_std643` に付け替えて 1 つのファイル（643 行、27,351 バイト）につなげた。
文法には、`emet` が一時ディレクトリに書き出した `Emet-0a83de9713818d72.hpeg` を使った。

| 解析のしかた | コマンド | 実時間 |
| --- | --- | --- |
| `_std :: <型>` 1 件 | `peg-hs parse --format cbor --interpret <文法> <1 件>` | 0.07 秒 |
| 643 件を 1 件ずつ | 同じコマンドを 643 回 | 52.23 秒 |
| 643 件をつなげた 1 ファイル | 同じコマンドを 1 回 | 1.46 秒、0.66 秒（2 回） |
| 標準ライブラリの 86 モジュールと検査したファイルを 1 件ずつ | 同じコマンドを 87 回 | 7.05 秒 |

つなげたファイルを `--format json` で解析すると、終了コードは 0 で、出力の `errors` は 0 件だった。
したがって、シグネチャをつなげても、文法の上ではどのシグネチャも解析できる。

予算の一覧（`docs/budgets.md`）には、LSP の応答時間、プルリクエストの CI の所要時間、テストの skip の件数の 6 行があり、CLI の検査の時間や解析の回数の行はない。
予算は Budget CI（`.github/workflows/budget-ci.yml`）の `measure` ジョブで `budget-check --measure-to` が測り、このジョブは `scripts/ci/peg-hs-env.sh all` で `PEG_HS` と `LIBPEGHS` を設定する。
`scripts/ci/validate-budgets.sh` は、予算の行の計測のコマンドを名前で列挙して確かめ、列挙にないコマンドの行があると失敗する（`scripts/ci/validate-budgets.sh:25-62`）。
このスクリプトは、`.github/workflows/ci.yml` の `rust-lsp-budget` ジョブが、`scripts/ci/peg-hs-env.sh all` で `PEG_HS` と `LIBPEGHS` を設定した後に動かす（`.github/workflows/ci.yml:146-177`）。

## 実装すること

### 1. シグネチャをまとめて解析する

`src/typesys.rs` の `stdlib_scheme_aliases` のキャッシュを作る処理を、次のとおりに変える。

1. `all_exported_signatures()` のシグネチャから重複を除き、出現の順に 1 から番号 `i` を振る。シグネチャが 0 件のときは解析を呼ばず、キャッシュを空にする。
2. `_std<i> :: <シグネチャ>` の行を改行でつないだ 1 つのソースを作り、`parse_module` を 1 回だけ呼ぶ。
3. 解析の結果の `Decl::TypeSig` を名前 `_std<i>` でシグネチャに対応づけ、今と同じ `BTreeMap<String, TypeExpr>` に入れる。
4. まとめた解析が診断を一つでも返したとき、または `_std<i>` のどれかが結果にないときは、今と同じく 1 件ずつの解析に戻る。

キャッシュにないシグネチャを 1 件ずつ解析する今の経路（`src/typesys.rs:5877-5892`）は変えない。

### 2. 解析の回数を数えるスクリプト

`scripts/bench/check-parse-count.sh` を加える。
このスクリプトは、`EMET_BIN`（なければ `target/release/emet`）で、`x :: Int` と `x = 1` の 2 行のファイルを一時ディレクトリで `emet check` する。
その際、`LIBPEGHS` と `PEGHS_LIB_DIR` を外し、呼ばれた回数を記録してから本物の `peg-hs` を起動するスクリプトを `PEG_HS` に置く。
本物の `peg-hs` は、呼び出し元の `PEG_HS`、なければ `PATH` から探す。
出力は、記録した起動の回数から `stdlib/` の下の `.emet` ファイルの数を引いた整数 1 つとする。
`emet check` が 0 以外で終わったときは、スクリプトも 0 以外で終わる。

### 3. 予算の行

`docs/budgets.md` の表に次の行を加え、`scripts/ci/validate-budgets.sh` の列挙にも同じコマンドを加える。

| 名前 | 指標と単位 | 比較 | 値 | 計測のコマンド | ADR |
| --- | --- | --- | --- | --- | --- |
| `emet check の標準ライブラリのモジュールのほかの解析の回数` | `回` | `<=` | `2` | `sh scripts/bench/check-parse-count.sh` | `ADR 0138 A1` |

値の 2 は、検査したファイル自身の 1 回と、まとめたシグネチャの 1 回の和である。

### 4. 仕様

`docs/specifications.md` には、型検査が標準ライブラリのシグネチャを解析する記述がない。
そこで、解析の手段の段落（70 行と 71 行の、標準ライブラリの読み込みも同じ解析の手段を使うという記述）の後に、型検査が標準ライブラリの公開する関数のシグネチャを一度にまとめて解析することと、この ADR へのリンクを書く。

## 実装しないこと

- 標準ライブラリの 86 モジュールの解析を減らすこと。これは、調査で 87 回の起動に 7.05 秒（混んだ機械での目安）かかった部分であり、プロセスをまたぐキャッシュか [ADR 0071](https://github.com/tett23/emet/blob/main/docs/adr/0071-embed-the-parser-compiled-by-mimoid.md) の組み込みのパーサーで扱う。
- 解析の結果をディスクに保つキャッシュ。
- `emet check` の実時間の予算。調査の機械では同じコマンドの実時間が 46 秒から 60 秒まで揺れ、CI の機械での値をまだ測っていないので、しきい値を決められない。
- libpeghs とホストのコールバックの経路の変更。まとめた解析はどの経路でも解析の回数を減らすが、この ADR が数えるのは外部の `peg-hs` の起動だけである。

## 不変条件

- I1: `all_exported_signatures()` の重複のない各シグネチャ `s` について、まとめた解析で得たキャッシュの `TypeExpr` は、`_std :: s` を 1 件だけ解析して得た `TypeExpr` と等しい。
- I2: まとめた解析が診断を返したときも、キャッシュの内容は 1 件ずつ解析したときの内容と等しい。
- I3: 標準ライブラリを読み込む 1 回の `emet` のプロセスで、シグネチャのキャッシュを作るための `parse_module` の呼び出しは、シグネチャが 0 件のときは 0 回、1 件以上でまとめた解析が成功したときは 1 回である。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| シグネチャが 0 件 | 解析を呼ばず、キャッシュは空 | I3 |
| シグネチャが 1 件 | `_std1 :: s` を 1 回解析し、1 件ずつの結果と等しい | I1, I3 |
| 今の `all_exported_signatures()` の全件（重複を除いて 643 件） | 1 回の解析で全件が 1 件ずつの結果と等しい | I1, I3 |
| 解析できないシグネチャを 1 件混ぜた一覧 | 1 件ずつの解析に戻り、ほかの全件は 1 件ずつの結果と等しい | I2 |

## 受けいれ条件

- A1: 2 行のファイルへの `emet check` で外部の `peg-hs` が起動する回数が、`stdlib/` の `.emet` の数に 2 を足した数以下になる。
- A2: `docs/budgets.md` の `emet check の標準ライブラリのモジュールのほかの解析の回数` の行が Budget CI で測られ、超えたときは `budget-check` が issue に記録する。

## テスト設計

`I1` から `I3` は `src/typesys.rs` の単体テストで確かめる。
シグネチャの一覧と解析の関数を引数で受け取る関数を切り出し、本物の `parse_module` を呼んで呼び出しの回数を数える関数を渡す。
I2 のテストでは、解析できないシグネチャを一覧に混ぜる。

- `ADR 0138 I1, I3: 全シグネチャを一度で解析し、1 件ずつの結果と一致する`
- `ADR 0138 I2: 解析できないシグネチャを含むと 1 件ずつの解析に戻る`
- `ADR 0138 I3: シグネチャが 0 件なら解析を呼ばない`

`A1` は `tests/adr0138.rs` の結合テスト `adr0138_a1_check_parse_count` で、`scripts/bench/check-parse-count.sh` を `CARGO_BIN_EXE_emet` で動かし、出力が 2 以下であることを確かめる。
`PEG_HS` も `PATH` 上の `peg-hs` もない環境では、テストは失敗として理由を示す（[ADR 0102](https://github.com/tett23/emet/blob/main/docs/adr/0102-test-skip-zero-budget.md) の skip 0 件を守る）。
`A2` は、`.github/workflows/ci.yml` の `rust-lsp-budget` ジョブで、`scripts/ci/validate-budgets.sh` が新しい行の計測のコマンドを動かし、結果が値の 2 以下であることを確かめる。
超えたときに issue に記録されることは、Budget CI の `measure` と `report` のジョブに任せる。

## トレードオフ

シグネチャをまとめると、一つのシグネチャの解析の誤りが全体の解析を失敗させうる。
この ADR は、そのときに 1 件ずつの解析に戻ることで、今と同じ結果を保つ。
戻ったときは今と同じく遅いが、標準ライブラリのシグネチャはリポジトリの中で決まるので、I1 のテストが誤りを先に見つける。

予算を時間ではなく回数にしたので、CI の機械の混み具合に左右されない。
その代わり、解析一回の速さの退行はこの予算では見つからない。
解析の速さは [ADR 0071](https://github.com/tett23/emet/blob/main/docs/adr/0071-embed-the-parser-compiled-by-mimoid.md) の側で扱う。

標準ライブラリのモジュールの解析も含めてディスクにキャッシュする案は、86 モジュール分の解析（調査の混んだ機械で 87 回 7.05 秒）も減らせる。
しかし、キャッシュの置き場所、無効化、並行するプロセスの扱いを決める必要があり、この ADR より大きい。
シグネチャの 643 回は、キャッシュを足さずにソースをつなげるだけで 1 回にできるので、先にこちらを決める。

## 参考文献

- [ADR 0030: LSP 応答予算（16 ms）と PR CI 予算（300 s）の設定および非破壊高速化](https://github.com/tett23/emet/blob/main/docs/adr/0030-lsp-and-ci-performance-budgets.md)
- [ADR 0063: ソースの構文解析を peg-hs に置き換える](https://github.com/tett23/emet/blob/main/docs/adr/0063-parse-sources-with-peg-hs.md)
- [ADR 0071: mimoid でコンパイルした peg-hs のパーサーを組み込む](https://github.com/tett23/emet/blob/main/docs/adr/0071-embed-the-parser-compiled-by-mimoid.md)
- [ADR 0101: コンパイル可否のみを検査する check サブコマンドを追加する](https://github.com/tett23/emet/blob/main/docs/adr/0101-add-check-subcommand.md)
- [ADR 0102: テストの skip 0 件予算](https://github.com/tett23/emet/blob/main/docs/adr/0102-test-skip-zero-budget.md)
