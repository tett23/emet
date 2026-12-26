# ADR 0125: peg-hs を HEAD（758ba17）へ更新する

Status: superseded [{"part":"不変条件の I1","by":["docs/adr/0176-sync-peg-hs-b4d5179.md"]}]

## 文脈

上流の `tett23/peg-hs` が `758ba17ac10421e1ed44ac19466b00e566a635e8` まで進み、`peg-hs ADR 0153` から `0156` までの変更が取り込まれた。
現在 Emet が固定している `peg-hs` リビジョンは `3ec8b813e6fa09bebc828864abd2239418058e99`（[ADR 0108](0108-sync-mimoid-and-peg-hs-head.md)）であり、ランタイムの参照循環解消およびホットパス最適化などの改善が反映されていない。
そのため、Emet の固定 `peg-hs` リビジョンを `758ba17ac10421e1ed44ac19466b00e566a635e8` へ更新し、関連するテスト、仕様書、および README を同期する。

## 調査した事項

`tett23/peg-hs` の `3ec8b813e6fa09bebc828864abd2239418058e99..758ba17ac10421e1ed44ac19466b00e566a635e8` の差分（`26 files changed, 4651 insertions(+), 116 deletions(-)`）には次の変更が含まれる。

- `3ab4819`（PR #262）: `peg-hs ADR 0153`（`Peg.Runtime.Entry` の `parseCborCst` を `Peg.Runtime.Cbor.renderParseResultCborPure` から `Peg.Runtime.Cbor.Direct.renderParseResultCbor` へ切り替え）および `peg-hs ADR 0155`（`scripts/build-mimoid-parser.sh` の `mimoid_rev` を `1a5382d5de3ea2524eae9316a2e36bf46745b841` へ更新）
- `0cb3b4e`（PR #263）: `peg-hs ADR 0156`（`Peg.Runtime.Internal` の `wholeError` と `labeledWith` で `!inp = ctxInput ctx` と `!ls = ctxLines ctx` を正格に捕捉して `SyntaxError` と `Ctx` の参照循環を断ち、`evalBody#` の `ctxDepth == 0` 経路を特殊化）
- `d785109` / `b86851b` / `efbfcfd`（PR #264）: `peg-hs ADR 0154`（`packages/peg-codegen/src/Peg/Codegen/Rust.hs` および `peg-hs gen` の `--target LANG` と `--ignore-predicates` オプションを追加）
- `475b863` / `abfdf09` / `b0212df` / `dec3c1b` / `0fdbaf8`: `docs/benchmarks/` および `docs/research/` の計測記録・調査記録の追加

Emet との互換性について差分を確認した結果は次のとおりである。

- `packages/peg-clib/` への変更はなく、C ABI（`peghs_grammar_load`、`peghs_grammar_free`、`peghs_parse`、`peghs_free`、`peghs_version`）は変わらない。
- `packages/peg-runtime/src/Peg/Runtime/Entry.hs` は `renderParseResultCborPure` から `Peg.Runtime.Cbor.Direct.renderParseResultCbor` へ切り替わったが、`parseCborCst` の型と出力形式（CBOR `{ cst, ast, errors }`）は変わらない。
- `packages/peg-cli/app/Command/Gen.hs` への変更は既定 `haskell` のオプトインオプション追加（`--target LANG`、`--ignore-predicates`）のみであり、`peg-hs parse` および `peg-hs highlight` への変更はない。
- `packages/peg-cli/app/Embedded.hs` は `Entry.hs` と `Internal.hs` の変更に同期された。
- `scripts/build-peghs.sh` への変更はない。

したがって、Emet の `src/`（[src/peg_json.rs](../../src/peg_json.rs) を含む）および `libpeghs` FFI バインディングの変更は不要である。

Emet 側で `3ec8b81` を固定している箇所を `rg` で確認した結果は次のとおりである。

- [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5)
- [README.md](../../README.md#L42-L45)
- [README.ja.md](../../README.ja.md#L45-L48)
- [docs/specifications.md](../../docs/specifications.md#L67)
- [tests/adr0089.rs](../../tests/adr0089.rs#L11)
- [tests/adr0096.rs](../../tests/adr0096.rs#L11-L12)

なお、`mimoid` および `mimoid-hs` はすでに `c2a6c70f708031b8a52cf21888286bac3a3fe52b` に固定されており、本 ADR では変更しない。

## 実装すること

`peg-hs` の固定リビジョンを `758ba17ac10421e1ed44ac19466b00e566a635e8` へ更新し、次の変更を行う。

- [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5) の `peg_hs_rev` を `758ba17ac10421e1ed44ac19466b00e566a635e8` へ更新する。
- [README.md](../../README.md#L42-L45)、[README.ja.md](../../README.ja.md#L45-L48)、および [docs/specifications.md](../../docs/specifications.md#L67) の `peg-hs` リビジョン表記（短縮ハッシュ `758ba17` を含む）を更新し、[docs/specifications.md](../../docs/specifications.md) の ADR 一覧へ本 ADR を追記する。
- [tests/adr0089.rs](../../tests/adr0089.rs#L11) および [tests/adr0096.rs](../../tests/adr0096.rs#L11-L12) の期待リビジョン定数を `758ba17ac10421e1ed44ac19466b00e566a635e8`（および `758ba17`）へ更新する。
- `tests/adr0125.rs` を追加し、固定リビジョン、`REVISION` ファイル、および `peg-hs` `758ba17`（CLI と `libpeghs`）での構文解析、エラー回復、CBOR 出力を検証する。

## 実装しないこと

- `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` の `mimoid` / `mimoid-hs` 固定リビジョンの変更。
- `src/peg_json.rs` および `libpeghs` FFI バインディングの変更（ABI・出力形式に変更がないため）。
- `grammar/Emet.hpeg` の文法規則そのものの変更。
- `peg-hs` の新機能である `--target rust`（`peg-hs ADR 0154`）の Emet ビルド経路への組み込み。
- 既存のコミット済み ADR の本文・参照の書き換え。

## 不変条件

- I1: [scripts/setup-peg-hs.sh](../../scripts/setup-peg-hs.sh#L5)、[tests/adr0089.rs](../../tests/adr0089.rs#L11)、[tests/adr0096.rs](../../tests/adr0096.rs#L11-L12)、[README.md](../../README.md#L42-L45)、[README.ja.md](../../README.ja.md#L45-L48)、および [docs/specifications.md](../../docs/specifications.md#L67) が参照する `peg-hs` リビジョンが `758ba17ac10421e1ed44ac19466b00e566a635e8`（短縮形を使う箇所は `758ba17`）で一致し、指定された `PEG_HS` または `LIBPEGHS` の隣に `REVISION` がある場合はその内容も `758ba17ac10421e1ed44ac19466b00e566a635e8` と一致する。
- I2: `peg-hs` `758ba17` の `libpeghs` および外部 CLI が、妥当な Emet ソースをエラーなしで解析し、構文エラーを含む Emet ソースからエラー報告と宣言回復を返し、`Peg.Runtime.Entry` の直接 CBOR 符号化（`peg-hs ADR 0153`）および `SyntaxError`-`Ctx` 循環解消（`peg-hs ADR 0156`）のもとでも既存回帰テストをすべて満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `scripts/setup-peg-hs.sh`、テスト、および文書の固定版 | `758ba17ac10421e1ed44ac19466b00e566a635e8`（短縮形は `758ba17`）で一致する | I1 |
| `PEG_HS` または `LIBPEGHS` の配置先に存在する `REVISION` | `758ba17ac10421e1ed44ac19466b00e566a635e8` と一致する | I1 |
| 空のソースまたは妥当な Emet ソース（`f :: Int -> Int\nf x = x + 1\n`） | `libpeghs` と CLI の両方が構文エラー 0 件で受理する | I2 |
| 構文エラーを含む Emet ソース（`broken = (\nf :: Int -> Int\nf x = x + 1\n`） | `libpeghs` と CLI の両方が構文エラーを返し、`cst_to_recovered_module` が後続宣言を回復する | I2 |
| `peg-hs` `758ba17` での `adr0062`、`adr0068`、`adr0074`、`adr0075`、`adr0089`、`adr0096`、`adr0115`、`adr0123` | すべて通過し、ハイライト生成とエラー回復が維持される | I2 |

## 受けいれ条件

- A1: `cargo test --locked` による対象結合テスト（`adr0125`、`adr0089`、`adr0096`、`adr0115`、`adr0123` など）と `cargo test --lib --locked`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo fmt --check`、`adr-guard` 検査（`check-range`、`links`、`check-status`、`check-numbers`）、および `bash scripts/ci/check-docs-links.sh` がすべて通過する。

## テスト設計

`tests/adr0125.rs` に `adr0125_i1_pinned_peg_hs_rev_matches_setup_docs_and_revision_file` と `adr0125_i2_peg_hs_758ba17_cli_and_libpeghs_parse_and_recover` を追加する。
`#[ignore]` は付けず、`PEG_HS` と `LIBPEGHS` が設定されている環境では実バイナリおよび共有ライブラリで `REVISION`、`libpeghs`、CLI の一致（構文エラーなし・エラーあり）を検証する。
あわせて、既存の `adr0089`、`adr0096`、`adr0115`、`adr0123`（および存在する `adr0062`、`adr0068`、`adr0074`、`adr0075` 等）と `cargo test --lib --locked` を `peg-hs` `758ba17` で実行する。

## トレードオフ

`peg-hs` `758ba17` へ追従することで、`Peg.Runtime.Entry` の直接 CBOR 符号化（`peg-hs ADR 0153`）、`SyntaxError`-`Ctx` 参照循環の解消と `evalBody#` 特殊化（`peg-hs ADR 0156`）、および上流の最新テスト状態を取り込める。
一方で、`scripts/setup-peg-hs.sh` の内容が変わるため、CI ではキャッシュミスにより `peg-hs` `758ba17` の初回クリーンビルドが発生する。
また、`--target rust`（`peg-hs ADR 0154`）はオプトインであり Emet の既存解析経路には影響しないため、本 ADR では組み込まず別 ADR の判断に委ねる。

## 参考文献

- `tett23/peg-hs` コミット `758ba17ac10421e1ed44ac19466b00e566a635e8`（`peg-hs ADR 0153`〜`0156` 完了）
- `tett23/peg-hs` コミット `3ab4819c45f226ae5bbe1f5a1f159982b206c37e`（`peg-hs ADR 0153`・`0155`）
- `tett23/peg-hs` コミット `0cb3b4e6d2300d3a2b9d646e863d577dfe55b26f`（`peg-hs ADR 0156`）
- [ADR 0106: peg-hs を HEAD（7b924e0）へ更新する](0106-sync-peg-hs-7b924e0.md)
- [ADR 0108: mimoid を HEAD（b631478）へ、peg-hs を HEAD（3ec8b81）へ更新する](0108-sync-mimoid-and-peg-hs-head.md)
