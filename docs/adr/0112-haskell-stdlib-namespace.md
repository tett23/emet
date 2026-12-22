# ADR 0112: Haskell 標準ライブラリ専用名前空間 hs:: の導入

Status: superseded [{"part":"実装すること 4","by":["docs/adr/0153-keep-haskell-types-distinct.md"],"kind":"replace","note":"境界の型への対応を根拠に型を共有する点をやめ、同じ Haskell の型を全て同じ型とする"}]

## 文脈

[ADR 0103](0103-import-haskell-modules-via-mimoid.md) により、Emet は `emet.toml` の `[dependencies]` に `lang = "haskell"` を宣言した外部 Haskell モジュールを `<dep_name>::...` として直接インポートできるようになった。
しかし、`mimoid-hs` が標準で内蔵している `BASE_LIBRARY` モジュール群（`Prelude`、`Data.List`、`Data.Map.Strict`、`Data.Set`、`Data.ByteString`、`Data.Text` 等）を、ローカルの `.hs` 依存パッケージを作らずに Emet から直接インポートする手段はまだ存在しない。

また、Emet の標準ライブラリ `std::...` にも `std::Text` や `std::ByteString` などの同名型が存在する。
そのため、Emet の型注釈や相互運用コードで Haskell 側の型を明確に区別して指定し、かつ `lang = "haskell"` の外部依存とも型を共有できる専用名前空間 `hs::...` を導入する必要がある。

## 調査した事項

[src/module.rs](../../src/module.rs#L39-L48) の `PackageOrigin` 列挙型は `Current`、`Std`、`Host`、`Dependency(String)` の 4 バリアントのみを持ち、Haskell 標準ライブラリを表すバリアントを持たない。
同様に、`ModuleId::resolve_import_with_host`（[src/module.rs](../../src/module.rs#L115-L153)）、`ProjectLoader::resolve_module_path`（[src/module.rs](../../src/module.rs#L1592-L1674)）、および [src/compiler/mod.rs](../../src/compiler/mod.rs#L1665-L1696) は先頭セグメント `"std"` を `PackageOrigin::Std` に解決する一方で、`"hs"` に対する解決分岐を持たない。

[src/manifest.rs](../../src/manifest.rs#L24) の `RESERVED_PACKAGE_NAMES` には `"std"`、`"package"`、`"self"`、`"super"`、`"crate"` の 5 語が登録されているが、`"hs"` は含まれていない。
`is_valid_package_name`（[src/manifest.rs](../../src/manifest.rs#L1692-L1700)）は `[package].name` と `[dependencies]` の依存名の双方でこの配列を参照するため、現状では `"hs"` という名前のパッケージや依存を宣言できてしまう。

[src/haskell_import.rs](../../src/haskell_import.rs#L776-L802) の `build_compiled_dep` は、外部 Haskell 依存ごとに `format!("__hs_{}__", sanitize_ident(dep_name))` のプレフィックスを MCOR 関数名と境界ラッパ名へ付与している。
一方で、`hs_ty_to_emet`（[src/haskell_import.rs](../../src/haskell_import.rs#L586-L594)）は `strip_hs_qual` でモジュール修飾を除いた短名で `EmetTy::Con` を生成し、`load_haskell_dep`（[src/typesys.rs](../../src/typesys.rs#L2917-L2968)）は短名をキーに `self.types` へ登録するため、Emet の `std::Text` などの同名型と区別して Haskell 側の型名を型注釈に書くことができない。

`tett23/mimoid` 側の `mimoid_hs::program::BASE_LIBRARY`（`/Users/tett23/repositories/src/github.com/tett23/mimoid/languages/haskell/src/program.rs:91-219`）は `&[(&str, &str)]` として公開されており、`Prelude`、`Data.List`、`Data.Map.Strict`、`Data.Set`、`Data.ByteString`、`Data.Text` 等を含む各モジュールのソースを保持している。
しかし、`mimoid-hs` には `BASE_LIBRARY` のモジュール名を指定して単体でコンパイルし `HaskellCompileOutput` を取得する公開関数は存在しない。
既存の公開関数 `compile_program_with_options`（`program.rs:829-836`）と `compile_program_with_parser_and_options`（`program.rs:841-852`）は、引数 `files` の先頭要素（`is_entry = true`）の `module_name` に対してのみ `build_haskell_interface` を呼んで `HaskellInterface` を返す（`program.rs:944-950`）。

## 実装すること

1. **`PackageOrigin::HsStd` の追加と `hs::...` パス解決**:
   `PackageOrigin` に `HsStd` を追加し、`ModuleId::resolve_import_with_host`、`ProjectLoader::resolve_module_path`、および `src/compiler/mod.rs` のパス解決で先頭セグメント `"hs"` を `PackageOrigin::HsStd` へ写す。
   `hs::` の後続セグメントは `::` を `.` に連結して `mimoid_hs::program::BASE_LIBRARY` のモジュール名と最長一致で照合し、存在しないモジュールは未解決モジュール診断エラーとして拒否する。
2. **`emet.toml` における `"hs"` の予約名化**:
   [src/manifest.rs](../../src/manifest.rs#L24) の `RESERVED_PACKAGE_NAMES` に `"hs"` を追加し、`[package].name = "hs"` および `[dependencies]` での `hs` 宣言を `std` や `package` と同様にスキーマエラーで拒否する。
3. **`BASE_LIBRARY` モジュールのコンパイルと MCOR プレフィックス分離**:
   `hs::...` から参照された `BASE_LIBRARY` モジュールは、`BASE_LIBRARY` からソースを取得して先頭エントリとして `compile_program_with_parser_and_options` へ渡すか、`mimoid-hs` 側に `BASE_LIBRARY` モジュール名から直接 `HaskellCompileOutput` を返す公開関数を追加してコンパイルする。
   生成された MCOR シンボルと境界ラッパには `__hs_std__<sanitized_module>__`（例：`__hs_std__Data_Text__`）を付与し、`std::...` および外部依存 `__hs_<dep>__` と名前空間を分離する。
4. **型注釈での区別と外部 Haskell 依存との型共有**:
   `hs::...` からインポートした型（例：`import hs::Data::Text::Text`、`import hs::Data::Map::Strict::Map`）は、Emet の型環境上で修飾付き識別子（または `HsStd` 所属の型参照）として Emet の `std::Text` 等と区別して型注釈に利用できる。
   同時に、`hs::...` 由来と `lang = "haskell"` 依存（`<dep_name>::...`）由来の双方が同じ `mimoid` Haskell 型（例：`Data.Text.Internal.Text`、`Data.ByteString.Internal.ByteString`、`Data.Map.Internal.Map`）を指す場合、同一の `HsBoundaryTy`（[ADR 0110](0110-haskell-import-bytestring-text-boundary.md) の `ByteString` / `Text` または同一 `qualified_name` を持つ `Data`）および同一の正規型 ID に写像し、値を相互に受け渡せるようにする。

## 実装しないこと

- `BASE_LIBRARY` に含まれない Hackage 外部パッケージの自動取得と解決。
- `hs::...` インポート時の GHC 独自拡張の許可（[ADR 0103](0103-import-haskell-modules-via-mimoid.md) と同じく `StrictHaskell2010` 範囲に限定する）。
- Emet の `std::...` と Haskell の `hs::...` における全標準ライブラリ API 名の統一。

## 型とデータ構造

[src/module.rs](../../src/module.rs#L39-L48) の `PackageOrigin` に `HsStd` を追加し、`ModuleId::fmt` で `"hs"` として整形する。

```rust
pub enum PackageOrigin {
    /// Current root package (`package::...`).
    Current,
    /// Built-in Emet standard library (`std::...`).
    Std,
    /// Built-in mimoid Haskell standard library (`hs::...`).
    HsStd,
    /// Host-registered module (`HostModuleSpec`, ADR 0024).
    Host,
    /// Declared external dependency package (`<dep>::...`).
    Dependency(String),
}
```

[src/haskell_import.rs](../../src/haskell_import.rs) では、`hs::...` 由来モジュールのコンパイル結果を既存の `CompiledHaskellBundle` とは別スロット（または予約キーを持たない専用マップ `hs_std_modules: BTreeMap<String, CompiledHaskellDep>`）で管理し、MCOR マージ時に `__hs_std__<sanitized_module>__` プレフィックスで結合する。

## 不変条件

- I1: `BASE_LIBRARY` に含まれるモジュールとシンボルを `hs::...` 経由でインポートした Emet プログラムは、外部 `lang = "haskell"` 依存を `emet.toml` に宣言しなくても型検査とコンパイルと実行を通過する。
- I2: `PackageOrigin::HsStd` は `PackageOrigin::Std` と分離され、`hs::Data::Text::Text` と `std::Text` を同一モジュール内で同時に参照しても型名の衝突や誤結合が起きず、`emet.toml` で `"hs"` をパッケージ名または依存名に指定した場合は診断エラーで拒否される。
- I3: `hs::...` 由来の型と `lang = "haskell"` 依存由来の同一 `mimoid` Haskell 型は、同じ `HsBoundaryTy` と正規 `qualified_name` に解決され、Emet 経由で相互に値を受け渡せる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `BASE_LIBRARY` にない `import hs::No::Such::Module` | 未解決モジュール診断エラーで拒否される | I1 |
| `import hs::Data::List::sort` を依存宣言なしで呼び出す | 型検査とコンパイルと実行が通る | I1 |
| `import hs::Data::Text::Text` と `std::Text` を同一ファイルで型注釈に使う | 二つの型が区別されて型検査が通る | I2 |
| `emet.toml` の `[package].name` または `[dependencies]` に `hs` を書く | 予約名エラーで拒否される | I2 |
| `hs::Data::Map::Strict` で生成した値を `lang = "haskell"` 依存の `Data.Map.Strict.Map` を取る関数へ渡す | 同じ型と境界表現として型検査と実行が通る | I3 |

## 受けいれ条件

- A1: `tests/adr0112.rs` が不変条件 `I1` から `I3` までを検証し、`cargo test --locked --test adr0112` がすべて通過する。
- A2: `hs::Data::Text` や `hs::Data::Map::Strict` を利用するプロジェクトのビルドとネイティブ実行および `std::Text` との混在利用が既存の `cargo test --locked` を破壊せず通過する。

## テスト設計

`tests/adr0112.rs` に以下のテスト関数を実装する。
`adr0112_i1_hs_std_import_without_manifest_dep` は、`emet.toml` に Haskell 依存を書かずに `hs::Data::List` や `hs::Data::Set` をインポートして実行できることと、未定義の `hs::No::Such::Module` が診断エラーになることを検証する。
`adr0112_i2_separate_hs_std_from_emet_std_and_reserve_hs_name` は、`std::Text` と `hs::Data::Text::Text` を同一モジュール内で区別して型注釈できることと、`emet.toml` で `"hs"` をパッケージ名や依存名にすると拒否されることを検証する。
`adr0112_i3_share_boundary_type_with_haskell_dep` は、`hs::Data::Map::Strict` または `hs::Data::Text` で生成した値を `lang = "haskell"` 依存の Haskell 関数へ渡し、期待結果が返ることを検証する。
`adr0112_a2_hs_std_mcor_prefix_and_native_run` は、`__hs_std__` プレフィックスで MCOR 結合されたネイティブバイナリが正常終了することを検証する。

## トレードオフ

`mimoid-hs` 側に専用の `BASE_LIBRARY` 単体コンパイル関数を追加する案は、`mimoid` リポジトリへの変更を伴うが、エントリスタブの合成や `is_entry` の副作用を避けられる。
一方で、Emet 側で `BASE_LIBRARY` から対象モジュールのソースを直接引いて `compile_program_with_parser_and_options` へ渡す案は、`mimoid` 側の API 追加を待たずに実装できるが、`is_entry = true` として扱われるモジュールへの制約を確認する必要がある。
いずれの方式を採る場合でも、既存の `lang = "haskell"` 依存と同じ `CompiledHaskellDep` と `HsBoundaryTy` のパイプラインを再利用できるため、境界変換ロジックを重複させずに実装できる。

## 参考文献

- [ADR 0103: mimoid 経由での無拡張 Haskell モジュール直接 import と相互再帰](0103-import-haskell-modules-via-mimoid.md)
- [ADR 0110: Haskell import 境界への ByteString と Text の型マッピングと変換ラッパの追加](0110-haskell-import-bytestring-text-boundary.md)
- [src/module.rs](../../src/module.rs)
- [src/manifest.rs](../../src/manifest.rs)
- [src/haskell_import.rs](../../src/haskell_import.rs)
- [src/typesys.rs](../../src/typesys.rs)
- `tett23/mimoid` `languages/haskell/src/program.rs`（`BASE_LIBRARY`、`compile_program_with_options`、`compile_program_with_parser_and_options`）
