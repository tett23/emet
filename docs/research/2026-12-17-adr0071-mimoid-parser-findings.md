# 組み込みパーサー検証（peg-hs 8fa780e と mimoid bd58e52）の調査結果

## 概要

本調査は、`peg-hs`（`8fa780ef253c79eaddecbca67223572d3e2521cf`、`ADR 0147` 反映済み）および `mimoid`（`bd58e5299905920d31942425c2497320c3ed3622`）を用いて、[ADR 0071](../adr/0071-embed-the-parser-compiled-by-mimoid.md) の組み込みパーサー経路（`Emet.mcor`）を検証した結果を記録する。

結論として、`peg-hs` の `scripts/build-mimoid-parser.sh` による `Emet.mcor`（2.4 MB、2,465,617 バイト）の生成と、Emet の `build.rs` でのネイティブ静的ライブラリ（`libemet_peg_parser.a`）ビルドおよびリンクは成功した。
一方、Emet の一致テスト（`adr0071_i1_i2_builtin_parser_matches_libpeghs_on_fixtures_and_stdlib`）を実行したところ、コールバック優先テスト（`adr0071_i6_callback_takes_precedence_over_builtin`）は通過したものの、次の 2 つの `mimoid` 側の不具合により一致テストが失敗した。

1. `mimoid-lang-common` の `unescape_string` が 10 進数文字エスケープ（`\969`）を `u8` の範囲外として無視した結果、`MultLit` 規則が空一致する（`tests/fixtures/adr0063/sources/` の 11 ファイルで CST 不一致）。
2. `emet-builtin-parser` スレッド（64 MiB スタック）でも、大きな入力の解析中にスタックオーバーフロー（`SIGABRT`）が発生する。

未確認事項として、この 2 点を修正した後に全フィクスチャおよび `stdlib/` 配下の全 `.emet` で 100% 一致するかは、修正版 `mimoid` での再検証待ちである。

## 範囲と方法

調査対象、基準の版、対象外、および検索経路は次のとおりである。

- Emet の試作作業ツリー `.worktrees/impl-adr-0071`（`main` `09d804ec24d854619d2552bc9f7b13305d5aa419` 上の未コミット試作、`grammar/Emet.hpeg`、`build.rs`、`src/parser_backend.rs`、`tests/adr0071.rs`）。
- `peg-hs`（コミット `8fa780ef253c79eaddecbca67223572d3e2521cf`、`docs/adr/0147-separate-pure-cbor-builder-for-mimoid-entry.md`、`scripts/build-mimoid-parser.sh`、`scripts/gen-entry-binding.sh`、`packages/peg-runtime/src/Peg/Runtime/Entry.hs`、`packages/peg-runtime/src/Peg/Runtime/Cbor/Direct.hs`）。
- `mimoid`（コミット `bd58e5299905920d31942425c2497320c3ed3622`、`languages/common/src/ir.rs`、`languages/haskell/src/lower.rs`、`languages/haskell/lib/Data/ByteString/Builder.hs`）。

対象外として、`wasm32-wasip1` ターゲットおよび性能比較（[ADR 0071](../adr/0071-embed-the-parser-compiled-by-mimoid.md) の `A4`）は本検証から除外した。
検索にはローカルで `rg` を用い、`MultLit`、`unescape`、`is_ascii_digit`、および `peg'rule'` を検索語として、既存のローカルクローンと `peg-hs gen` 生成物（`/tmp/gen-emet.hs`）を直接確認した。

## 詳細

### 1. 組み込み経路の到達点とビルド上の発見

`peg-hs` `ADR 0147` により `Peg.Runtime.Cbor.Direct` が分離された結果、`mimoid-hs` は `Emet.mcor` を生成できるようになった [P1]。
また、実機テストの過程で Emet の `build.rs` と `src/parser_backend.rs` において次の仕様上の挙動と対応を確認した [P2]。

| 主張または比較項目 | 確認した事実 | 根拠 | 限界 |
| --- | --- | --- | --- |
| `Emet.mcor` 生成 | `scripts/build-mimoid-parser.sh` が `Emet.hpeg` から 2.4 MB（2,465,617 バイト）の MCOR を正常生成 | [P1] | 他文法の一括生成確認は未実施 |
| `peghs_parse_cbor_cst` の引数数 | `PegHsEntry.hs` の η 簡約記法により 0 引数関数（クロージャ返却）として出力されたため、`build.rs` で 1 引数（`FrontendValType::Bytes`）のラッパーへ正規化し戻り値タプル両要素を `Force` 評価 | [P1][P2] | `peg-hs` 側が 1 引数記法に変わると `build.rs` の変換と `Force` 評価は飛ばされる |
| `emet-builtin-parser` スレッドのスタック | デフォルトの 2 MiB スレッドでは即座にスタックオーバーフローするため、`src/parser_backend.rs` に 64 MiB スタックの専用スレッド（`emet-builtin-parser`）を配置 | [P2] | 一部の大きい入力では 64 MiB でも溢れる（後述） |
| コールバック優先順位（`I6`） | 偽の `HostParser` コールバック登録時に組み込みパーサーを呼ばず `adr0071_i6_callback_takes_precedence_over_builtin` が成功 | [P2] | 異常系の一部の網羅はテスト設計どおり |

### 2. 失敗要因 1：`unescape_string` による `\969` 無視と `MultLit` 空一致

`tests/fixtures/adr0063/sources/1f3abd39cb3ab33a.emet`（`_std :: (path :: String) -> <File path> Bool`）を解析した際、`libpeghs` は `DepFun` 内に `MultLit` ノードを生成しない一方、組み込みパーサーは位置 `9`（`"path"` の直前）に幅 `0` の空ノード `MultLit`（`9..9`）を生成した [P2]。

原因を辿ったところ、`peg-hs` CLI の GHC コンパイル版およびインタプリタ版ではどちらも `MultLit` ノードは生成されず、`peg-hs gen` が出力した `peg'rule'MultLit` の 3 番目の選択肢 `PegRt.lit "\969" "'\969'"` に原因があることを特定した [P3]。
`mimoid` の `languages/common/src/ir.rs`（434–440 行目）の `unescape_string` は 10 進数エスケープを `full.parse::<u8>()` で解析するため、`969`（`'ω'`、Unicode `U+03C9`）が `u8` の上限 `255` を超えて無視され、空の文字列リスト `nil()` に化けていた [P4]。
その結果、入力位置 `9` で `PegRt.lit ""` が 0 バイト消費で常に成功し、一時的な `catch_unwind` を入れた検証で `tests/fixtures/adr0063/sources/` の 11 ファイルにおいて `CST` 不一致を引き起こした [P2][P4]。

### 3. 失敗要因 2：64 MiB スタックでのスタックオーバーフロー

一時的な `catch_unwind` を用いて全フィクスチャ比較を最後まで回したところ、11 件のパニックを記録した後の入力で `emet-builtin-parser` スレッドが `fatal runtime error: stack overflow, aborting`（`SIGABRT`）により終了した [P2]。
観察事実として、64 MiB のスレッドスタック上限を超過していることは確定している一方、スタックトレースは採取していない [P2]。
仮説として、`peg-hs` 生成の 329 規則を持つパーサー本体の再帰呼び出し、および `mimoid` の `Data.ByteString.Builder`（`newtype Builder = Builder ([Int] -> [Int])` の差リスト構成）の深い再帰が主な消費源であると考えられる [P1][P3][P4]。

## 再現と残る問い

ローカル環境（`aarch64-apple-darwin`）で次のコマンドを実行して上記の事実を確認した。

- MCOR 生成確認：`MIMOID_HS=.../mimoid-hs PEG_HS=.../peg-hs sh .../scripts/build-mimoid-parser.sh grammar/Emet.hpeg /tmp/test-emet-8fa780e.mcor` -> 終了コード `0`、2,465,617 バイト（2.4 MB）の MCOR 生成。
- GHC 版とインタプリタ版の比較：`peg-hs parse --format cst grammar/Emet.hpeg tests/fixtures/adr0063/sources/1f3abd39cb3ab33a.emet` および `peg-hs parse --interpret --format cst grammar/Emet.hpeg tests/fixtures/adr0063/sources/1f3abd39cb3ab33a.emet` -> 出力 JSON に対する `grep -o '"kind":"MultLit"'` がいずれも 0 件（`MultLit` ノードなし）。
- 組み込みパーサー比較テスト（標準）：`.worktrees/impl-adr-0071` で `cargo test --features mimoid-parser --test adr0071 --locked` -> `adr0071_i6_callback_takes_precedence_over_builtin` は `ok`、最初の不一致ファイル `1f3abd39cb3ab33a.emet` の位置 `9` で `MultLit` 不一致により即座にパニック。
- 全件走査（一時計測）：`tests/adr0071.rs` のループに一時的に `std::panic::catch_unwind` を入れて同じコマンドを実行 -> `tests/fixtures/adr0063/sources/` の 11 ファイルでパニックした後、後続ファイルで `emet-builtin-parser` スレッドがスタックオーバーフロー（`SIGABRT`）。

残る問いとして、`mimoid` 側で `unescape_string` の Unicode 10 進数エスケープ対応とネイティブスタック消費削減を実装した後、全フィクスチャおよび `stdlib/` 配下の全 `.emet` で `libpeghs` との完全一致および安定動作が成り立つかを再検証する必要がある。

## 参考文献

- [P1] tett23、peg-hs リポジトリ（`/Users/tett23/repositories/src/github.com/tett23/peg-hs`、コミット `8fa780ef253c79eaddecbca67223572d3e2521cf`）、`docs/adr/0147-separate-pure-cbor-builder-for-mimoid-entry.md`、`scripts/build-mimoid-parser.sh`、`scripts/gen-entry-binding.sh`、`packages/peg-runtime/src/Peg/Runtime/Entry.hs`、`packages/peg-runtime/src/Peg/Runtime/Cbor/Direct.hs`、参照日: 2026-12-17。
- [P2] tett23、Emet リポジトリ `.worktrees/impl-adr-0071`（`09d804ec24d854619d2552bc9f7b13305d5aa419` 上の未コミット試作）、`grammar/Emet.hpeg`（392–400 行目）、`build.rs`（75–143 行目）、`src/parser_backend.rs`（126–230 行目）、`tests/adr0071.rs`（42–216 行目）、`tests/fixtures/adr0063/sources/1f3abd39cb3ab33a.emet`、参照日: 2026-12-17。
- [P3] tett23、Emet 文法生成物（`peg-hs gen --export parseSyntaxRecover --export nameOfSyntaxKind grammar/Emet.hpeg` 出力、`/tmp/gen-emet.hs`）、3511–3530 行目（`peg'rule'MultLit`、全 329 規則）、参照日: 2026-12-17。
- [P4] tett23、mimoid リポジトリ（`/Users/tett23/repositories/src/github.com/tett23/mimoid`、コミット `bd58e5299905920d31942425c2497320c3ed3622`）、`languages/common/src/ir.rs`（415–450 行目 `unescape_string`）、`languages/haskell/src/lower.rs`（279–293、339、1334–1340、2575 行目）、`languages/haskell/lib/Data/ByteString/Builder.hs`（1–45 行目）、参照日: 2026-12-17。
