# ADR 0121: mimoid（scanl と OverloadedStrings 文字列パターン）への追従および Haskell 診断帰属の修正

Status: accepted-pending

## 文脈

[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md) および [ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) により、Emet（`3e2a9b3`）の内蔵コンパイラは `tett23/mimoid` `9c65bcd342948c16261ede07be403573c7662865` に固定された。
そのうえで [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)（`accepted-pending`）の試作（`.worktrees/impl-adr-0118` の `CombinedHaskellProgram`）を `tett23/peg-hs`（`671b3a6`）に適用した結果、`peg-runtime` および `peg-lsp` 純粋部（`Peg.Lsp.Json`、`Peg.Lsp.JsonParser`）はネイティブと `wasm32-wasip1` で一致した。

しかし、`peg-grammar` 以降のコンパイルには上流 `mimoid-hs` の二つの不足が残っていた。
第一は `Prelude.scanl` の欠落であり、第二は `OverloadedStrings` 有効時の文字列リテラルパターン未対応である。
この二つの不足は上流提案 `tett23/mimoid ADR 0142` で解消する。

あわせて、試作実行中に Emet 側の `src/haskell_import.rs` にも構造的な問題が見つかった。
複数モジュールのコンパイル時に、エラーが常に先頭ファイル（`combined.modules[0]` または `first_file`）へ帰属される点と、ファイル配列を回しながら全体を再コンパイルする `O(N^2)` のリトライ構造である。

そこで本 ADR では、`tett23/mimoid ADR 0142` 実装済みコミットへの固定 rev 追従と、`src/haskell_import.rs` の診断モジュール帰属および `O(N^2)` ローテーション構造の修正方針を定める。
本 ADR がマージされた時点で、`root ADR 0118`（`accepted-pending`、試作は `.worktrees/impl-adr-0118`）の `peg-runtime`、`peg-grammar`、`peg-codegen`、および `peg-lsp` 純粋部にわたる E2E 検証を完了できる状態になる。

## 調査した事項

### 1. mimoid 追従が必要な箇所と現状の固定 rev

Emet（`3e2a9b3ae516f89c6f2f880f45481b9615112c88`）では、`mimoid` と `mimoid-hs` の固定 rev `9c65bcd342948c16261ede07be403573c7662865` が次のファイルに記録されている。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56` および `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`
- 固定 rev 検証テスト: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`

`peg-hs`（`671b3a6e13bb5f19a1448b9944cf271add9ded14`）では、試作の実行により次の点が確認済みである。

- `peg-runtime` と `peg-lsp` 純粋部（`Peg.Lsp.Json`、`Peg.Lsp.JsonParser`）はネイティブと `wasm32-wasip1` でコンパイルおよび実行の結果が一致した。
- `Json`、`JsonParser`、`Rpc` の組み合わせは `emet check` を通過した。
- `peg-grammar`、`peg-codegen`、および `peg-lsp` の範囲では、未実装の外部モジュール不足および明示インポート不足は確認されなかった。
- `peg-grammar` のコンパイルを止めているのは、`packages/peg-grammar/src/` 配下での `Prelude.scanl` 未定義（`Peg/Grammar.hs:386`、`Peg/Grammar/Check.hs:204`、`Peg/Grammar/Import.hs:159`、`Peg/Grammar/Incremental.hs:159`、`Peg/Grammar/Interpret.hs:429`）と、`OverloadedStrings` 文字列リテラルパターン未対応（`Peg/Grammar/Assemble.hs:74,201,244-266,281,299,302,306,314,316,371,378,384,389,395,416`）の 2 点だけである。

### 2. src/haskell_import.rs の診断帰属と O(N^2) ローテーション

`emet` `3e2a9b3` の `src/haskell_import.rs:1152-1193` では、各依存の複数ファイルを `compile_program_with_parser_and_options(&files, &opts, &parser)` に渡している。
最初の呼び出しが失敗すると、`Span::new(first_file, 1, 1, ByteRange::new(0, 0))`（`:1156`）で常に先頭ファイルへエラーを帰属させる。
さらに、最初の呼び出しが成功して `files.len() > 1` のときは、`:1167-1192` のループで `files[idx]` を先頭に回転させた長さ `N` の配列を作り直し、`compile_program_with_parser_and_options` を追加で `N - 1` 回呼び出すため、総計算量が `O(N^2)` に膨らむ。

`.worktrees/impl-adr-0118` の `src/haskell_import.rs:1247-1301` でも同じ構造が `CombinedHaskellProgram` 全体に対して広がっている。
`:1254-1262` は初回失敗を `first_file = combined.modules[0].2` に帰属させ、`:1277-1301` は全依存を束ねた `files`（モジュール数 `N` がさらに大きい）に対して `N - 1` 回の回転再コンパイルを行う。
そのため、エラーがどのファイルで起きても先頭ファイルの位置として報告され、成功時も依存モジュールが増えるほどコンパイル時間が二乗で増加する。

### 3. mimoid-hs が返すエラー形式とエントリ情報

`tett23/mimoid`（`52e0b17`）の `languages/haskell/src/program.rs:716-725`（`load_sources`）は、サブセット検証、構文解析、予約語検査、および deriving 展開のエラーを `with_source_path(&src.path, &e)` で `<path>: <err>` または `<path>:<line>...` に整形する。
一方、`program.rs:806-812`（`analyze_loaded`）は、非 `is_lib` モジュールの `infer_module` エラーにモジュール名やパスを付与しない。
また、`program.rs:820` と `:1063-1068` は `files[0]`（`is_entry: i == 0`）だけの `HaskellInterface` を返す。

## 実装すること

### 1. `tett23/mimoid ADR 0142` 実装コミットへの追従

`tett23/mimoid ADR 0142` が実装およびマージされたコミット SHA を Emet の `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に `README.md`、`README.ja.md`、および `docs/specifications.md` の `mimoid` 固定 rev 記述と、既存の固定 rev 検証テスト（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`）を更新する。

### 2. src/haskell_import.rs の診断モジュール帰属の修正

`src/haskell_import.rs` にエラーメッセージから実際の失敗ファイルを特定するヘルパー `attribute_hs_compile_error` を追加する。
このヘルパーは次の優先順で帰属先 `rel_path` を決定し、`combined.modules[0]`（または `first_file`）への一律帰属を廃止する。

1. `with_source_path` 形式のプレフィックス（`load_sources` が返す `<path>:` または `<path>:<line>:`）が `modules` のいずれかの `path` に一致する場合、そのモジュールの `rel_path` を返す。
2. `import cycle through module '<name>'` または `unknown module '<name>'` のようにメッセージにモジュール名が含まれ、かつ `modules` 側の定義名やインポート元が一意に特定できる場合、そのモジュールの `rel_path` を返す。
3. 上記で特定できない `infer_module` 等のエラーは、失敗時に限り、依存順を保ったモジュール単位または二分探索の最小集合再検査で失敗モジュールを絞り込み、最初に失敗した実モジュールの `rel_path` を返す。
4. いずれでも特定できない場合のみフォールバックとして `first_file` を返す。

### 3. O(N^2) ファイル回転リトライの解消方針

`src/haskell_import.rs` の回転ループ（`3e2a9b3` の `:1167-1192`、`.worktrees/impl-adr-0118` の `:1277-1301`）について、Emet 側で不要な全体回転を除去する。
具体的には、`compile_program_with_parser_and_options` が `files[0]` の `interface` しか返さない制約の下でも、各モジュールが推移的に参照するインポート閉包（`imports_of` で辿れる依存集合）だけを切り出して `interface` を取得することで、無関係なモジュールまで再コンパイルする `O(N^2)` の挙動を防ぐ。
なお、単一回の `analyze_loaded` から全モジュールの `HaskellInterface` を返す上流 API 拡張は本 ADR には含めず、必要に応じて別 ADR で扱う。

### 4. [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の完了条件との接続

本 ADR のマージ後、`root ADR 0118`（`accepted-pending`、試作は `.worktrees/impl-adr-0118`）の実装を本 ADR の診断帰属修正および新 `mimoid` 固定 rev 上へ統合し、`peg-runtime`、`peg-grammar`、`peg-codegen`、および `peg-lsp` 純粋部の E2E 検証を完了させる。

## 実装しないこと

- `peg-hs` ソースコード側での回避修正（`scanl` の自前定義や `OverloadedStrings` パターンの書き換え）は行わない。
- Emet 側での `Prelude.scanl` ラッパー生成や文字列リテラルパターンの AST 書き換えは行わない（上流 `tett23/mimoid ADR 0142` で解決する）。
- `mimoid-hs` の `compile_program_with_parser_and_options` の公開シグネチャ変更は行わない。
- `peg-lsp` の I/O 部（`Peg.Lsp` 本体の通信ループ）および `peg-cli` 等の `ADR 0118` 対象外パッケージの統合は行わない。

## 型とデータ構造

`src/haskell_import.rs` に追加するヘルパーのシグネチャを示す。

```rust
struct HsModuleInput<'a> {
    dep_name: &'a str,
    path: PathBuf,
    rel_path: &'a str,
    module_name: String,
    source: String,
}

fn attribute_hs_compile_error<'a>(
    modules: &[HsModuleInput<'a>],
    error_msg: &str,
    localize: impl Fn(&[HsModuleInput<'a>]) -> Result<(), String>,
) -> (&'a str, String)
```

`localize` はエラー特定時のみ呼び出されるクロージャであり、通常パス（コンパイル成功時）では一度も実行されない。
また、`interface` 収集時に各モジュールから推移的インポート閉包を切り出す関数は次の形とする。

```rust
fn module_import_closure<'a>(
    modules: &'a [HsModuleInput<'a>],
    entry_idx: usize,
) -> Vec<usize>
```

## 不変条件

- `I1`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、および既存の固定 rev 検証テストがすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0142` 実装済み rev）を指す。
- `I2`: `lang = "haskell"` 依存から `Prelude.scanl`、`scanl1`、`scanr`、および `scanr1` を呼び出すモジュールがコンパイルでき、ネイティブと `wasm32-wasip1` の実行結果が一致する。
- `I3`: `OverloadedStrings` を有効にした `lang = "haskell"` 依存が、`Data.Text.Text`、`Data.ByteString.ByteString`、および `String` に対する文字列リテラルパターン（関数 LHS、`case`、リスト内包表記生成器）をコンパイルでき、ネイティブと `wasm32-wasip1` の実行結果が一致する。
- `I4`: 複数ファイルの Haskell 依存で 2 番目以降のファイル（`idx >= 1`）に `load_sources` エラーまたは型エラーがある場合、`Diagnostic.span` のファイル名は `modules[0].rel_path` ではなく実際の失敗ファイルの `rel_path` を指す。
- `I5`: 複数モジュールの `interface` 収集では、互いに依存しないモジュール群の `module_import_closure` が他の独立モジュールを含まず、全モジュール組の `O(N^2)` 再コンパイルを起こさない。
- `I6`: 診断メッセージがどのモジュールとも一致しない場合でも、エラーはパニックせず `E03006` として `modules[0].rel_path` へフォールバックして報告される。

### 境界入力表

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`, `Cargo.lock`, `fuzz/Cargo.lock`, 固定 rev テスト群 | すべての `mimoid` / `mimoid-hs` rev が単一のコミット SHA で一致する | `I1` |
| `scanl (+) 0 []` / `scanl (+) 0 [1,2,3]` / `take 4 (scanl (+) 0 [1..])` | `[0]` / `[0,1,3,6]` / `[0,1,3,6]` を返し、ネイティブと Wasm で一致する | `I2` |
| `OverloadedStrings` 有効の `Text` パターン `""` と `"nomemo"`（`case` およびリスト内包表記生成器） | 一致する分岐と要素だけが選ばれ、ネイティブと Wasm で一致する | `I3` |
| 3 モジュール `[A, B, C]` で `C` に構文エラーまたは `with_source_path` 付きエラー | `Diagnostic.span` のファイル名が `C.hs` を指す | `I4` |
| 3 モジュール `[A, B, C]` で `B` に `infer_module` の型エラー（パスなしメッセージ） | `attribute_hs_compile_error` の再検査で `B.hs` を指す | `I4` |
| 互いに独立な `N` モジュール `[M0..M_{N-1}]` | 各 `module_import_closure(i)` の要素数が `1` になる | `I5` |
| 空の `modules` またはパスもモジュール名も一致しないエラー | パニックせず、空でない場合は `modules[0].rel_path` と `E03006` で報告する | `I6` |

## 受けいれ条件

- `A1`: `tett23/mimoid ADR 0142` の実装済み rev が `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、ドキュメント、および既存固定 rev テストに反映されている。
- `A2`: `tests/adr0121.rs` がすべて通過し、`I1` から `I6` を自動検証できる。
- `A3`: 既存の `tests/adr0103.rs`、`tests/adr0110.rs`、`tests/adr0111.rs`、`tests/adr0112.rs`、`tests/adr0115.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、および `tests/adr0120.rs` が回帰なく通過する。
- `A4`: `README.md`、`README.ja.md`、および `docs/specifications.md` の `mimoid` 固定 rev 記述と診断帰属仕様が最新化されている。
- `A5`: 本 ADR マージ後、`root ADR 0118` の実装作業において `peg-runtime`、`peg-grammar`、`peg-codegen`、および `peg-lsp` 純粋部の E2E 検証に着手できる状態になっている。

## テスト設計

結合テストは `tests/adr0121.rs` に配置し、各テスト名は `adr0121_i<番号>_...` または `adr0121_a<番号>_...` とする。

- `adr0121_i1_a1_mimoid_rev_consistency`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、および既存の固定 rev テスト群が同一の `tett23/mimoid` rev を指すことを検証する。
- `adr0121_i2_prelude_scanl_parity`: `Prelude.scanl`、`scanl1`、`scanr`、および `scanr1` を含む `lang = "haskell"` 依存を境界入力（空リスト、有限リスト、無限リストの `take 4`）で実行し、ネイティブと `wasm32-wasip1` の結果一致を検証する。
- `adr0121_i3_overloaded_strings_patterns_parity`: `OverloadedStrings` 有効下で `Text`、`ByteString`、および `String` に対する文字列リテラルパターン（関数 LHS、`case`、リスト内包表記生成器）を境界入力で実行し、ネイティブと `wasm32-wasip1` の結果一致を検証する。
- `adr0121_i4_i6_error_attribution_reports_real_module`: 複数モジュールのうち 2 番目以降に `load_sources` エラーおよび `infer_module` 型エラーを入れたとき、`Diagnostic.span` が実際の失敗ファイルを指すこと、および未一致時に `modules[0]` へ安全にフォールバックすることを検証する。
- `adr0121_i5_import_closure_avoids_full_rotation`: 独立した複数モジュールに対して `module_import_closure` が他の独立モジュールを含まないこと（要素数 `1`）と、依存鎖がある場合は推移的依存だけを含むことを検証する。

## トレードオフ

上流 `mimoid-hs` の `compile_program_with_parser_and_options` を変更して一回の解析で全モジュールの `HaskellInterface` とエラー位置を返す案は根本解決に近いが、上流 API 変更の範囲が広がり、`tett23/mimoid ADR 0142` の審査とマージを重くする。
そのため本 ADR では、`tett23/mimoid ADR 0142` を最小スコープ（`Prelude.scanl` 系と `OverloadedStrings` 文字列リテラルパターン）に保ち、Emet 側で `with_source_path` 照合、エラー時限定の最小集合再検査、および `module_import_closure` による不要な再コンパイル削減を行う。

一方で、単一依存が巨大な強連結依存グラフを持つケースでは `module_import_closure` でも閉包サイズが `N` に近づく残余リスクがある。
その場合は、後続の ADR で `mimoid-hs` 側に複数エントリの `HaskellInterface` 返却 API を設ける。

## 参考文献

- `tett23/emet`（`3e2a9b3ae516f89c6f2f880f45481b9615112c88` および `.worktrees/impl-adr-0118`）: `src/haskell_import.rs:1152-1193`（`3e2a9b3`）、`src/haskell_import.rs:1247-1301`（`.worktrees/impl-adr-0118`）、`Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`、`tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`
- `tett23/emet` 関連 ADR: [ADR 0103](0103-import-haskell-modules-via-mimoid.md)、[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)、[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)、[ADR 0116](0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)、[ADR 0119](0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0120](0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)
- `tett23/mimoid`（`52e0b17f371534a9ffc880d1f5999e961c36bc33`）: `languages/haskell/src/program.rs:716-725,806-812,820,1063-1068`、`languages/common/src/cli.rs:395-402`（上流提案: `tett23/mimoid ADR 0142`）
- `tett23/peg-hs`（`671b3a6e13bb5f19a1448b9944cf271add9ded14`）: `packages/peg-grammar/src/Peg/Grammar.hs:386`、`Peg/Grammar/Check.hs:204`、`Peg/Grammar/Import.hs:159`、`Peg/Grammar/Incremental.hs:159`、`Peg/Grammar/Interpret.hs:429`、`Peg/Grammar/Assemble.hs:2,74,201,244-266,281,299,302,306,314,316,371,378,384,389,395,416`
