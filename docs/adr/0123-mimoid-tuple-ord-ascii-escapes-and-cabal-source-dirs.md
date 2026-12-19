# ADR 0123: mimoid（タプル Eq/Ord と ASCII 制御名エスケープ）追従、.cabal の library ソース範囲制限、および診断帰属の一致判定

Status: accepted-pending

## 文脈

[ADR 0121](0121-mimoid-scanl-overloaded-strings-patterns-and-hs-diag.md) により、Emet（`8b5724f0700aa167b72863e9b7fbe541c43b6657`）の内蔵コンパイラは `tett23/mimoid` `624c92b920c21b3acbce1a47a64f9b80b14337a7` に固定された。
そのうえで [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)（`accepted-pending`）の試作（`.worktrees/impl-adr-0118` の `CombinedHaskellProgram`）を `tett23/peg-hs`（`15de52bed41babfc759814c6434820023634e05a`）へ適用した結果、4 つの障害が判明した。

第一と第二の障害は上流 `mimoid-hs` の不足であり、5 要素タプルの `Ord` インスタンス欠落（`peg-grammar/src/Peg/Grammar/Labels.hs`）と、ASCII 制御名エスケープ `'\DEL'` 未対応（`peg-grammar/src/Peg/Grammar/Assemble.hs`）である。
これら二つは上流提案 `tett23/mimoid ADR 0152` で解消する。

第三と第四の障害は Emet 側の `src/haskell_import.rs` の不具合である。
第三に、`collect_hs_files_recursive` が `.cabal` の存在するパッケージルートをそのまま再帰走査するため、`test/` 配下のテスト用モジュールまで取り込み、許可されていない言語拡張 `NumericUnderscores` で拒否される。
第四に、`attribute_hs_compile_error` の二分探索が `localize(&prefix)` の返したエラー内容を照合せず任意の `Err(_)` を一致とみなすため、別モジュールの `'\DEL'` エラーが `Labels.hs` の `Ord` エラー帰属を覆い隠す。

そこで本 ADR は、`tett23/mimoid ADR 0152` 実装済みコミットへの固定 rev 追従、`.cabal` パッケージルートにおける `library` の `hs-source-dirs` への収集制限、および `attribute_hs_compile_error` における元エラー一致判定の設計を定める。
本 ADR の実装完了後に、[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)（`.worktrees/impl-adr-0118`）の `peg-runtime`、`peg-grammar`、`peg-codegen`、および `peg-lsp` 純粋部の E2E 検証を完了させる。

## 調査した事項

`tett23/emet`（`8b5724f0700aa167b72863e9b7fbe541c43b6657`、提案用 worktree `f5ded73404e75eda44f99a145d4b02607476a6f1`、および `.worktrees/impl-adr-0118`）と `tett23/peg-hs`（`15de52bed41babfc759814c6434820023634e05a`）を確認した結果は次のとおりである。

### 1. 固定 rev の記録箇所

現在、固定 rev `624c92b920c21b3acbce1a47a64f9b80b14337a7` は次のファイルに記録されている。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56` および `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`
- 固定 rev 検証テスト: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`

### 2. `.cabal` パッケージルートにおける `test/` 混入

`src/haskell_import.rs` の 840 行目から 968 行目の `collect_haskell_dep_sources` は、880 行目で `collect_hs_files_recursive(&target, provider, &mut hs_paths)` を呼び出し、その後の 919 行目から 925 行目で `collect_and_validate_cabal_extensions` を呼び出す。
`collect_hs_files_recursive`（1210 行目から 1224 行目）は `.cabal` の構成を参照せず、指定ディレクトリ配下の全 `.hs` ファイルを無条件に収集する。

そのため、`emet.toml` の `path` が `.cabal` を直下に持つパッケージルートを指すと、`test/` 配下のテストファイルまで収集される。
実際、`tett23/peg-hs`（`15de52bed41babfc759814c6434820023634e05a`）の `.cabal` ファイルはライブラリとテストスイートのソースディレクトリを次のように分けている。

- `packages/peg-grammar/peg-grammar.cabal`: 38 行目から 74 行目の `library` スタンザは 73 行目で `hs-source-dirs: src` を指定し、76 行目から 118 行目の `test-suite peg-grammar-test` は 82 行目で `hs-source-dirs: test test/generated` を指定している。
- `packages/peg-codegen/peg-codegen.cabal`: 42 行目から 51 行目の `library` スタンザは 50 行目で `hs-source-dirs: src` を指定し、58 行目から 176 行目の `test-suite peg-codegen-test`（64 行目）と `test-suite fuzz`（154 行目）は `hs-source-dirs: test test/generated` を指定している。

そして、テスト配下の `packages/peg-grammar/test/RecoverLeftRecursion.hs:1`、`packages/peg-codegen/test/Agreement.hs:2`、および `packages/peg-codegen/test/Fuzz.hs:2` はいずれも `{-# LANGUAGE NumericUnderscores #-}` を含んでおり、[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) の `StrictHaskell2010SafeSugar` 検査により `E03006` で拒否される。

なお、既存の `parse_cabal_default_extensions`（1089 行目から 1153 行目）、`strip_cabal_line_comment`（1155 行目から 1160 行目）、および `apply_cabal_field_value`（1162 行目から 1203 行目）はスタンザ見出しを区別せずファイル全体を走査しているため、`hs-source-dirs` を追加する際にはスタンザ境界の識別が必要である。

### 3. `attribute_hs_compile_error` の誤帰属

`src/haskell_import.rs` の 313 行目から 394 行目の `attribute_hs_compile_error`（`.worktrees/impl-adr-0118` でも同一行番号）は、パス接頭辞とモジュール名で帰属できないエラーに対し、357 行目以降の `dep_topo_order` と二分探索（DAG の場合）または閉包走査（循環がある場合）を使う。
しかし、367 行目から 375 行目の二分探索は `is_spurious_unknown_module`（265 行目から 267 行目）だけを除外し、372 行目から 374 行目で `Err(_) => { hi = mid; }` としている。

同様に、循環時の 385 行目から 389 行目の `else` 分岐でも、`is_spurious_unknown_module` でない任意の `Err(sub_err)` が即座に帰属先として返される。
さらに、377 行目から 379 行目は二分探索ループ終了後に実際に一致するエラーを観測したかどうかを確認せず `lo < order.len()` だけで `modules[order[lo]].rel_path` を返している。

この結果、`peg-hs` の `peg-grammar` を試作コンパイルした際、`packages/peg-grammar/src/Peg/Grammar/Labels.hs:327,514-518` の `no instance for 'Ord (Text, [(Int, Int)], Mode, CharSet, Text)'` と `packages/peg-grammar/src/Peg/Grammar/Assemble.hs:158` の `invalid Haskell escape sequence '\D'` が共存すると、二分探索が別エラーを理由に `hi = mid` へ狭まり、誤ったモジュールへエラーが帰属される。

### 4. `peg-hs` 側の残りの上流依存

`tett23/peg-hs` の 2 つのコンパイルエラー（`Labels.hs:327,514-518` の 5 要素タプル `Ord` と `Assemble.hs:158` の `'\DEL'`）は、`tett23/mimoid ADR 0152` の対象として整理済みである。

## 実装すること

### 1. `tett23/mimoid ADR 0152` 実装コミットへの追従

`tett23/mimoid ADR 0152` が実装およびマージされたコミット SHA を `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存の固定 rev 検証テスト 8 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`）を更新する。

### 2. `.cabal` の `library` `hs-source-dirs` による `.hs` 収集制限

`collect_haskell_dep_sources`（`src/haskell_import.rs:840-968`）において、ディレクトリ対象（`!is_single_hs_file`）の `.hs` ファイル収集より先に `.cabal` ファイルを探索し、`default-extensions` と同時に無名メイン `library` スタンザの `hs-source-dirs` を読み取る。
探索で見つかった `.cabal` ファイルの親ディレクトリが正規化後の `target` と一致し、かつ無名メイン `library` スタンザが存在する場合に限り、`hs-source-dirs` で指定されたディレクトリ（省略時は `.`）の配下だけを収集対象とする。

この制限は `provider` によるファイルシステム走査だけでなく、`overlay` 内の仮想 `.hs` ファイル収集（881 行目から 888 行目、および 897 行目から 904 行目）にも同じように適用する。
`hs-source-dirs` に絶対パス、`\`、`NUL` 文字、または `..` によるパッケージルート外への脱出が含まれる場合は、`E03006` で拒否する。

一方、次のケースでは既存の収集範囲を維持する。

- `.cabal` ファイルが探索範囲に存在しない場合は、従来どおり `target` 配下を再帰走査する。
- `.cabal` ファイルが `target` の親ディレクトリにあり、`target` がパッケージ内のサブディレクトリ（例: `../peg-hs/packages/peg-grammar/src`）を指している場合は、`target` 配下のみを走査する。
- `.cabal` ファイルが `target` 直下にあっても無名メイン `library` スタンザが存在しない場合（実行可能専用パッケージなど）は、従来どおり `target` 配下を再帰走査する。
- 単一の `.hs` ファイルが指定された場合（`is_single_hs_file == true`）は、その 1 ファイルのみを収集し、`.cabal` の拡張検証は継続する。

なお、[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) の `I2` を弱めないため、`default-extensions` と `default-language` の検証範囲（ファイル全体を走査して非許可拡張を拒否する振る舞い）は変更しない。

### 3. `attribute_hs_compile_error` における元エラー一致判定

`src/haskell_import.rs:313-394` の `attribute_hs_compile_error` に、部分集合コンパイルのエラー `sub_err` が元エラー `error_msg` と同一の診断であるかを判定する `matches_original_error(sub_err: &str, orig_err: &str) -> bool` を追加する。
二分探索（358 行目から 379 行目）では、`localize(&prefix)` の戻り値を次のように扱う。

- `Ok(())` の場合は `lo = mid + 1` とする。
- `Err(sub_err)` が `matches_original_error(&sub_err, error_msg)` を満たす場合は `matched = Some(mid)` を記録して `hi = mid` とする。
- `Err(sub_err)` が `is_spurious_unknown_module` であるか、元エラーと一致しない別エラーである場合は、`lo = mid + 1` とする。

二分探索が `matched == Some(idx)` を得た場合は `modules[order[idx]].rel_path` を返す。
一方、先行する別エラーが二分探索中の部分集合を塞いだ場合など `matched == None` で終了した場合は、循環時の `else` 分岐と同じく各モジュールの `module_import_closure` に対して `matches_original_error` を満たす最小のモジュールを探し、それでも一致しない場合だけ従来のフォールバック `first.rel_path` を返す。
循環時の `else` 分岐（380 行目から 391 行目）でも、`!is_spurious_unknown_module` だけの判定を `matches_original_error(&sub_err, error_msg)` へ置き換える。

### 4. [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 完了への接続

本 ADR の実装をマージした後、`.worktrees/impl-adr-0118` の `CombinedHaskellProgram` 実装を新しい `mimoid` 固定 rev と本 ADR の修正上へ統合し、`peg-runtime`、`peg-grammar`、`peg-codegen`、および `peg-lsp` 純粋部のネイティブと `wasm32-wasip1` での E2E 検証を完了する。

## 実装しないこと

- `peg-hs` ソースコード側での回避修正（`test/` の削除、`NumericUnderscores` の除去、5 要素タプルの分解、または `'\DEL'` の数値エスケープ置換）は行わない。
- `.cabal` の `common` スタンザに対する `import:` 展開による `hs-source-dirs` 継承、`if ...` 条件分岐評価、および名前付きサブライブラリ（`library <name>`）の収集は本 ADR の範囲外とする。
- `.cabal` の `exposed-modules` や `other-modules` に基づくファイル単位フィルタリングは行わない。
- `default-extensions` および `default-language` の検証対象を `library` スタンザのみに狭める変更は行わない（[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) `I2` を維持する）。
- `mimoid-hs` の `compile_program_with_parser_and_options` の公開シグネチャ変更は行わない。

## アルゴリズム

### `.cabal` パースと `hs-source-dirs` 抽出

`parse_cabal_config` は `cabal_text` を行単位に走査し、`strip_cabal_line_comment` で `--` 以降を取り除いたうえで先頭空白バイト数を `indent` とする。
`indent == 0` の非空行のうち、行全体が `library`（大文字小文字を区別しない、後続の名前なし）である行で `in_main_library = true` とし、その他の `indent == 0` の非空行（`common`、`executable`、`test-suite`、`benchmark`、`foreign-library`、`source-repository`、名前付き `library <name>`、およびトップレベルフィールド）で `in_main_library = false` とする。
`in_main_library == true` の範囲で `hs-source-dirs:` フィールド（およびそのインデントが深い継続行）に出会った場合、カンマと ASCII 空白で分割したトークンを `library_source_dirs` へ追加する。
`default-extensions:` と `default-language:` は従来どおり `in_main_library` に関わらずファイル全体から収集して検証する。

`library_source_dirs` の各トークンは `\` と `NUL` を含まず、`/` で始まらず、`..` セグメントでパッケージルート外へ出ないことを検証する。
`hs-source-dirs` が指定されなかった無名メイン `library` スタンザは `vec!["."]` として扱い、指定されたディレクトリごとに `collect_hs_files_recursive` と `overlay` フィルタを適用して結果をソートおよび重複除去する。

### 元エラー一致判定

なお、モジュール固有の `<path>:` 接頭辞を持つ元エラーは、二分探索より手前の `match_source_path_prefix`（`src/haskell_import.rs:325-327`）で既に帰属済みである。
`matches_original_error(sub_err: &str, orig_err: &str) -> bool` は、残るエラーについて両方の文字列を `normalize_error_signature` で正規化して比較する。
正規化では、先頭と末尾の空白を除き、先頭に `error[E03006]: ` のような診断接頭辞がある場合は除去せず保持し、`with_source_path` が付与したファイルパス接頭辞（`<path>:` または `<path>:<line>:` または `<path>:<line>:<col>:`）だけが存在する場合に除去して比較する。
空文字列への退化を防ぐため、正規化後が空になった場合は元の `trim()` 文字列を用いる。

## 型とデータ構造

`src/haskell_import.rs` の `.cabal` 解析結果を表す内部構造体を次の形にする。

```rust
struct CabalConfig {
    default_extensions: Vec<String>,
    /// `.cabal` に無名メイン `library` スタンザが存在する場合のみ `Some`。
    /// 要素はパッケージルートからの相対パス（`hs-source-dirs` 省略時は `["."]`）。
    library_source_dirs: Option<Vec<String>>,
}
```

`HaskellDepSources` および `attribute_hs_compile_error` の公開シグネチャは変更しない。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存の固定 rev 検証テスト 8 ファイルと `tests/adr0123.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0152` 実装済み rev）を指す。
- I2: `emet.toml` の `path` が無名メイン `library` スタンザを持つ `.cabal` パッケージルートを指す場合、`collect_haskell_dep_sources`（`provider` と `overlay` の双方）はその `hs-source-dirs`（省略時は `.`）配下の `.hs` ファイルだけを収集し、`test-suite` 等の別スタンザ配下の `.hs` ファイルを含めない。
- I3: `.cabal` が存在しない場合、`.cabal` が親ディレクトリにあり `target` がサブディレクトリである場合、または `.cabal` に無名メイン `library` スタンザが存在しない場合、`collect_haskell_dep_sources` は従来どおり `target` 配下の `.hs` ファイルを再帰収集する。
- I4: `library` スタンザの `hs-source-dirs` に絶対パス、`\`、`NUL`、または `..` によるパッケージルート脱出が含まれる場合、`collect_haskell_dep_sources` は診断コード `E03006` で拒否する。
- I5: `attribute_hs_compile_error` は、DAG 時の二分探索および循環時の閉包走査のいずれにおいても、`matches_original_error(sub_err, error_msg)` を満たすエラーを返したモジュールだけを帰属先とし、別エラーを返したモジュールを誤って帰属しない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `path = "pkg"`、`pkg/pkg.cabal` に `library { hs-source-dirs: src }` と `test-suite t { hs-source-dirs: test }` があり `test/T.hs` が `NumericUnderscores` を含む | `src/` のみ収集し、`test/T.hs` による `E03006` は発生しない | I2 |
| `overlay` に `pkg/src/Lib.hs` と `pkg/test/T.hs` があり、`pkg/pkg.cabal` の `library` が `hs-source-dirs: src` | `pkg/src/Lib.hs` のみ収集される | I2 |
| `pkg/pkg.cabal` に無名 `library` スタンザがあり `hs-source-dirs` を省略 | パッケージルート `.` 配下を収集する | I2 |
| `pkg/pkg.cabal` に `library` が無く `executable` のみ | `pkg` 配下を再帰収集する | I3 |
| `path = "pkg/src"`、`pkg/pkg.cabal` が親ディレクトリに存在 | `pkg/src` 配下のみを収集する | I3 |
| `path = "hs"`（`.cabal` なし） | `hs` 配下を再帰収集する | I3 |
| `library` の `hs-source-dirs: ../outside` または `/abs/src` | 診断 `E03006` で拒否される | I4 |
| `order = [A, B, C]`、`error_msg = "no instance for 'Ord ...'"`、部分集合 `[A]` と `[A, B]` が `"invalid Haskell escape sequence '\\D'"`、`C` のインポート閉包 `[C]` だけが `error_msg` を返す | 二分探索で一致なしのため閉包走査へ進み、`C` に帰属する | I5 |
| `order = [A, B, C]`、全部分集合が `error_msg` と異なるエラーのみ返す | 誤ったモジュールへ帰属せず、フォールバックの `A`（先頭要素）へ戻る | I5 |
| 循環グラフ `[A, B]`、`error_msg = "err B"`、`A` の閉包は `"err A"`、`B` の閉包は `"err B"` | `B` に帰属する | I5 |

## 受けいれ条件

- A1: `cargo test --locked --all-targets`（`tests/adr0123.rs` および更新済み固定 rev 検証テスト 8 ファイルを含む）が通過する。
- A2: `tett23/peg-hs` の `peg-grammar` および `peg-codegen` のパッケージルートを模擬した構成（`library` の `hs-source-dirs: src` と `NumericUnderscores` を含む `test/`）で `collect_haskell_dep_sources` が `src/` のみを取り込む。
- A3: `peg-hs` の `Labels.hs:327,514-518` 相当の 5 要素タプル `Ord` と `Assemble.hs:158` 相当の `'\DEL'` を含む Haskell 依存が、Emet 経由でネイティブと `wasm32-wasip1` の双方でコンパイルおよび実行でき、結果が一致する。
- A4: 既存の `tests/adr0121.rs` の全テストが引き続き通過し、`attribute_hs_compile_error` の既存契約を壊さない。

## テスト設計

- `tests/adr0123.rs` を追加し、次のテストを実装する。
  - `adr0123_i1_a1_mimoid_rev_pinned`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存 8 テストファイルが `tett23/mimoid ADR 0152` 実装済み rev で一致することを検証する。
  - `adr0123_i2_cabal_library_source_dirs_excludes_test_suite`: `library` の `hs-source-dirs: src` と `NumericUnderscores` を含む `test-suite` の `hs-source-dirs: test test/generated` を持つパッケージルートを、`provider` と `overlay` の双方で検証する。
  - `adr0123_i2_cabal_library_default_source_dir`: `hs-source-dirs` 省略時の `.` 扱いを検証する。
  - `adr0123_i3_cabal_fallback_without_library_or_subdir_or_no_cabal`: `.cabal` なし、サブディレクトリ指定、および `library` スタンザ不在時の再帰走査維持を検証する。
  - `adr0123_i4_cabal_invalid_source_dirs_rejected`: `../outside` と `/abs/src` の `E03006` 拒否を検証する。
  - `adr0123_i5_attribute_error_matches_original_signature`: 二分探索中の別エラー混入、閉包走査フォールバック、全不一致フォールバック、および循環時の別エラー除外を検証する。
  - `adr0123_a3_tuple_5_ord_and_del_escape_native_and_wasi`: 5 要素タプルの `Set` 操作と `'\DEL'` 文字リテラル判定をネイティブと `wasm32-wasip1` で実行し、出力一致を検証する。
- 既存の `tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、および `tests/adr0121.rs` の固定 rev 定数を更新する。

## トレードオフ

`.cabal` の `library` だけでなく `default-extensions` もスタンザ単位に分離する案もあるが、`default-extensions` の走査範囲変更は [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) の `I2` を弱めるため見送った。
本 ADR は `hs-source-dirs` のみ無名メイン `library` スタンザへ限定することで、既存契約を保ったまま `test/` 混入を防ぐ。

`attribute_hs_compile_error` の二分探索で別エラー時に常時線形走査へ落とす案もあるが、正常に一致エラーを再現できる大多数のケースで `O(log N)` の絞り込みを失う。
一致エラーを観測しなかった場合のみ閉包走査へ切り替える案は、通常ケースの計算量を維持しつつ別エラーによる誤帰属を解消できる。

## 参考文献

- [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)
- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0121](0121-mimoid-scanl-overloaded-strings-patterns-and-hs-diag.md)
- `tett23/mimoid ADR 0152`（4 要素以上タプルの `Eq` と `Ord` インスタンスおよび ASCII 制御名エスケープの追加）
- `tett23/emet` `8b5724f0700aa167b72863e9b7fbe541c43b6657`: `src/haskell_import.rs:265-267,313-394,840-968,1002-1224`、`Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:121`、`README.ja.md:126`、`docs/specifications.md:431`、`tests/adr0121.rs:10,360-408`
- `tett23/peg-hs` `15de52bed41babfc759814c6434820023634e05a`: `packages/peg-grammar/peg-grammar.cabal:38-82`、`packages/peg-codegen/peg-codegen.cabal:42-64,154`、`packages/peg-grammar/src/Peg/Grammar/Labels.hs:327,514-518`、`packages/peg-grammar/src/Peg/Grammar/Assemble.hs:158`、`packages/peg-grammar/test/RecoverLeftRecursion.hs:1`、`packages/peg-codegen/test/Agreement.hs:2`、`packages/peg-codegen/test/Fuzz.hs:2`
