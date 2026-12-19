# peg-hs のビルドギャップ調査（root [ADR 0117](../adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md) 完了後・2026-12-19）

## 概要

本調査の問いは、[root ADR 0115](../adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md)（`c39dbe6`）、[root ADR 0116](../adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)（`5a12e8d`）、および [root ADR 0117](../adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md)（`26bbb76`）の完了後、`tett23/peg-hs`（`671b3a6`）のコアパッケージ群（`peg-runtime`、`peg-grammar`、`peg-codegen`、`peg-lsp`）を Emet の `lang = "haskell"` 依存として組み込む際に残るブロッカーを特定することである。

調査の結果、`CombinedHaskellProgram` 試作（`.worktrees/impl-adr-0118`）により、複数パッケージの横断コンパイル、`peg-runtime` のネイティブおよび `wasm32-wasip1` 実行、ならびに `peg-grammar`・`peg-codegen`・`peg-lsp` の全 30 個の `src/*.hs` ファイルの構文解析と安全糖衣検証は通過した。また、`mimoid-hs` の `BASE_LIBRARY`（`5461df6`）に存在しない外部モジュール名は 0 件である。

一方で、`peg-grammar`、`peg-codegen`、および `peg-lsp` のコンパイルと実行を阻むギャップは 2 層に整理された。第一の層は `mimoid-hs`（`5461df6`）における純粋標準ライブラリシンボルの不足と未再エクスポートであり、[ADR 0119](../adr/0119-mimoid-peg-hs-stdlib-symbols-sync.md)（上流計画 `tett23/mimoid ADR 0139`）で追跡する。第二の層はスタンドアロンネイティブ `EmitKind::Exe` のホストディスパッチ未呼び出し、`Data.ByteString` の I/O 関数不足、`hs::System::Directory` の `is_lib: false` 問題、および `write_build_output` の実行権限（`+x`）未付与であり、[ADR 0120](../adr/0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)（上流計画 `tett23/mimoid ADR 0140`）で追跡する。

## 範囲と方法

調査対象は、Emet `26bbb769c38ba186262863324ff952bf6e0903ba`（および試作ワークツリー `.worktrees/impl-adr-0118`）、`tett23/mimoid` `5461df6169866caa2138de9234c82baba53793d2`、ならびに `tett23/peg-hs` `671b3a6e13bb5f19a1448b9944cf271add9ded14` である。先行する [2026-12-18 の到達範囲調査](2026-12-18-peg-hs-haskell-import-coverage.md) 以降に完了したマイルストーンは、次の表のとおりである。

| マイルストーン | Emet コミット | 固定された `mimoid` rev | 内容 |
| --- | --- | --- | --- |
| [root ADR 0115](../adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md) | `c39dbe6` | （`mimoid` 更新なし） | 非ボックス化拡張・`RankNTypes` 許可と境界エクスポート制御 |
| `docs/roadmap.md` GHC 性能目標 | `8179b42` | — | `peg-hs` および `golem` の実行性能で GHC を上回る目標を追記 |
| [root ADR 0116](../adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md) | `5a12e8d` | `d4b79a609a6dfab525bdac4ede615b00af3d18ce` | `PatternGuards`、`PatternSynonyms`、`ViewPatterns` への追従 |
| [root ADR 0117](../adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md) | `26bbb76` | `5461df6169866caa2138de9234c82baba53793d2` | `System.Directory` および `System.IO.Error` 最小対応への追従 |

検証方法は、ローカル clone に対する静的コード照合、`.worktrees/impl-adr-0118` での `CombinedHaskellProgram` 試作によるテスト実行、および `mimoid` の `languages/haskell/lib/` に対するシンボル定義・エクスポート照合である。なお、本報告で `tett23/mimoid ADR 0139` および `tett23/mimoid ADR 0140` と記す上流 ADR は、本調査時点の `mimoid` `5461df6` には未収録の計画番号である。また、`peg-hs` に対する GHC 比較ベンチマークは、これらのブロッカー解消と [ADR 0118](../adr/0118-peg-hs-core-packages-e2e-integration.md) 完了後の課題であり、本調査では性能値を計測していない。

```mermaid
flowchart TD
  Start["peg-hs コア 4 パッケージ（671b3a6）"] --> Parse["構文解析・安全糖衣検証・外部モジュール照合"]
  Parse --> OkParse["30 ファイルすべて通過 / 未定義モジュール名 0 件"]
  OkParse --> RT["peg-runtime: native + wasm32-wasip1 (222/222) 通過"]
  OkParse --> Core3["peg-grammar / peg-codegen / peg-lsp"]
  Core3 -.-> Gap1["ブロッカー 1: mimoid-hs 純粋 stdlib シンボル不足 (ADR 0119)"]
  Core3 -.-> Gap2["ブロッカー 2: native host dispatch / BS I/O / is_lib / +x (ADR 0120)"]
  Gap1 --> E2E["ADR 0118 E2E 統合"]
  Gap2 --> E2E
  E2E --> Bench["後続: GHC 比較ベンチマーク（docs/roadmap.md, 8179b42）"]
```

## 詳細

### 1. `CombinedHaskellProgram` 試作と到達状況

`.worktrees/impl-adr-0118` の [`src/haskell_import.rs`](../../src/haskell_import.rs)（試作ワークツリーの 1084〜1392 行、`git diff --stat` で 236 行追加・115 行削除）に、`CombinedHaskellProgram` を実装した。この試作は複数の `lang = "haskell"` 依存から収集したモジュールを単一のモジュール空間へ統合し、完全修飾モジュール名の重複を `E03006` で拒否する [P1]。

試作に対するテスト確認では、合計 118 件（`85 lib + 5 adr0103 + 5 adr0110 + 7 adr0111 + 5 adr0112 + 5 adr0115 + 3 adr0116 + 3 adr0117`）がすべて通過した。さらに、試作上で次の動作が確認された（これらは先行試作セッションで確認済みの結果であり、本調査文書の作成時に再実行していないため、最終確定は `tests/adr0118.rs` の導入時に行う）。

| 確認対象 | 結果 | 備考 |
| --- | --- | --- |
| 合成パッケージ横断依存 `dep_b::B -> dep_a::A` | 通過 | ネイティブと `wasm32-wasip1` の双方で `40`/`40` |
| 重複モジュール名定義 | 拒否 | `E03006`（`CODE_HASKELL_IMPORT`） |
| `peg-runtime`（`src/*.hs` 9 ファイル） | 通過 | ネイティブと `wasm32-wasip1` の双方で `222`/`222`、`hs_init`/`libHSrts`/`libc` 混入なし |
| `peg-clib` | 拒否 | `ForeignFunctionInterface`（`Peg/CLib.hs:1`）により `E03006` |
| `peg-hooks` | 拒否 | `StaticPointers`（`Peg/Hooks.hs:2`）により `E03006` |
| `peg-cli` | 拒否 | `CPP`（`app/WorkDir.hs:1`、`test/Main.hs:1`）により `E03006`（`src/` 配下に `.hs` は 0 ファイル） |
| `peg-grammar`（23）・`peg-codegen`（1）・`peg-lsp`（6） | 解析通過 | 全 30 個の `src/*.hs` が構文解析と安全糖衣検証を通過。外部モジュール名の不足は `mimoid-hs` `5461df6` で 0 件 |

### 2. ブロッカー 1: `mimoid-hs`（`5461df6`）の純粋標準ライブラリシンボル不足

`mimoid` `5461df6` の `languages/haskell/lib/` を直接照合した結果、`peg-grammar`、`peg-codegen`、および `peg-lsp` が参照する純粋シンボルのうち、未定義または未再エクスポートの項目は次のとおりである [P2]。これらは [ADR 0119](../adr/0119-mimoid-peg-hs-stdlib-symbols-sync.md) および上流計画 `tett23/mimoid ADR 0139` の対象となる。

| モジュール | 状態 | シンボル（件数） | 照合元 |
| --- | --- | --- | --- |
| `Data.Text` | 未定義・未エクスポート | `all`, `any`, `breakOn`, `breakOnEnd`, `cons`, `count`, `drop`, `dropEnd`, `dropWhile`, `dropWhileEnd`, `filter`, `foldr`, `head`, `lines`, `span`, `split`, `splitAt`, `stripEnd`, `stripPrefix`, `stripStart`, `stripSuffix`, `take`, `takeWhile`, `takeWhileEnd`, `unwords`, `words`（26 件） | `languages/haskell/lib/Data/Text.hs` |
| `Data.Map.Strict` | `Data.Map.Internal` に定義・エクスポート済みだが未再エクスポート | `elems`, `fromList`, `keys`, `map`, `member`, `null`, `toAscList`, `toList`（8 件） | `languages/haskell/lib/Data/Map/Strict.hs:3-13`、`Data/Map/Internal.hs` |
| `Data.Map.Strict` / `Data.Map.Internal` | 両モジュールで未定義・未エクスポート | `filter`, `fromListWith`, `fromSet`, `keysSet`, `mapWithKey`（5 件） | `languages/haskell/lib/Data/Map/Strict.hs`、`Data/Map/Internal.hs` |
| `Data.Set` | 未定義・未エクスポート | `disjoint`（1 件） | `languages/haskell/lib/Data/Set.hs` |
| `Data.Char` | 未定義・未エクスポート | `isAsciiUpper`（1 件） | `languages/haskell/lib/Data/Char.hs` |
| `Data.List` | 未定義・未エクスポート | `inits`, `mapAccumL`（2 件） | `languages/haskell/lib/Data/List.hs` |
| `Data.ByteString` | 未定義・未エクスポート（純粋関数） | `breakSubstring`, `isPrefixOf`, `null`, `splitAt`（4 件） | `languages/haskell/lib/Data/ByteString.hs` |

### 3. ブロッカー 2: ランタイム・ホストディスパッチ・API・CLI 権限のギャップ

純粋シンボル以外の残課題は、実行時トラップ、`ByteString` I/O API、`hs::System::Directory` の予約名誤検出、およびネイティブ実行ファイルの権限欠落の 4 点と、`wasm32-wasip1` のホスト契約整理である [P1][P2][P3]。

| ID | ギャップ | 確認した事実と根拠 | 影響 |
| --- | --- | --- | --- |
| G1 | スタンドアロンネイティブ `EmitKind::Exe` のホストディスパッチ未呼び出し | Emet は `src/compiler/mod.rs:450` の `compile_mcore_bytes_with_mimoid` を経由して `src/compiler/mod.rs:312` で `mimoid::compile_mcore_binary` を直接呼び出し、`mimoid` の C シム（`languages/common/src/cli.rs:186,200`）を使用しない。`mimoid-native` の `emit_exe_entry`（`crates/mimoid-native/src/aarch64.rs:4233`、`x86_64.rs:4459`）は `__mimoid_set_host_ctx` を呼ばないため、`rt_does_file_exist` 等の実行時に `NATIVE_ERR_HOST_EFFECT = 5`（`crates/mimoid-native/src/lib.rs:978`、`aarch64.rs:5901,5927,5942`、`x86_64.rs:6104,6145,6160`）を書き込んでトラップする（`aarch64-apple-darwin` では `asm.brk()` による `SIGTRAP`、wait status `5`） | `System.Directory` 等を使うスタンドアロンネイティブ実行ファイルが実行時に停止する |
| G2 | `Data.ByteString` の I/O 関数不足 | `mimoid` `5461df6` の `languages/haskell/lib/Data/ByteString.hs` に `readFile`、`hGetSome`、`hPut` が未定義である。`peg-hs` では `Peg/Grammar/Import/Files.hs:70` が `BS.readFile` を、`Peg/Lsp.hs:57,82` が `BS.hGetSome` と `BS.hPut`（および `58,69` 行が `BS.null`）を呼び出す | `Peg.Grammar.Import.Files` と `Peg.Lsp` がコンパイルできない |
| G3 | `hs::System::Directory` が `is_lib: false` でコンパイルされる | `src/haskell_import.rs:1273-1293`（試作ワークツリー `1394-1414` 行）は `BASE_LIBRARY` のソース文字列を通常のユーザー入力として `compile_program_with_parser_and_options` へ渡す。`mimoid-hs` の `languages/haskell/src/program.rs:661` はユーザー入力に `is_lib: false` を設定するため、`languages/haskell/lib/System/Directory.hs:9-10` の `prim'doesFileExist` 等が `languages/haskell/src/lower.rs:4137` で `reserved name 'prim'doesFileExist'`（`E03006`）として拒否される | Emet から `hs::System::Directory` を直接 `import` できない |
| G4 | `emet build --emit exe` の出力ファイルに `+x` 権限が付かない | `src/compiler/mod.rs:1162-1191` の `write_build_output` は `EmitKind` を引数に取らず `fs::write(resolved_output, output_bytes)` を呼ぶだけであり、呼び出し元（`src/compiler/mod.rs:1037,1056,1112-1118`）も実行権限を設定しない | `emet build --target aarch64-apple-darwin --emit exe -o <path>` の生成物をそのまま実行できない（`tests/adr0117.rs:61-69` ではテスト側で `0o755` を付与して回避している） |
| G5 | `wasm32-wasip1` のホストインポート契約の未整理 | `mimoid` は到達可能な `System.Directory` 関数に対して `golem_host.rt_does_file_exist` および `golem_host.rt_path_is_symlink`（`languages/common/src/ir.rs:118-144`、`languages/haskell/src/lower.rs:246,251`、`crates/mimoid-wasm/src/wasm.rs:228-238,7509-7520`、`Wasm32Wasip1` は `opts.host_import_module` を使う `src/lib.rs:366-368`、`Wasm32Wasip2` は `DEFAULT_HOST_IMPORT_MODULE` を使う `src/lib.rs:369`、定義は `crates/mimoid-ir/src/options.rs:9`）をインポート出力する。Emet 側は `src/haskell_import.rs:3371-3379` で `host_effects` をマージするのみであり、組み込み提供とホスト側供給の境界が未整理である | Wasm 実行側（`wasmtime` 等）で I/O 系 API を動かす規約を定める必要がある |

## 再現と残る問い

本調査で確認した静的根拠は次のコマンドとファイル参照で再現できる。

1. コミットと `peg-hs` ファイル数の確認: `git rev-parse HEAD`（`emet` `26bbb769c38ba186262863324ff952bf6e0903ba`、`mimoid` `5461df6169866caa2138de9234c82baba53793d2`、`peg-hs` `671b3a6e13bb5f19a1448b9944cf271add9ded14`）および `find packages/<pkg>/src -name '*.hs'`。
2. `mimoid` `5461df6` のシンボル欠落照合: `languages/haskell/lib/Data/{Text,Map/Strict,Map/Internal,Set,Char,List,ByteString}.hs` のエクスポート節とトップレベル定義の確認。
3. ランタイム・API・権限ギャップの確認: `mimoid` の `crates/mimoid-native/src/{lib.rs:978,aarch64.rs:4233,5901,5927,5942,x86_64.rs:4459,6104,6145,6160}`、`languages/haskell/src/{program.rs:661,lower.rs:4137}`、`languages/haskell/lib/System/Directory.hs:9-10`、および `emet` の `src/haskell_import.rs:1273-1293,3371-3379`、`src/compiler/mod.rs:312,450,1037,1056,1112-1118,1162-1191`。

残る問いは次の 2 点である。第一に、[ADR 0119](../adr/0119-mimoid-peg-hs-stdlib-symbols-sync.md) および [ADR 0120](../adr/0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) に対応する上流 `mimoid` の変更（計画 `ADR 0139` / `0140`）が確定した時点で、`peg-grammar`、`peg-codegen`、および `peg-lsp` の全機能が型検査や実行時の別の制約に突き当たらないかは未確認である。第二に、`docs/roadmap.md`（`8179b42`）に記された「`peg-hs` および `golem` の実行性能で GHC を上回る」目標に向けた同一入力ベンチマークは、[ADR 0119](../adr/0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0120](../adr/0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)、および [ADR 0118](../adr/0118-peg-hs-core-packages-e2e-integration.md) がすべて完了した後に `docs/benchmarks/` へ記録する。

## 参考文献

- [P1] 一次資料。`tett23/emet`、`26bbb769c38ba186262863324ff952bf6e0903ba` および `.worktrees/impl-adr-0118`、`src/haskell_import.rs`（1273〜1293 行、3371〜3379 行、試作 1084〜1392 行）、`src/compiler/mod.rs`（312 行、450 行、1037 行、1056 行、1112〜1118 行、1162〜1191 行）、`tests/adr0117.rs`（61〜69 行）、`docs/roadmap.md`（`8179b42`）、参照日 2026-12-19。
- [P2] 一次資料。`tett23/mimoid`、`5461df6169866caa2138de9234c82baba53793d2`、`languages/haskell/lib/{Data/Text.hs,Data/Map/Strict.hs,Data/Map/Internal.hs,Data/Set.hs,Data/Char.hs,Data/List.hs,Data/ByteString.hs,System/Directory.hs}`、`languages/haskell/src/{program.rs:661,lower.rs:215-256,4137}`、`languages/common/src/{cli.rs:102-203,ir.rs:118-144}`、`crates/mimoid-native/src/{lib.rs:978,aarch64.rs:4233,5901,5927,5942,x86_64.rs:4459,6104,6145,6160}`、`crates/mimoid-wasm/src/wasm.rs:228-238,7509-7520`、`crates/mimoid-ir/src/options.rs:9`、`src/lib.rs:366-369`、参照日 2026-12-19。
- [P3] 一次資料。`tett23/peg-hs`、`671b3a6e13bb5f19a1448b9944cf271add9ded14`、`packages/peg-grammar/src/Peg/Grammar/Import/Files.hs:70`、`packages/peg-lsp/src/Peg/Lsp.hs:57-58,69,82`、`packages/peg-clib/src/Peg/CLib.hs:1`、`packages/peg-hooks/src/Peg/Hooks.hs:2`、`packages/peg-cli/{app/WorkDir.hs:1,test/Main.hs:1}`、参照日 2026-12-19。
- [P4] 一次資料。`tett23/emet` 関連 ADR・調査：[ADR 0115](../adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md)、[ADR 0116](../adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](../adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[2026-12-18 の到達範囲調査](2026-12-18-peg-hs-haskell-import-coverage.md)、参照日 2026-12-19。
