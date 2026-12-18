# peg-hs の Emet Haskell import 到達範囲調査（2026-12-18）

## 概要

本調査の問いは、`tett23/peg-hs`（HEAD `3ec8b813e6fa09bebc828864abd2239418058e99`）のパッケージ群を Emet（HEAD `3ff8b93`）の `lang = "haskell"` 依存（[ADR 0103](../adr/0103-import-haskell-modules-via-mimoid.md)）として `import` したときに、どこまでコンパイル・実行でき、どこで停止するかを特定することである。

調査の結果、`peg-hs` の 7 パッケージ（`peg-runtime`, `peg-grammar`, `peg-codegen`, `peg-lsp`, `peg-clib`, `peg-hooks`, `peg-cli`）はすべて無改造では `emet check` / `emet build` を通過しなかった。ブロッカーは 3 層に分かれる。第一に、`StrictHaskell2010` による GHC 拡張・FFI の拒否（`E03006`）である。第二に、プラグマを持たない `Peg.Runtime.Position` や `Data.Text` でも発火する `mimoid-hs` `derive.rs:269` の `deriving` 再パース不備（`libpeghs support is disabled`）である。第三に、`Peg.Runtime.Cbor.Direct` の `GHC.IO` 等 11 モジュール不足と、Emet 型境界（`HsBoundaryTy`）における `Data.ByteString.ByteString` 受け渡し時の実行時 `SIGSEGV`（`exit=139`）である。

一方で、`deriving` を持たない独自代数的データ型（`data Pos = Pos Int Int Int`）は Emet 側からの生成・パターンマッチ・ネイティブ実行（`exit=0`、出力 `15`）まで正常に動作した。実用的な `peg-hs` import を実現するには、これら 3 層（4 つのギャップ）を順に解消する必要がある。

## 範囲と方法

調査対象は `tett23/peg-hs`（`3ec8b813e6fa09bebc828864abd2239418058e99`）の `packages/` 配下全 7 パッケージ、Emet（`3ff8b93`）の [`src/haskell_import.rs`](../../src/haskell_import.rs)・[`src/manifest.rs`](../../src/manifest.rs)、および `mimoid`（`b6314784cd68d07c44837608b78df65d9150c761`）の `languages/haskell/` である。

調査方法は静的ソース・`.cabal` 照合と、`/tmp/emet_peghs_probe/` 配下に作成した独立プロジェクト群に対する `emet check` / `emet build` / ネイティブ実行の実測である。元リポジトリは一切変更していない。

```mermaid
flowchart TD
  Start["peg-hs パッケージを lang='haskell' で import"] --> L1{"GHC 拡張 / FFI / CPP を含むか"}
  L1 -- "Yes (ほぼ全パッケージ)" --> Err1["E03006: StrictHaskell2010 拒否"]
  L1 -- "No (Position やプラグマ除去後)" --> L2{"deriving / Data.Char を含むか"}
  L2 -- "Yes (Position, Text, ADT)" --> Err2["E03006: derive.rs:269 libpeghs disabled"]
  L2 -- "No" --> L3{"BASE_LIBRARY に全依存があるか"}
  L3 -- "No (Cbor.Direct, Codegen 等)" --> Err3["E03006: unknown module"]
  L3 -- "Yes" --> L4{"境界型が HsBoundaryTy 対応か"}
  L4 -- "ByteString" --> Crash["build 成功後に実行時 SIGSEGV (exit=139)"]
  L4 -- "独自 ADT (deriving 無し)" --> OK["check / build / 実行すべて成功 (exit=0)"]
```

## 詳細

### 全 7 パッケージの静的調査

| パッケージ | `default-language` / `default-extensions` | `.hs` で使用中の主な `LANGUAGE` 拡張・FFI・CPP | `mimoid` に在る外部 import 数 | `mimoid` に無い主な外部 import |
| --- | --- | --- | ---: | --- |
| `peg-runtime` | `GHC2021` | `BangPatterns`, `LambdaCase`, `OverloadedStrings`, `MagicHash`, `RankNTypes`, `UnboxedSums`, `UnboxedTuples` | 30 | 11（`GHC.IO`, `Foreign.*`, `Data.ByteString.Unsafe`, `Data.Array`, `Data.Array.Byte`, `Data.Text.Foreign` 等、すべて `Peg.Runtime.Cbor.Direct`） |
| `peg-grammar` | `GHC2021` | `PatternSynonyms`, `ViewPatterns`, `LambdaCase`, `OverloadedStrings` | 14 | 6（`Data.ByteString.Char8`, `Data.Graph`, `Data.Map`, `System.Directory`, `System.FilePath`, `System.IO.Error`） |
| `peg-codegen` | `GHC2021` | `LambdaCase`, `OverloadedStrings` | 6 | 1（`Numeric.Natural`） |
| `peg-lsp` | `GHC2021` / `LambdaCase`, `OverloadedStrings` | ソース先頭にはプラグマ無し（`.cabal` 依存） | 15 | 4（`Data.ByteString.Char8`, `Data.Sequence`, `Data.Text.IO`, `Text.Read`） |
| `peg-clib` | `GHC2021` / `LambdaCase`, `OverloadedStrings` | `ForeignFunctionInterface`（`foreign` 宣言 5 箇所、`cbits/peghs.c`） | 6 | 9（`Foreign.C.*`, `Foreign.Marshal.*`, `Foreign.StablePtr`, `Data.ByteString.Unsafe`, `Data.Version` 等） |
| `peg-hooks` | `GHC2021` | `OverloadedStrings`, `StaticPointers` | 5 | 13（`Cabal`, `Cabal-hooks`, `Distribution.*`, `Data.List.NonEmpty`, `System.*` 等） |
| `peg-cli` | `GHC2021` / `LambdaCase` | `BangPatterns`, `OverloadedStrings`, `LambdaCase`, `MultiWayIf`, `ScopedTypeVariables`, `CPP` | 13 | 24（`System.Directory`, `System.Process`, `System.Posix.Directory`, `Control.Concurrent*`, `Data.Text.IO` 等） |

### モジュール別・境界型別の実測結果

| 対象 | 無改造可否 | ブロッカー種別 | 確認した診断コード・実測結果 |
| --- | --- | --- | --- |
| `peg-runtime/src` 全体（相対 `path`） | NG | GHC 拡張拒否 | `E03006`: `StrictHaskell2010 rejects GHC LANGUAGE pragma: {-#LANGUAGE BangPatterns#-}`（`Cbor/Direct.hs`） |
| `peg-runtime/src`（絶対パス指定） | NG | マニフェスト検証 | `error: Haskell dependency \`peg_rt\` must specify \`path\``（`src/manifest.rs:1563`） |
| `Peg.Runtime.Position` 単体 | NG | `deriving` 再パース不備 | `E03006`: `derived instances: libpeghs support is disabled (...) instance Eq GeneralCategory where ...` |
| `Peg.Runtime.{Input,Syntax,Internal,Cbor,Json}` | NG | GHC 拡張拒否 | `E03006`: `OverloadedStrings` / `BangPatterns` / `LambdaCase` 拒否 |
| プラグマ除去後 `peg-runtime` 全体 | NG | 不足モジュール | `E03006`: `unknown module 'GHC.IO'`（`Cbor/Direct.hs:1:1`） |
| プラグマ除去後 `Cbor.Direct` 以外の 8 モジュール | NG | `deriving` 再パース不備 | `E03006`: `derived instances: libpeghs support is disabled`（`GeneralCategory`） |
| `peg-grammar`（`Peg.Grammar`, `Parser`） | NG | GHC 拡張拒否 | `E03006`: `PatternSynonyms` / `LambdaCase` 拒否 |
| `peg-codegen`（`Peg.Codegen`） | NG | GHC 拡張拒否 | `E03006`: `LambdaCase` 拒否 |
| `peg-lsp`（`Peg.Lsp`, `Peg.Lsp.Json`） | NG | 不足モジュール | `E03006`: `unknown module 'Peg.Lsp.Server'` / `unknown module 'Text.Read'` |
| `peg-clib` / `peg-hooks` | NG | FFI / GHC 拡張拒否 | `E03006`: `ForeignFunctionInterface` / `OverloadedStrings` 拒否 |
| `min_adt`（`deriving` 無し `data Pos = Pos Int Int Int`） | **OK** | なし | `check`・`build`・実行すべて成功（`exit=0`、出力 `15`） |
| `min_deriving`（`data P = P Int deriving (Eq, Show)`） | NG | `deriving` 再パース不備 | `E03006`: `derived instances: libpeghs support is disabled` |
| `min_text`（`Data.Text.Text`） | NG | `deriving` 再パース不備 | `Data.Char.GeneralCategory` 経由で `derived instances: libpeghs support is disabled` |
| `min_bs`（`Data.ByteString.ByteString` 境界） | NG | 型境界マーシャリング不備 | `check` と `build` は通過するが実行時に `exit=139`（`SIGSEGV`） |

### 実用化に向けた 4 つのギャップ

第一のギャップは、`mimoid-hs` の `derive.rs:269` が `compile_program_with_parser_and_options` で渡された外部パーサコールバックを使わず、`peghs` feature 無効の `parse_module` を呼んでいる点である。このバグにより `deriving` を含む全 ADT と `Data.Char`（ひいては `Data.Text`）がコンパイル不能になっている。

第二のギャップは、`StrictHaskell2010` と `peg-hs` の GHC 拡張の乖離である。`peg-runtime` ですら `OverloadedStrings`, `LambdaCase`, `BangPatterns` 等を使用しており、安全な糖衣構文を許可するか、`peg-hs` 側に無拡張サブセットを用意しない限り取り込めない。

第三のギャップは、`HsBoundaryTy`（`src/haskell_import.rs:38-54`）における `ByteString` / `Text` 境界の欠如である。`ByteString` を境界で受け渡すと型チェックを通過して実行時 `SIGSEGV` を起こすため、専用マーシャリングの実装が必要である。

第四のギャップは、`mimoid-hs` `BASE_LIBRARY` における標準モジュールの不足である。`Peg.Runtime.Cbor.Direct` の `GHC.IO` / `Foreign.*` を除いても、`Data.Array`、`Data.ByteString.Char8`、`Data.Sequence`、`Data.Text.IO`、`Text.Read`、`Numeric.Natural`、`Data.Graph` 等が不足している。

## 再現と検証コマンド

検証は `/tmp/emet_peghs_probe/` 配下に最小プロジェクト群（`p1_runtime`, `nopragma_all`, `sub_3_no_direct`, `min_adt`, `min_deriving`, `min_text`, `min_bs` 等）を配置して実施した。`PEG_HS="$HOME/.local/opt/emet-peg-hs-3ec8b81/bin/peg-hs"`、`LIBPEGHS="$HOME/.local/opt/emet-peg-hs-3ec8b81/lib/shared/libpeghs.dylib"`、`/Users/tett23/repositories/src/github.com/tett23/emet/target/debug/emet` を用いて、各ディレクトリの `emet check` および `emet build --target aarch64-apple-darwin --emit exe` の終了コード・診断・標準出力を計測した。

## 参考文献

- [P1] `tett23/emet` コミット `3ff8b93`（`src/haskell_import.rs:38-54, 623-678`、`src/manifest.rs:1563`、`Cargo.toml:15`、`tests/adr0103.rs`）
- [P2] `tett23/peg-hs` コミット `3ec8b813e6fa09bebc828864abd2239418058e99`（`/Users/tett23/repositories/src/github.com/tett23/peg-hs/packages/`）
- [P3] `tett23/mimoid` コミット `b6314784cd68d07c44837608b78df65d9150c761`（`languages/haskell/src/derive.rs:269`、`languages/haskell/lib/`）
