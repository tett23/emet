# ADR 0118: peg-hs コアパッケージ群の Emet 組み込みと E2E 統合

Status: accepted-pending

## 文脈

[ADR 0103](0103-import-haskell-modules-via-mimoid.md) と [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) により、Emet は `lang = "haskell"` 依存を通じて安全な構文糖衣を含む Haskell モジュールを取り込めるようになった。
しかし、[2026-12-18 の到達範囲調査](../research/2026-12-18-peg-hs-haskell-import-coverage.md) で判明したとおり、`peg-hs` の実コードを取り込むには、標準ライブラリ不足、`ByteString` と `Text` の型境界、および言語サブセットとコンパイル基盤の拡張という前提課題が残っていた。

これらの前提課題は、先行する [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)（`c39dbe6`）、[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)（`5a12e8d`、`mimoid` `d4b79a6`）、および [ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)（`26bbb76`、`mimoid` `5461df6`）によって段階的に解消され、すべて `accepted` かつ実装完了となった。
さらに、`CombinedHaskellProgram` 試作（`.worktrees/impl-adr-0118`）と [2026-12-19 のビルドギャップ調査](../research/2026-12-19-peg-hs-build-gaps-after-adr0117.md) により、`peg-runtime` はネイティブと `wasm32-wasip1` で実行できる一方、`peg-grammar`、`peg-codegen`、および `peg-lsp` を最後までコンパイル・実行するには追加で [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)（純粋標準ライブラリシンボル補完）および [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)（ネイティブホストディスパッチ、`ByteString` I/O、`is_lib`、および実行権限付与）が必要であることが判明した。

そこで本 ADR では、[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) から [ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md) までの完了済み基盤に加え、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md) と [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) の完了を前提として、`peg-runtime`、`peg-grammar`、`peg-codegen`（およびオプションで `peg-lsp` の純粋部）を Emet に統合し、`.hpeg` 文法のパース、検査、コード生成、および実行をネイティブと Wasm 上で E2E 検証する要件を定める。

## 調査した事項

### 1. peg-hs パッケージ群の依存グラフと純粋性境界

`tett23/peg-hs` の `packages/` 配下にある 7 パッケージの `.cabal` ファイルを調査した結果、コア 4 パッケージと対象外 3 パッケージの依存関係は次のとおりである。

| パッケージ | 内部依存 (`peg-hs` 内) | 主な外部依存 | 純粋性と環境依存の状況 |
| --- | --- | --- | --- |
| `peg-runtime` | なし | `array`, `base`, `bytestring`, `containers`, `text` | `Peg.Runtime.Cbor.Direct` のみ `GHC.IO`, `Foreign.*`, `MagicHash`, `UnboxedTuples` を使用。`Peg.Runtime.Internal` は `MagicHash`, `RankNTypes`, `UnboxedSums`, `UnboxedTuples` を使用 |
| `peg-grammar` | `peg-runtime` | `base`, `bytestring`, `containers`, `directory`, `filepath`, `text` | `Peg.Grammar.Import.Files` のみ `System.Directory`, `System.IO.Error` を使用。他の公開モジュールはこれに依存しない |
| `peg-codegen` | `peg-grammar`（推移的に `peg-runtime`） | `base`, `containers`, `text` | `Peg.Codegen` は純粋関数として実装。生成コードは `Peg.Runtime.Internal` (`PegRt`) を `import` する |
| `peg-lsp` | `peg-grammar`, `peg-runtime` | `base`, `bytestring`, `containers`, `text` | `Peg.Lsp.Interpret`, `Peg.Lsp.Json`, `Peg.Lsp.JsonParser` は純粋。`Peg.Lsp`, `Peg.Lsp.Server`, `Peg.Lsp.Rpc` は `System.IO` 等を使用 |
| `peg-clib` | `peg-grammar`, `peg-lsp`, `peg-runtime` | `base`, `bytestring`, `containers`, `text` | `ForeignFunctionInterface` (`foreign export` 5 箇所) と `cbits/peghs.c` に依存 |
| `peg-hooks` | `peg-codegen`, `peg-grammar` | `Cabal`, `Cabal-hooks`, `Cabal-syntax`, `directory`, `filepath` | Cabal ビルドフック専用 |
| `peg-cli` | `peg-codegen`, `peg-grammar`, `peg-lsp`, `peg-runtime` | `directory`, `filepath`, `process`, `unix` | POSIX API、外部プロセス起動、および `CPP` 拡張に依存 |

### 2. Emet における複数 `lang = "haskell"` 依存の解決

`src/manifest.rs`（1537〜1572 行）では、`[dependencies]` に複数の `lang = "haskell"` エントリを宣言でき、`src/haskell_import.rs`（481 行）の `collect_haskell_dep_sources` は依存ごとに `.hs` ファイル群と `.cabal` の `default-extensions` を収集する。

しかし、`src/haskell_import.rs`（1083〜1317 行）の `compile_bundle` は、`for (dep_name, dep_src) in deps` ループ（1119 行）内でパッケージごとに独立して `compile_program_with_parser_and_options(&files, &opts, &parser)`（1151 行）を呼び出している。
この構造では、ある `lang = "haskell"` パッケージ（例: `peg-codegen`）が別の `lang = "haskell"` パッケージ（例: `peg-grammar` や `peg-runtime`）のモジュールを `import` しようとしても、コンパイル単位が分離されているためモジュールを解決できない。

### 3. ネイティブおよび Wasm 実行の E2E 検証基盤

`tests/adr0103.rs`（79〜105 行、405〜434 行）では、`compile_package_to_artifacts` を用いてネイティブ実行ファイルおよび `wasm32-wasip1`（`wasmtime` 経由）のビルドと実行結果を比較し、Wasm バイナリ内に `hs_init`、`libHSrts`、および `libc` が混入しないことを検査する基盤が整っている。

### 4. `CombinedHaskellProgram` 試作の検証結果（`.worktrees/impl-adr-0118`）

`.worktrees/impl-adr-0118` の `src/haskell_import.rs`（1084〜1392 行）に `CombinedHaskellProgram` を試作した結果、次の項目を確認した（詳細は [2026-12-19 のビルドギャップ調査](../research/2026-12-19-peg-hs-build-gaps-after-adr0117.md) を参照）。

- 既存および関連テスト 118 件（`85 lib + 5 adr0103 + 5 adr0110 + 7 adr0111 + 5 adr0112 + 5 adr0115 + 3 adr0116 + 3 adr0117`）がすべて通過した。
- 合成パッケージ横断依存 `dep_b::B -> dep_a::A` がネイティブと `wasm32-wasip1` で通過し（`40`/`40`）、重複モジュール名は `E03006` で拒否された。
- `peg-runtime` がネイティブと `wasm32-wasip1` で通過し（`222`/`222`、`hs_init`/`libHSrts`/`libc` 混入なし）、`peg-clib`（`ForeignFunctionInterface`、`Peg/CLib.hs:1`）、`peg-hooks`（`StaticPointers`、`Peg/Hooks.hs:2`）、および `peg-cli`（`CPP`、`app/WorkDir.hs:1`・`test/Main.hs:1`、`src/` 配下に `.hs` なし）は `E03006` で拒否された。
- `peg-grammar`（23）・`peg-codegen`（1）・`peg-lsp`（6）の全 30 個の `src/*.hs` ファイルは構文解析と安全糖衣検証を通過し、`mimoid-hs` `BASE_LIBRARY`（`5461df6`）に存在しない外部モジュール名は 0 件であった。ただし、完全コンパイル・実行は [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md) および [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) のギャップによりブロックされている。

## 実装すること

### 1. 先行 ADR への依存

本 ADR の実装は、完了済みの [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)、[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、および [ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md) に加えて、新たに判明した [ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md) および [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) のすべてが `accepted` となり、実装が完了した段階で本統合テストを確定する。
これら先行 ADR で解消される言語サブセット、標準ライブラリ、型境界、ホストディスパッチ、および CLI 実行権限の基盤の上に、本 ADR の E2E 統合を構築する。
さらに、`docs/roadmap.md`（`8179b42`）に記された「`peg-hs` および `golem` の実行性能で GHC を上回る」目標に向けたベンチマーク（`docs/benchmarks/`）は、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)、および本 ADR の完了後に着手する。

### 2. 組み込み対象パッケージの範囲

`emet.toml` の `[dependencies]` に `lang = "haskell"` として無改造のコアパッケージ群を組み込めるようにする。

- `peg-runtime`: パッケージ全体を取り込み対象とする（[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) により、境界対応の純粋 API と `Peg.Runtime.Cbor.Direct.renderParseResultCbor` は呼び出し可能であり、非境界関数や I/O 関数は遅延エラーで隔離される）。
- `peg-grammar`: パッケージ全体を取り込み対象とする（[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md) と [ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md) により、`Peg.Grammar.Import.Files` を含めてコンパイルを通過する）。
- `peg-codegen`: パッケージ全体（`Peg.Codegen`）を取り込み対象とする。
- オプション対象として `peg-lsp`（特に `Peg.Lsp.Interpret`, `Peg.Lsp.Json`, `Peg.Lsp.JsonParser` の純粋部）を取り込み対象とする。

### 3. 複数 `lang = "haskell"` パッケージ間の共有と依存解決

`src/haskell_import.rs` の `compile_bundle` を拡張し、複数の `lang = "haskell"` 依存が相互にモジュールを参照できるよう依存解決を統合する。

1. 各 `lang = "haskell"` 依存から収集した `.hs` ファイル群と `.cabal` 由来拡張設定を検証したうえで、パッケージ横断のモジュール解決空間を構築する。
2. 同一の完全修飾モジュール名が複数の依存間で重複定義されている場合は、曖昧さを許さず `E03006`（`CODE_HASKELL_IMPORT`）で拒否する。
3. コンパイル後の `FrontendCoreModule` マージ（`merge_haskell_into_frontend`）において、共有依存（例: `peg-runtime`）由来のデータ型、コンストラクタ、および関数シンボルが重複登録されないよう一意性を保つ。
4. 2 パス相互再帰（`ExternalEmetBridge`）は統合された Haskell モジュール群に対しても従来どおり機能させる。

### 4. `.hpeg` 文法処理の E2E 統合

Emet プログラムから `peg-grammar`、`peg-codegen`（およびオプションで `peg-lsp` 純粋部）を呼び出し、次の E2E フローがネイティブバイナリおよび `wasm32-wasip1` 上で動作することを検証する。

1. `.hpeg` 文法文字列のパース（`Peg.Grammar.Parser.parseGrammar`）および静的検査（`Peg.Grammar.Check.check`）。
2. 検査済み文法からの Haskell パーサコード生成（`Peg.Codegen.generateFromSource`）。
3. オプションとして `Peg.Lsp.Interpret.interpreted` による文法解釈と JSON 診断生成。
4. `peg-codegen` が生成したパーサモジュール（`Peg.Runtime.Internal` 依存）を `peg-runtime` とともにコンパイルおよび実行し、入力テキストに対するパース結果を返すことの確認。

## 実装しないこと

- `peg-clib`（`ForeignFunctionInterface` による `foreign export` および `cbits/peghs.c`）の組み込み。
- `peg-hooks`（`Cabal`、`Cabal-hooks`、`Cabal-syntax`、および `StaticPointers` に依存するビルドフック）の組み込み。
- `peg-cli`（`process`、`unix`、および `CPP` に依存する POSIX やプロセス起動や CLI 実行基盤）の組み込み。
- Hackage からの自動パッケージ取得、および Emet ビルドパイプラインからの `cabal` コマンド呼び出し。

## 型とデータ構造

`src/haskell_import.rs` の `compile_bundle` における複数パッケージ統合にあたり、パッケージ単位のソース収集結果（`HaskellDepSources`）を保持しつつ、コンパイル段階ではパッケージ横断のモジュール解決単位を扱う。

```rust
/// 複数の `lang = "haskell"` 依存を横断してモジュール解決を行うための統合入力。
struct CombinedHaskellProgram<'a> {
    /// `(dep_name, file_path, rel_path, effective_source)` の組。
    /// 完全修飾モジュール名の重複は構築時に `E03006` として拒否する。
    modules: Vec<(&'a str, PathBuf, &'a str, String)>,
}
```

## 不変条件

- `I1`: 複数の `lang = "haskell"` 依存（例: `peg-runtime`、`peg-grammar`、`peg-codegen`、および `peg-lsp` 純粋部）が互いにモジュールを `import` するとき、依存グラフ上の到達可能モジュールがすべて解決され、パッケージ境界を越えた関数呼び出しと代数的データ型受け渡しが型エラーなく成立する。
- `I2`: 同一の有効な `.hpeg` 文法文字列を入力としたとき、`Peg.Grammar.Parser.parseGrammar`、`Peg.Grammar.Check.check`、および `Peg.Codegen.generateFromSource` の出力は、ネイティブ実行と `wasm32-wasip1` 実行でバイト単位で完全に一致する。
- `I3`: `peg-codegen` により生成されたパーサモジュールを `peg-runtime` とともに Emet でコンパイルおよび実行したとき、任意の入力文字列に対するパース結果および構文エラー診断は、ネイティブ実行と `wasm32-wasip1` 実行で一致する。
- `I4`: `wasm32-wasip1` ターゲットでビルドされた Wasm バイナリには、`hs_init`、`libHSrts`、および `libc` へのシンボル参照や未解決ホストインポートが含まれない。
- `I5`: 複数の `lang = "haskell"` 依存間で同一の完全修飾モジュール名が重複定義された場合、または対象外パッケージ（`peg-clib`、`peg-hooks`、`peg-cli`）に含まれる非許可拡張や `foreign export` が取り込まれた場合、ビルドは成功せず `E03006` で拒否される。

### 境界入力表

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空の `.hpeg` 文法文字列 | 構文エラー診断を返し、ネイティブと Wasm で同一結果となる | `I2` |
| 1 規則のみの最小 `.hpeg` 文法と空の入力文字列 | パースとコード生成が成功し、生成パーサの実行結果がネイティブと Wasm で一致する | `I1, I2, I3, I4` |
| `peg-runtime`、`peg-grammar`、および `peg-codegen`（加えて `peg-lsp`）の複数依存構成 | 依存間モジュールが解決され、Wasm 出力に GHC RTS シンボルが混入しない | `I1, I4` |
| 2 つの `lang = "haskell"` 依存が同一モジュール名を定義 | ビルド前に `E03006` で拒否される | `I5` |
| `peg-clib`、`peg-hooks`、または `peg-cli` を `lang = "haskell"` 依存に指定 | FFI や非許可拡張により `E03006` で拒否される | `I5` |

## 受けいれ条件

- `A1`: [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)、[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、および [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) の 5 つがすべて `accepted` かつ実装完了している。
- `A2`: `emet.toml` に `peg-runtime`、`peg-grammar`、`peg-codegen`（およびオプションで `peg-lsp`）を `lang = "haskell"` 依存として宣言し、`emet check` および `emet build` がネイティブと `wasm32-wasip1` の両ターゲットで成功する。
- `A3`: Emet プログラムから `.hpeg` 文法文字列を渡してパース、検査、およびコード生成を実行し、ネイティブ実行と `wasmtime` による `wasm32-wasip1` 実行の標準出力が一致する。
- `A4`: 生成されたパーサモジュール（または `Peg.Lsp.Interpret.interpreted`）を `peg-runtime` と結合して実行し、有効入力と不正入力の双方でネイティブと Wasm の結果が一致する。
- `A5`: モジュール名重複、および対象外パッケージ（`peg-clib`、`peg-hooks`、`peg-cli`）の取り込み試行が `E03006` で拒否されることを自動テストで確認できる。

## テスト設計

結合および E2E テストは `tests/adr0118.rs` に配置し、各テスト名は [ADR の命名規則](https://github.com/tett23/dotfiles) に従って `adr0118_i<番号>_...` または `adr0118_a<番号>_...` とする。

- `adr0118_i1_a2_cross_package_peg_hs_core_resolution`: `peg-runtime`、`peg-grammar`、および `peg-codegen`（必要に応じて `peg-lsp`）を同時に `lang = "haskell"` 依存に指定し、ネイティブと `wasm32-wasip1` の双方でコンパイルできることを検証する。
- `adr0118_i2_i3_a3_a4_hpeg_parse_check_codegen_e2e_parity`: サンプル `.hpeg` 文法を Emet 側からパース、検査、およびコード生成し、さらに生成パーサを `peg-runtime` と結合して実行した標準出力がネイティブと `wasmtime` で一致することを検証する。
- `adr0118_i4_wasm_contains_no_ghc_rts`: `wasm32-wasip1` 出力バイト列に `hs_init`、`libHSrts`、および `libc` が含まれないことを検証する。
- `adr0118_i5_a5_rejects_duplicate_modules_and_excluded_packages`: 重複モジュール定義および `peg-clib`、`peg-hooks`、`peg-cli` の取り込みが `E03006` で拒否されることを検証する。

## トレードオフ

複数 `lang = "haskell"` 依存を統合モジュール空間でコンパイルする方式は、パッケージ間の型共有や 2 パス相互再帰の実装を単純に保てる反面、異なる依存パッケージが偶然同じモジュール名を定義した場合に衝突する。
本 ADR では、暗黙のシャドーイングによる不整合を防ぐため、モジュール名の重複は `E03006` で明示的に拒否する方針を採る。

また、`peg-runtime` や `peg-grammar` を無改造のまま取り込む設計では、`hPutCbor` 等の I/O 関数は [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) により Emet からの直接呼び出しを禁止し、`Peg.Grammar.Import.Files` のホストファイルシステム操作は [ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md) の境界に従い `wasm32-wasip1` 非対応環境で `IOException` として扱う。
そのため、純粋性とポータビリティを保ちたい E2E ワークフローでは、ファイル読み込みの代わりにメモリ上の `.hpeg` 文字列を渡す入口（`Peg.Grammar.Parser.parseGrammar` や `Peg.Grammar.Import.resolveImports` 等）を利用する。

## 参考文献

- `tett23/emet`: `src/haskell_import.rs`（481 行, 1083〜1317 行, 3343 行）、`src/manifest.rs`（1537〜1572 行）、`tests/adr0103.rs`（79〜105 行, 405〜434 行）
- `tett23/emet`: [ADR 0103](0103-import-haskell-modules-via-mimoid.md)、[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)、[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)、[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)、[2026-12-18 の到達範囲調査](../research/2026-12-18-peg-hs-haskell-import-coverage.md)、[2026-12-19 のビルドギャップ調査](../research/2026-12-19-peg-hs-build-gaps-after-adr0117.md)
- `tett23/peg-hs`: `packages/peg-runtime/peg-runtime.cabal`、`packages/peg-grammar/peg-grammar.cabal`、`packages/peg-codegen/peg-codegen.cabal`、`packages/peg-lsp/peg-lsp.cabal`、`packages/peg-clib/peg-clib.cabal`、`packages/peg-hooks/peg-hooks.cabal`、`packages/peg-cli/peg-cli.cabal`
