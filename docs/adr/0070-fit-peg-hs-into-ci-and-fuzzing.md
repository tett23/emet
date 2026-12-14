# ADR 0070: peg-hs を musl の CI とファジングに組み込む

Status: superseded [{"part":"不変条件","by":["docs/adr/0074-keep-syntax-recovery-from-failing-the-whole-module.md"],"kind":"supplement","note":"fuzz の対象 module_root を足したので、I4 と I6 の対象の数は 14 である"}]

## 文脈

[ADR 0063](0063-parse-sources-with-peg-hs.md) の第 2 段は、既定の解析を peg-hs に切り替え、手書きの構文解析器を消す。
同じ ADR の「ファジング、CI、文書」の節は、次の三つを決めた。

- CI は、テストを動かすジョブで、固定した版の peg-hs を用意してキャッシュする。musl の静的リンクのジョブは、テストで外部 CLI を使う。
- ファジングの `syntax_fmt` を二つに分け、構文木の CBOR を `cst_to_module` と整形器に通す新しい対象を足す。
- `wasm32-wasip1` のジョブは、記録から作った CBOR を返すテスト用のコールバックで解析を確かめる。

第 2 段を実装すると、この三つが、ほかの ADR の決まりとぶつかった。
この ADR は、ぶつかった決まりをどう直すかを決める。
LSP の予算の検査（[ADR 0060](0060-remove-redundant-host-builds-from-ci.md) I3）とのぶつかりは、遅さの原因を調べている最中なので、この ADR では扱わない。

## 調査した事項

第 2 段の実装（ブランチ `feat/adr-0063-stage2`、コミット `07706e2`）で、次のことを確かめた。

### musl のジョブ

[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) は、`rust-musl` のキャッシュの鍵と対象を決める（I1、I2）。
その試験 `adr0066_i1_i2_musl_cache_key_and_paths`（`tests/adr0030.rs:690`-`712`）は、最後に、ジョブに `actions/cache@` の段が無いことを確かめる（`tests/adr0030.rs:711`）。
ほかのジョブの peg-hs のキャッシュの段は `actions/cache@` を使う（`.github/workflows/ci.yml:65`、`:91`）。
そのため、同じ形の段を musl のジョブに足すと、711 行の確かめだけが落ちる。
一方、musl のジョブで動く試験 `adr0007_i1_stdlib_public_apis_have_no_io_or_floats` は `parse_module` を呼ぶ（`tests/adr0007.rs:160`）ので、peg-hs が無いと落ちる。
peg-hs を用意する `scripts/ci/peg-hs-env.sh` は、引数に `all` か `cli` を取る。
どちらでも `$GITHUB_ENV` に渡す行として `PEG_HS` を書き（45 行）、`all` では `LIBPEGHS` も書く（53 行）。

### ファジング

[ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) は 12 の対象を決め、[ADR 0057](0057-move-fuzz-to-nightly-ci.md) I2 は、夜間の fuzz が全 12 の対象を実行すると決める。
`fuzz/Cargo.toml` の `[[bin]]` は 12 個で、試験も 12 を確かめる。
`tests/adr0029.rs:44` の `FUZZ_TARGETS` は対象と辞書の組を 12 個持ち、`adr0029_a1_all_twelve_fuzz_targets_registered_with_dict_and_seeds`（713 行）がそれを使う。
`tests/adr0057.rs:45` は、夜間の fuzz の matrix の対象が 12 個であることを確かめる。

`syntax_fmt`（`fuzz/fuzz_targets/syntax_fmt.rs`）は、`parse_module` と `format_source` を呼び、整形の冪等性を確かめる（16〜31 行）。
夜間の fuzz のワークフロー（`.github/workflows/fuzz-scheduled.yml`）には、peg-hs を用意する段が無い。
解析の手段が無いとき、`parse_module` は `E01014` を返す（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
そのため、第 2 段の後の `syntax_fmt` は解析も整形も通らず、整形の冪等性を fuzz できない。

夜間の fuzz は、matrix で対象ごとに別の runner を使い、各対象を 600 秒実行する（`fuzz-scheduled.yml` 17〜18 行、51〜52 行）。

### wasm のジョブ

[ADR 0060](0060-remove-redundant-host-builds-from-ci.md) I1 は、WASI コアのジョブでホスト向けのライブラリをコンパイルしないと決める。
CI には wasm の実行環境も無い。
コールバックの C ABI は、ネイティブの試験 `adr0063_i7_callback_errors_reach_caller` と `adr0063_i8_callback_buffer_freed_once`（`src/cst.rs:3411`、`:3439`）が確かめている。

## 実装すること

### musl のジョブに peg-hs のキャッシュを足す

`rust-musl` のジョブに、ほかのジョブと同じ形の peg-hs の段を二つ、テストの段より前に足す。
一つは `actions/cache@` で `~/.cache/emet-peg-hs` をキャッシュする段で、鍵は `scripts/setup-peg-hs.sh` と `scripts/ci/peg-hs-env.sh` のハッシュを含む。
もう一つは `sh scripts/ci/peg-hs-env.sh cli "$HOME/.cache/emet-peg-hs" >> "$GITHUB_ENV"` で `PEG_HS` を渡す段である。
musl のジョブの試験は、外部 CLI を使う。
musl の実行ファイルは、今までどおり静的リンクのまま保つ。

[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の I1 から I4 は、Rust のキャッシュの段（`id: musl-cache` の restore の段と、それに対応する save の段）に当てはめる。
peg-hs のキャッシュの段は、[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の対象にしない。
[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の試験は、711 行の「`actions/cache@` の段が無い」を、「Rust のキャッシュの対象（`~/.cargo/registry`、`~/.cargo/git`、`target`）を持つ `actions/cache@` の段が無い」に直す。
ほかの確かめは変えない。

### ファジングの対象を 13 にする

ファジングの対象を、12 から 13 に増やす。
足す対象は `cst_fmt` で、任意の構文木の CBOR から整形までの経路を fuzz する。
`syntax_fmt` は、ソースの文字列から整形までの経路を、今までどおり fuzz する。

`cst_fmt` の本体は、`emet` の公開関数 `emet::cst::fuzz_cst_format(bytes: &[u8])` に置き、fuzz の対象と通常のテストの両方から呼ぶ。
この関数は、次の順に処理する。

1. `bytes` を `decode_peg_cbor` で `{ cst, ast, errors }` として復号する。この復号器は再帰を使わない（[ADR 0068](0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)）。復号できなければ終わる。
2. 構文木の葉のテキストをつないで、ソースの文字列を作る。
3. `cst_to_module` に、そのソース、構文木、`errors` を渡す。
4. `cst_to_module` がモジュールを返し、`format_source_with_cst` が整形の結果を返したら、その結果を `format_source` でもう一度整形し、同じ文字列になることを確かめる。

4 の再整形は解析の手段を使う。
そこで、夜間の fuzz のワークフローの各対象のジョブに、peg-hs のキャッシュと用意の段を足す。
用意の段は `peg-hs-env.sh` に `all` を渡し、`PEG_HS` と `LIBPEGHS` を渡す。
これで、`syntax_fmt` も解析と整形を通る。

`fuzz_cst_format` は、パニックしないことと、4 の冪等性を確かめる。
[ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) I2 の整形の冪等性は、`syntax_fmt` と `cst_fmt` の両方で確かめることになる。
`cst_fmt` の辞書は `json_cbor.dict` とし、種には `tests/fixtures/adr0063/` の記録のソースから peg-hs で作った CBOR を置く。

[ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) の対象の表と、[ADR 0057](0057-move-fuzz-to-nightly-ci.md) I2 の「全12ターゲット」は、13 に読み替える。

### wasm のジョブではコールバックを確かめない

`wasm32-wasip1` のジョブに、記録から作った CBOR を返すテスト用のコールバックを置かない。
コールバックの C ABI は、ネイティブの試験（[ADR 0063](0063-parse-sources-with-peg-hs.md) I7、I8）で確かめる。
`wasm32-wasip1` のジョブは、今までどおり [ADR 0060](0060-remove-redundant-host-builds-from-ci.md) I1 のビルドと検査を行う。

### ステータスの行

この ADR を採択するときに、次の四つの ADR のステータスの行に、この ADR による変更を記録する。

| ADR | 部分 | 種類 |
| --- | --- | --- |
| [ADR 0063](0063-parse-sources-with-peg-hs.md) | 「ファジング、CI、文書」の musl、ファジング、`wasm32-wasip1` の手順 | replace |
| [ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) | `rust-musl` のジョブのキャッシュの段の数 | supplement |
| [ADR 0029](0029-untrusted-input-fuzzing-and-ci.md) | ファズターゲットの数 | replace |
| [ADR 0057](0057-move-fuzz-to-nightly-ci.md) | I2 のターゲットの数 | replace |

## 実装しないこと

- LSP の予算の検査の扱いを変えること。遅さの原因を調べた後に決める。
- musl のジョブで libpeghs を使うこと。musl のビルドでは libpeghs を使えない（[ADR 0063](0063-parse-sources-with-peg-hs.md)）。
- CI に wasm の実行環境を入れること。

## 不変条件

- I1: `rust-musl` のジョブは、`scripts/ci/peg-hs-env.sh` の出力を `$GITHUB_ENV` に書く段を持ち、テストの段はその段より後にある。
- I2: `rust-musl` の `id: musl-cache` の段とその save の段は、[ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) I1 から I4 を満たす。
- I3: `rust-musl` のジョブに、Rust のキャッシュの対象を持つ `actions/cache@` の段は無い。
- I4: `fuzz/Cargo.toml` の `[[bin]]` は 13 個で、`cst_fmt` を含む。
- I5: `fuzz_cst_format` は、任意のバイト列でパニックせず、整形できた構文木では、整形の出力をもう一度整形しても変わらない。
- I6: 夜間の fuzz のワークフローは、13 の対象をそれぞれ一回実行し、各対象のジョブで peg-hs を用意する。
- I7: `wasm32-wasip1` のジョブは、ホスト向けのライブラリをコンパイルしない（[ADR 0060](0060-remove-redundant-host-builds-from-ci.md) I1 のまま）。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `ci.yml` の `rust-musl` | peg-hs の段がテストの段より前にあり、`musl-cache` の段は [ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) のまま | I1, I2, I3 |
| 空のバイト列を `fuzz_cst_format` に渡す | パニックしない | I5 |
| 記録のソースから作った CBOR を `fuzz_cst_format` に渡す | 整形が冪等 | I5 |
| 深さ 257 の CBOR を `fuzz_cst_format` に渡す | パニックしない | I5 |
| `fuzz/Cargo.toml` と `fuzz-scheduled.yml` | 13 の `[[bin]]`、13 の matrix の対象、peg-hs の段 | I4, I6 |

## 受けいれ条件

- A1: 第 2 段の PR の CI で、`rust-musl` のジョブが通る。
- A2: 手動で起動した fuzz のワークフローで、13 の対象がそれぞれ実行される。結果を PR に書く。

## テスト設計

- `adr0070_i1_musl_job_sets_up_peg_hs`: `ci.yml` の `rust-musl` に、`peg-hs-env.sh` の出力を `$GITHUB_ENV` に書く段が、テストの段より前にあることを確かめる。
- `adr0070_i2_i3_musl_rust_cache_unchanged`: `adr0066_i1_i2_musl_cache_key_and_paths` の 711 行を I3 の形に直し、試験の名前をこの ADR の番号に付け直す。
- `adr0070_i4_thirteen_fuzz_targets_registered_with_dict_and_seeds`: `tests/adr0029.rs` の `FUZZ_TARGETS` を 13 個にして `("cst_fmt", Some("json_cbor.dict"))` を足し、`adr0029_a1_all_twelve_fuzz_targets_registered_with_dict_and_seeds` をこの名前に付け直す。242 行のコメントも 13 に直す。
- `adr0070_i6_nightly_fuzz_runs_thirteen_targets_with_peg_hs`: `tests/adr0057.rs` の 45 行の数を 13 に直し、peg-hs の段の確かめを足して、この名前に付け直す。
- `adr0070_i5_fuzz_cst_format_seeds`: `fuzz_cst_format` に、空のバイト列、記録のソースから作った CBOR、深さ 257 の CBOR を渡す。
- I7 は、[ADR 0060](0060-remove-redundant-host-builds-from-ci.md) の既存の試験で確かめる。

## トレードオフ

musl のジョブと夜間の fuzz に peg-hs のキャッシュを足すと、ジョブの段が増え、キャッシュが外れたときには GHC と peg-hs のビルドに数分かかる。
キャッシュなしで毎回ビルドする案は、毎回数分かかるので採らなかった。

ファジングの対象を一つ増やすと、夜間の fuzz の runner の合計時間が、600 秒と用意の時間の分だけ増える。
対象ごとのジョブは並列に動くので、ワークフロー全体の壁時計の時間はほぼ変わらない。
`syntax_fmt` の中で構文木の CBOR も fuzz する案もあったが、一つの対象が二つの入力の形を混ぜると、種と辞書を分けられないので採らなかった。

wasm のジョブでコールバックを確かめないと、wasm32 のビルドでのコールバックの経路は CI で実行されない。
コールバックの C ABI の契約は、ネイティブの試験で確かめる。

## 参考文献

- [ADR 0029](0029-untrusted-input-fuzzing-and-ci.md)
- [ADR 0057](0057-move-fuzz-to-nightly-ci.md)
- [ADR 0060](0060-remove-redundant-host-builds-from-ci.md)
- [ADR 0063](0063-parse-sources-with-peg-hs.md)
- [ADR 0066](0066-keep-the-musl-target-cache-and-save-it-only-on-main.md)
- [ADR 0068](0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)
