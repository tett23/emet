# ADR 0120: スタンドアロンネイティブのホストディスパッチ、ByteString I/O、`hs::` 標準モジュール `is_lib` 扱い、および実行権限付与

Status: accepted-pending

## 文脈

[root ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)（`26bbb76`、`mimoid` `5461df6`）により、`System.Directory` と `System.IO.Error` を含む `lang = "haskell"` モジュールは型検査とビルドを通過するようになったが、スタンドアロンネイティブ `EmitKind::Exe` での実行は `NATIVE_ERR_HOST_EFFECT`（`5`）でトラップし、`hs::System::Directory` の直接インポートも `reserved name 'prim'doesFileExist'`（`E03006`）で失敗する。

さらに、[2026-12-19 のビルドギャップ調査](../research/2026-12-19-peg-hs-build-gaps-after-adr0117.md) により、`peg-grammar` の `Peg.Grammar.Import.Files` と `peg-lsp` の `Peg.Lsp` が `Data.ByteString.{readFile,hGetSome,hPut}` を要求していること、および `emet build --target aarch64-apple-darwin --emit exe -o <path>` が生成した実行ファイルに `+x` 権限が付かないことが判明した。

そこで本 ADR では、上流 `tett23/mimoid`（計画 ADR: `tett23/mimoid ADR 0140`）のホストディスパッチ・`ByteString` I/O・`is_lib` 対応と、Emet 側の `hs_std` コンパイル経路・`write_build_output` 実行権限付与・`wasm32-wasip1` ホストインポート契約を一体として定める。

## 調査した事項

### 1. スタンドアロンネイティブ `EmitKind::Exe` のトラップ原因

Emet は `src/compiler/mod.rs:450` の `compile_mcore_bytes_with_mimoid` を経由して `src/compiler/mod.rs:312` で `mimoid::compile_mcore_binary` を直接呼び出しており、`mimoid` の CLI 用 C シム（`languages/common/src/cli.rs:102-203`）を経由しない。
`mimoid-native` の `emit_exe_entry`（`crates/mimoid-native/src/aarch64.rs:4233`、`crates/mimoid-native/src/x86_64.rs:4459`）は `__mimoid_set_host_ctx` を呼び出さないため、`DATA_OFF_HOST_FN` が `0` のまま残り、`rt_does_file_exist` や `rt_path_is_symlink` を実行する箇所（`aarch64.rs:5901,5927,5942`、`x86_64.rs:6104,6145,6160`）で `NATIVE_ERR_HOST_EFFECT = 5`（`crates/mimoid-native/src/lib.rs:978`）を書き込んでトラップする。
`aarch64-apple-darwin` では `asm.brk()` による `SIGTRAP`（wait status `5`）となる。

### 2. `Data.ByteString` I/O 関数の欠落箇所

`tett23/peg-hs`（`671b3a6`）では、`packages/peg-grammar/src/Peg/Grammar/Import/Files.hs:70` が `BS.readFile` を呼び出し、`packages/peg-lsp/src/Peg/Lsp.hs:57,82` が `BS.hGetSome` と `BS.hPut`（および 58、69 行が `BS.null`）を呼び出す。
`tett23/mimoid`（`5461df6`）の `languages/haskell/lib/Data/ByteString.hs` には `readFile`、`hGetSome`、`hPut` が存在しない。

### 3. `hs::System::Directory` が拒否される原因

`src/haskell_import.rs:1273-1293`（`.worktrees/impl-adr-0118` では `1394-1414` 行）は、`mimoid_hs::program::BASE_LIBRARY` から取り出したソース文字列を通常のユーザー入力ファイルとして `compile_program_with_parser_and_options` へ渡している。
`mimoid-hs` の `languages/haskell/src/program.rs:661` はユーザー入力に `is_lib: false` を設定するため、`languages/haskell/lib/System/Directory.hs:9-10` の `prim'doesFileExist` および `prim'pathIsSymbolicLink` が `languages/haskell/src/lower.rs:4137` で `reserved name 'prim'doesFileExist'`（`E03006`）として拒否される。

### 4. `emet build --emit exe` の実行権限欠落

`src/compiler/mod.rs:1162-1191` の `write_build_output` は `EmitKind` を引数に取らず `fs::write(resolved_output, output_bytes)` だけを実行し、呼び出し元（`src/compiler/mod.rs:1037,1056,1112-1118`）も Unix 実行権限を設定しない。
そのため、`tests/adr0117.rs:61-69` ではテスト側で `perms.set_mode(0o755)` と `fs::set_permissions` を行って回避している。

### 5. `wasm32-wasip1` のホストインポートの現状

`mimoid` は到達可能な `System.Directory` 関数に対して `golem_host.rt_does_file_exist` および `golem_host.rt_path_is_symlink` の `FrontendHostEffect` を生成する（`languages/common/src/ir.rs:118-144`、`languages/haskell/src/lower.rs:246,251`）。
`crates/mimoid-wasm/src/wasm.rs:228-238,7509-7520` はこれらをインポートとして出力し（`Wasm32Wasip1` は `opts.host_import_module` を使う `src/lib.rs:366-368`、`Wasm32Wasip2` は `DEFAULT_HOST_IMPORT_MODULE` を使う `src/lib.rs:369`、定義は `crates/mimoid-ir/src/options.rs:9`）、Emet 側は `src/haskell_import.rs:3371-3379` で `host_effects` をマージする。

## 実装すること

1. **上流 `tett23/mimoid ADR 0140` 追従（スタンドアロンネイティブのホストディスパッチ）**: `mimoid` 側で `emit_exe_entry` が `__mimoid_standalone_host_dispatch`（`rt_putstr`、`rt_does_file_exist`、`rt_path_is_symlink`、および追加する `ByteString` I/O 用 4 ホスト演算に対応）を登録したうえで `main` を呼び出すようにし、Emet はその固定 rev へ追従する。Linux AArch64 および Linux x86_64 は直接システムコール（`svc #0` / `syscall`）、Darwin AArch64 は既存ロード済みの `libSystem.B.dylib` から `_write`、`_read`、`_open`、`_close`、`_stat`、`_lstat` を直接インポート（C シム、`malloc`、C スタートアップ不要）、Windows x86_64 は安全な非対応スタブを用いる `tett23/mimoid ADR 0140` の設計に従う。
2. **上流 `tett23/mimoid ADR 0140` 追従（`Data.ByteString` I/O）**: `tett23/mimoid ADR 0140` が追加する 4 つのオンデマンド `FrontendHostEffect`（`rt_file_size`、`rt_read_file_into`、`rt_hget_some_into`、`rt_hput_bytes`）、`System/IO.hs` の `Stdin` コンストラクタと `stdin :: Handle`、および `Data.ByteString.{readFile,hGetSome,hPut}` を取り込み、`Peg.Grammar.Import.Files` と `Peg.Lsp` がコンパイル・実行できるようにする。
3. **`hs_std` コンパイル時の `is_lib: true` 扱い**: `src/haskell_import.rs:1273-1293` の `hs_std_modules` コンパイル経路で、`tett23/mimoid ADR 0140` が公開する `compile_base_library_module_with_parser_and_options` を利用し、`BASE_LIBRARY` 由来のモジュールを `is_lib: true` としてコンパイルする。通常のユーザー入力（`lang = "haskell"` 依存の `.hs` ファイル）は引き続き `compile_program_with_parser_and_options`（`is_lib: false`）を通し、ユーザー定義の `prim'` 名は拒否を維持する。
4. **`EmitKind::Exe` 出力時の実行権限付与**: `src/compiler/mod.rs` の `write_build_output`（1162〜1191 行）に `EmitKind` または実行可能フラグを渡し、Unix 環境でファイルへ書き出すとき（`!write_stdout`）かつ実行形式（`EmitKind::Exe`、または `EmitKind::Auto` でネイティブターゲットを出力した場合）に `0o755` 相当の実行権限を付与する。`--emit obj` / `staticlib` / `sharedlib` / `wasm` / `mcore-ir` および `--output -`（標準出力）では権限を変更しない。
5. **`wasm32-wasip1` ホストインポート契約の明確化**: `wasm32-wasip1` 出力において、組み込みの純粋実行パスでは `golem_host` インポートを含めない（到達不能な I/O 演算は `mimoid` 側で除去済みであること）一方、`rt_does_file_exist`、`rt_path_is_symlink`、および追加の `ByteString` I/O 演算に到達可能な場合は、次の 2 つの契約を明確に分離する。
   - **呼び出し側ホスト供給契約（既定）**: `golem_host` モジュール名（既定値 `DEFAULT_HOST_IMPORT_MODULE`、`crates/mimoid-ir/src/options.rs:9`、`Wasm32Wasip1` は `src/lib.rs:366-368` で `opts.host_import_module` を参照）でホストインポートを出力し、実行側（`wasmtime` ホストや `mimoid` の Wasm32 ハーネス）が `mimoid ADR 0137` / `ADR 0140` の戻り値規約（Wasm32 ハーネスでは `rt_file_size` と `rt_read_file_into` が `-3n` の `UnsupportedOperation`、`rt_hget_some_into` は `fd == 0` で `0n`、`rt_hput_bytes` は `stdout`/`stderr` へ出力して `0n`）に従って提供する。
   - **WASI ファイルシステム非許可の維持**: `tett23/mimoid ADR 0140` は Wasm32 でのホスト OS ファイルシステムアクセスを許可しないため、未実装のまま黙って成功を偽装するスタブは Emet 側に置かない。

## 実装しないこと

- `Data.Text` や `Data.Map.Strict` 等の純粋標準ライブラリシンボル不足の補完（[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md) で扱う）。
- Emet 側に独自の偽 WASI ホストスタブ（常に `False` や `UnsupportedOperation` を返すだけの回避実装）を埋め込むこと。
- ユーザー定義の `lang = "haskell"` モジュールに `prim'` 予約名の使用を許可すること。
- `peg-hs` コアパッケージ群の E2E 統合（[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) で扱う）。

## 型とデータ構造

`src/compiler/mod.rs` の `write_build_output` シグネチャを、出力ファイルへ実行権限を付与すべきか判断できる形へ変更する。

```rust
fn write_build_output(
    resolved_output: &Path,
    write_stdout: bool,
    executable: bool,
    output_bytes: &[u8],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32
```

`executable` は、`cfg.emit == EmitKind::Exe`、または `cfg.emit == EmitKind::Auto && !cfg.target.is_wasm()` のときに `true` とする（`TargetTriple::is_wasm` は `src/compiler/mod.rs:202`）。

## 不変条件

- `I1`: `System.Directory`（`doesFileExist`, `pathIsSymbolicLink`）および `Data.ByteString` I/O（`readFile`, `hGetSome`, `hPut`）に到達可能なスタンドアロンネイティブ `EmitKind::Exe` を実行したとき、`NATIVE_ERR_HOST_EFFECT`（`5`）や `SIGTRAP` で異常終了せず、ホストファイルシステム・ハンドルの実結果または対応する `IOException` を返す。
- `I2`: `hs::System::Directory` を `import` する Emet プログラムは `is_lib: true` 経路でコンパイルされ、`reserved name 'prim'...'`（`E03006`）で失敗しない。一方で、ユーザー提供の `.hs` ファイルが `prim'` 始まりの名前を定義した場合は引き続き `E03006` で拒否される。
- `I3`: Unix 環境で `emet build --target <native> --emit exe -o <path>`（またはネイティブ `--emit auto`）を実行してファイル出力に成功したとき、`<path>` には実行権限ビット（`mode & 0o111 != 0`、具体的には `0o755` 相当）が付与され、`chmod` を介さずに直接実行できる。`--emit wasm` / `obj` / `staticlib` / `sharedlib` / `mcore-ir` では実行権限を付与しない。
- `I4`: `wasm32-wasip1` ビルドでは、I/O 演算に到達しない純粋モジュールは `golem_host` インポートを含まない。`rt_does_file_exist`、`rt_path_is_symlink`、または `ByteString` I/O 演算に到達可能な場合は、`golem_host` 契約（`tett23/mimoid ADR 0137` / `ADR 0140` の戻り値規約、Wasm32 ハーネスでは OS ファイルシステム非許可で `rt_file_size` / `rt_read_file_into` が `-3n`、`rt_hget_some_into` は `fd == 0` で `0n`、`rt_hput_bytes` は `stdout`/`stderr` へ出力して `0n`）を明示的に満たし、黙って成功や誤った値を偽装するフォールバックを持たない。

### 境界入力表

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 存在しないパス・通常ファイル・シンボリックリンクに対する `doesFileExist` / `pathIsSymbolicLink`（ネイティブ `Exe`） | `SIGTRAP` ではなく、それぞれ `False` / `True` または `DoesNotExistError` 等の期待結果を返す | `I1` |
| 存在する通常ファイルと空ファイルに対する `BS.readFile`、`EOF` 時の `BS.hGetSome`、0 バイトの `BS.hPut` | 空バイト列や実内容を正しく読み書きし、トラップしない | `I1` |
| `import hs::System::Directory::{doesFileExist}` のみの Emet プロジェクト | `E03006` を出さずコンパイルを通過する | `I2` |
| ユーザー定義 `lang = "haskell"` モジュールで `prim'custom = 1` を定義 | `is_lib: false` が維持され、`E03006` で拒否される | `I2` |
| Unix 上で `emet build --target aarch64-apple-darwin --emit exe -o out_exe` | `out_exe` に実行権限が付き、そのまま起動できる | `I3` |
| Unix 上で `emet build --target wasm32-wasip1 --emit wasm -o out.wasm` | `out.wasm` に実行権限を付与しない | `I3` |
| `System.Directory` を `import` するが呼び出さない純粋な `wasm32-wasip1` プログラム | `golem_host.rt_does_file_exist` インポートが出力されない | `I4` |

## 受けいれ条件

- `A1`: `tett23/mimoid ADR 0140` の実装済み rev が Emet に固定され、`tests/adr0120.rs` においてスタンドアロンネイティブ `EmitKind::Exe` が `doesFileExist`、`pathIsSymbolicLink`、および `Data.ByteString.{readFile,hGetSome,hPut}` をトラップなしで実行できる。
- `A2`: `tests/adr0120.rs` において、`hs::System::Directory` のコンパイル成功と、ユーザー `.hs` の `prim'` 拒否維持の双方が自動検証される。
- `A3`: `tests/adr0120.rs`（Unix）において、`emet build --emit exe -o <path>` の出力を `chmod` なしで直接起動して終了コード `0` を確認でき、かつ `wasm`/`obj`/`mcore-ir` には `+x` が付かないことを確認できる。
- `A4`: `tests/adr0117.rs` のうち、`System.Directory` のスタンドアロンネイティブ `SIGTRAP` や `hs::System::Directory` の `E03006` を固定していた旧挙動テストを本 ADR の番号・期待結果に更新し、既存回帰テストがすべて通過する。
- `A5`: `wasm32-wasip1` のホストインポート契約（純粋経路のインポートなし、I/O 到達経路の契約）が `docs/specifications.md` に記録されている。

## テスト設計

結合テストは `tests/adr0120.rs` に配置し、各テスト名は `adr0120_i<番号>_...` または `adr0120_a<番号>_...` とする。

- `adr0120_i1_a1_native_exe_directory_and_bytestring_io`: `doesFileExist`、`pathIsSymbolicLink`、`BS.readFile`、`BS.hGetSome`、および `BS.hPut` を含むプロジェクトをネイティブ `EmitKind::Exe` でビルドし、一時ディレクトリ内の通常ファイル・空ファイル・不存在パス・シンボリックリンクに対してトラップなく期待結果を返すことを検証する。
- `adr0120_i2_a2_hs_std_system_directory_uses_is_lib_and_user_prim_rejected`: `hs::System::Directory` の直接インポートが通ること、およびユーザー定義の `prim'foo` が引き続き `E03006` で拒否されることを検証する。
- `adr0120_i3_a3_cli_emit_exe_sets_executable_bit_only_for_exe`: Unix 上で `emet build --emit exe -o <path>` の出力ファイルが実行権限を持ち `chmod` なしで起動できること、および `--emit wasm` / `--emit mcore-ir` の出力に実行権限が付かないことを検証する。
- `adr0120_i4_a5_wasm_host_import_contract_pure_vs_io`: 到達不能な `System.Directory` 参照のみでは `golem_host` インポートが出ないこと、および到達可能な場合は契約どおりのインポート構成になることを検証する。

## トレードオフ

スタンドアロンネイティブ `EmitKind::Exe` にホストディスパッチを内蔵する設計は、Emet 単体のネイティブ実行ファイルでも `System.Directory` や `ByteString` I/O を動かせる利点がある一方、生成バイナリに最小限の OS ファイル・ハンドル呼び出しコードが加わる。
しかし、`mimoid-native` 側で必要なホスト演算を到達可能な場合のみ組み込めば、純粋な実行ファイルへの影響は抑えられる。
また、`wasm32-wasip1` で偽のフォールバックスタブを Emet に持たせない方針は、未提供環境での即時実行性を犠牲にするが、サイレントな誤動作や仕様乖離を防げる。

## 参考文献

- `tett23/emet`: [2026-12-19 のビルドギャップ調査](../research/2026-12-19-peg-hs-build-gaps-after-adr0117.md)、[ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)
- `tett23/emet`（`26bbb76`）: `src/compiler/mod.rs`（312 行、450 行、1037 行、1056 行、1112〜1118 行、1162〜1191 行）、`src/haskell_import.rs`（1273〜1293 行、3371〜3379 行）、`tests/adr0117.rs`（61〜69 行）
- `tett23/mimoid`（`5461df6`）: `crates/mimoid-native/src/{lib.rs:978,aarch64.rs:4233,5901,5927,5942,x86_64.rs:4459,6104,6145,6160}`、`languages/common/src/{cli.rs:102-203,ir.rs:118-144}`、`languages/haskell/src/{program.rs:661,lower.rs:215-256,4137}`、`languages/haskell/lib/{System/Directory.hs:9-10,Data/ByteString.hs}`、`crates/mimoid-wasm/src/wasm.rs:228-238,7509-7520`、`crates/mimoid-ir/src/options.rs:9`、`src/lib.rs:366-369`（上流計画: `tett23/mimoid ADR 0140`）
- `tett23/peg-hs`（`671b3a6`）: `packages/peg-grammar/src/Peg/Grammar/Import/Files.hs:70`、`packages/peg-lsp/src/Peg/Lsp.hs:57-58,69,82`
