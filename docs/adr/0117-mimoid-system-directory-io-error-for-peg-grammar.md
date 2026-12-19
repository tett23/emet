# ADR 0117: mimoid（System.Directory と System.IO.Error 補完）への Emet 追従と制約記録

Status: accepted-pending

## 文脈

Emet から `tett23/peg-hs` の `peg-grammar` パッケージを `lang = "haskell"` 依存として取り込むには、`peg-grammar` が参照する外部標準モジュールが `mimoid-hs` の `BASE_LIBRARY` に揃っている必要がある。
[ADR 0112](0112-haskell-stdlib-namespace.md) により、Emet は `hs::...` 名前空間を通じて `BASE_LIBRARY` のモジュールを参照でき、先行する [ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md) は `mimoid` を `d4b79a609a6dfab525bdac4ede615b00af3d18ce` へ更新した。

一方で、`peg-grammar`（`Peg/Grammar/Import/Files.hs`）がインポートする `System.Directory` と `System.IO.Error`、およびそれらを支える `Control.Exception` の `IOException` と `try` は `tett23/mimoid ADR 0137`（`5461df6169866caa2138de9234c82baba53793d2`）で `mimoid` の `main` へ実装およびマージされた。
本 ADR では `tett23/mimoid` を `5461df6169866caa2138de9234c82baba53793d2` へ追従し、同リビジョンで動作する範囲を統合テストで検証しつつ、実機確認で見つかった未対応事項を後続 ADR の対象として明記する。

## 調査した事項

`tett23/mimoid` の `d4b79a609a6dfab525bdac4ede615b00af3d18ce..5461df6169866caa2138de9234c82baba53793d2` の差分を確認したところ、`crates/` 以下に変更はなく、`BASE_LIBRARY`（`languages/haskell/src/program.rs:249-260`）へ `System.Directory` と `System.IO.Error` が追加され、`Control.Exception` に `IOErrorType`、`IOException`、および `try` が追加されている。
また、`System.Directory.doesFileExist` と `pathIsSymbolicLink` は到達可能なときのみ `golem_host.rt_does_file_exist` および `golem_host.rt_path_is_symlink` の `FrontendHostEffect` を出力し、Emet 側は [src/haskell_import.rs](../../src/haskell_import.rs#L3371-L3379) で `dep.core.host_effects` をマージしている。

一方で、Emet 上で実機検証したところ、次の 4 点の制約が判明した。

- **スタンドアロンネイティブ `EmitKind::Exe` のホストディスパッチ未搭載**: Emet は [src/compiler/mod.rs](../../src/compiler/mod.rs#L308-L312) および [src/compiler/mod.rs](../../src/compiler/mod.rs#L450) から `mimoid::compile_mcore_binary` を直接呼び出しており、`mimoid` の CLI 用 C シム（`languages/common/src/cli.rs`）を使わない。`mimoid-native` の `emit_exe_entry` は `__mimoid_set_host_ctx` を呼ばず `DATA_OFF_HOST_FN` が `0` のまま残るため、`rt_does_file_exist` や `rt_path_is_symlink` を実行するスタンドアロンネイティブ実行ファイルは `NATIVE_ERR_HOST_EFFECT`（`5`）を書き込んでトラップする（`aarch64-apple-darwin` では `asm.brk()` による `SIGTRAP`、wait status `5`）。
- **WASI ホストスタブ未同梱**: `TargetTriple::Wasm32WasiP1` へのコンパイルは成功し、出力 Wasm モジュールに `golem_host.rt_does_file_exist` と `golem_host.rt_path_is_symlink` のインポートが含まれるが、Emet 自体は WASI ホストスタブを持たないため実行側ホストが `mimoid ADR 0137` の戻り値規約（`0` と `-3` 等）で提供する必要がある。
- **`hs::System::Directory` 直接ロード時の `prim'` 拒否**: [src/haskell_import.rs](../../src/haskell_import.rs#L1273-L1293) は `BASE_LIBRARY` のソース文字列をユーザモジュール（`is_lib: false`）として `compile_program_with_parser_and_options` へ渡しているため、`prim'doesFileExist` を宣言する `System.Directory` を直接 `hs::System::Directory` としてインポートすると `E03006`（`reserved name 'prim'doesFileExist': names starting with prim' are reserved for the base library`）で拒否される。一方で `prim'` 宣言を持たない `System.IO.Error` は `hs::System::IO::Error` としてロードおよびネイティブ実行できる。
- **`Peg.Grammar.Import.Files` が参照する `Data.ByteString.readFile` 不足**: `tett23/peg-hs` の `Peg/Grammar/Import/Files.hs:70` が呼ぶ `BS.readFile` は `mimoid-hs` の `BASE_LIBRARY` に含まれていない（`tett23/mimoid ADR 0137` が明示的に除外）。

## 実装すること

1. **`tett23/mimoid` 依存リビジョンの更新**:
   Emet の [Cargo.toml](../../Cargo.toml#L14-L15) の `mimoid` および `mimoid-hs` の `rev` を `5461df6169866caa2138de9234c82baba53793d2` へ更新し、[Cargo.lock](../../Cargo.lock) と [fuzz/Cargo.lock](../../fuzz/Cargo.lock) を `--locked` 整合状態で再生成する。

2. **文書およびリビジョン固定テストの同期**:
   [README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [docs/specifications.md](../../docs/specifications.md) の固定 `mimoid` リビジョン表記と制約説明を更新する。
   あわせて、リビジョン文字列を検証する既存テスト（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`）の期待値を `5461df6169866caa2138de9234c82baba53793d2` へ更新する。

3. **統合テスト `tests/adr0117.rs` の追加**:
   `System.Directory`、`System.IO.Error`、および `Control.Exception`（`IOErrorType`、`IOException`、`try`）を用いる `lang = "haskell"` モジュールのコンパイル、`wasm32-wasip1` の `golem_host` インポート出力、`System.IO.Error` と `try`/`ioError` のネイティブ実行、`hs::System::IO::Error` の解決と実行、現行制約（スタンドアロンネイティブ `EmitKind::Exe` のトラップと `hs::System::Directory` の `prim'` 拒否）、およびリビジョン整合を検証する。

## 実装しないこと

- `mimoid` 側の `System.Directory`、`System.IO.Error`、およびランタイムプリミティブ本体の実装（`tett23/mimoid ADR 0137` で実施済み）。
- スタンドアロンネイティブ `EmitKind::Exe` における `golem_host.{rt_does_file_exist, rt_path_is_symlink}` のホストディスパッチ実装（`mimoid-native` 側での対応または別設計として後続 ADR へ分離する）。
- `wasm32-wasip1` 向けの組み込み WASI ホストスタブ実装（実行側ホストが `tett23/mimoid ADR 0137` の規約に従って提供する）。
- [src/haskell_import.rs](../../src/haskell_import.rs#L1273-L1293) の `hs_std` ロード方式の変更による `hs::System::Directory` 直接ロード対応（後続 ADR へ分離する）。
- `Peg/Grammar/Import/Files.hs:70` が参照する `Data.ByteString.readFile` の追加と `Peg.Grammar.Import.Files` 本体の実行検証（後続 ADR へ分離する）。

## 型とデータ構造

Emet 側の型システム、`hs::...` 解決機構（[ADR 0112](0112-haskell-stdlib-namespace.md)）、および IR スキーマに変更はない。
`mimoid-hs` の `BASE_LIBRARY` が新たに `System.Directory` と `System.IO.Error` を含み、Emet の `hs::System::IO::Error` は既存の `PackageOrigin::HsStd` 経路で解決される。
`IO` 戻り値や `IOError` 境界の扱いには [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) の境界規則をそのまま適用する。

## 不変条件

- `I1`: `System.Directory`（`doesFileExist`, `pathIsSymbolicLink`）、`System.IO.Error`（`IOError`, `ioError`, `isDoesNotExistError`, `isPermissionError`, `mkIOError`）、および `Control.Exception`（`IOErrorType`, `try`）をインポートする `lang = "haskell"` モジュールは `check_project_dir`、ネイティブ `EmitKind::Exe` ビルド、および `wasm32-wasip1` ビルドを通過する。`wasm32-wasip1` 出力には `golem_host`、`rt_does_file_exist`、および `rt_path_is_symlink` のインポートが含まれる。`System.Directory` を実行しない `System.IO.Error` および `try`/`ioError` 経路はネイティブ実行で期待結果を返し、`System.Directory` を実行するスタンドアロンネイティブ `EmitKind::Exe` はホストディスパッチ未搭載のため非零終了する（`aarch64` Unix では `SIGTRAP`）。
- `I2`: Emet が固定する `mimoid-hs` の `BASE_LIBRARY` に `System.Directory` と `System.IO.Error` が含まれ、`hs::System::IO::Error` は `check_project_dir` とネイティブ実行を通過する。現行の `hs_std` ロード方式では `hs::System::Directory` の直接インポートが `prim'doesFileExist` 予約名エラー（`E03006`）で拒否されることをテストで固定する。
- `I3`: Emet の [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、および [fuzz/Cargo.lock](../../fuzz/Cargo.lock) が参照する `mimoid` と `mimoid-hs` のリビジョンが `5461df6169866caa2138de9234c82baba53793d2` で一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `System.Directory` と `System.IO.Error` をインポートする `lang = "haskell"` 依存 | 型検査とネイティブ・`wasm32-wasip1` ビルドを通過し、Wasm に `golem_host.{rt_does_file_exist, rt_path_is_symlink}` が含まれる | `I1` |
| `System.IO.Error` と `try`/`ioError` のみを使うネイティブ実行 | 正常終了し期待値（`10071`）を出力する | `I1` |
| `doesFileExist` と `pathIsSymbolicLink` を呼ぶスタンドアロンネイティブ `EmitKind::Exe` | ホストディスパッチ未搭載のため非零終了する（`aarch64` Unix では `SIGTRAP`） | `I1` |
| `hs::System::IO::Error` のインポートと実行 | 型検査とネイティブ実行を通過し期待値（`42`）を出力する | `I2` |
| `hs::System::Directory` の直接インポート | 現行 `is_lib: false` ロードにより `prim'doesFileExist` の診断エラーを返す | `I2` |
| `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock` のリビジョン検査 | `mimoid` と `mimoid-hs` がすべて `5461df6169866caa2138de9234c82baba53793d2` で一致する | `I3` |

## 受けいれ条件

- `A1`: `tett23/mimoid ADR 0137` が `mimoid` の `main`（`5461df6169866caa2138de9234c82baba53793d2`）へマージされ、Emet の [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、および [fuzz/Cargo.lock](../../fuzz/Cargo.lock) が同リビジョンへ更新されている。
- `A2`: [README.md](../../README.md)、[README.ja.md](../../README.ja.md)、[docs/specifications.md](../../docs/specifications.md)、およびリビジョン固定テストが更新されている。
- `A3`: `tests/adr0117.rs` が不変条件 `I1` から `I3` を検証し、`cargo test --locked`（対象統合テスト、`adr0027`、`adr0038`、`--lib`）および `adr-guard` 検査がすべて通過する。

## テスト設計

`tests/adr0117.rs` に次の 3 件のテストケースを実装する。

- `adr0117_i1_system_directory_and_io_error_compile_and_wasi_imports`: `System.Directory`、`System.IO.Error`、および `Control.Exception` を用いる `lang = "haskell"` 依存について、`check_project_dir`、`wasm32-wasip1` の `golem_host` インポート出力、スタンドアロンネイティブ `EmitKind::Exe` のトラップ挙動、および `System.IO.Error` + `try`/`ioError` 経路のネイティブ実行（`10071`）を検証する（`I1`）。
- `adr0117_i2_hs_std_io_error_and_directory_base_library`: `BASE_LIBRARY` への `System.Directory` と `System.IO.Error` の登録、`hs::System::IO::Error` の型検査と実行（`42`）、および `hs::System::Directory` の現行 `prim'doesFileExist` 拒否挙動を検証する（`I2`）。
- `adr0117_i3_mimoid_revision_consistency`: `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` の `mimoid` と `mimoid-hs` リビジョン一致を検証する（`I3`）。

## トレードオフ

`mimoid-native` のホストディスパッチや `mimoid-hs` の `is_lib` API、`Data.ByteString.readFile` を本 ADR の完了条件から外してリビジョン追従を先にマージすることで、Emet 側へ一時的な C シムやリスクの高いロード回避策を持ち込まずに `5461df6` へ追従できる。
一方で、スタンドアロンネイティブ実行での `doesFileExist` / `pathIsSymbolicLink` 呼び出し、`hs::System::Directory` 直接ロード、および `Peg.Grammar.Import.Files` 本体の取り込みは後続 ADR が完了するまで動作しないため、これらの制約を本 ADR、`docs/specifications.md`、および `tests/adr0117.rs` に明示して誤解を防ぐ。

## 参考文献

- [ADR 0112: Haskell 標準ライブラリ専用名前空間 hs:: の導入](0112-haskell-stdlib-namespace.md)
- [ADR 0113: mimoid を 6400689 へ更新し mcore-ir の ValType タグ 6..=8 に対応する](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)
- [ADR 0115: peg-runtime 無改造取り込みのための非ボックス化拡張と RankNTypes の許可および境界エクスポート制御](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)
- [ADR 0116: mimoid（PatternGuards、PatternSynonyms、ViewPatterns 対応）への Emet 追従と統合検証](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)
- [src/haskell_import.rs](../../src/haskell_import.rs)
- [src/compiler/mod.rs](../../src/compiler/mod.rs)
- [Cargo.toml](../../Cargo.toml)
- [Cargo.lock](../../Cargo.lock)
- [fuzz/Cargo.lock](../../fuzz/Cargo.lock)
- `tett23/mimoid` `ADR 0137`: `docs/adr/0137-system-directory-and-io-error-for-peg-grammar.md`
- `tett23/peg-hs`: `packages/peg-grammar/src/Peg/Grammar/Import/Files.hs:70`
