# ADR 0111: Haskell import における安全な構文糖衣の許可、.cabal 参照、および依存パス指定の整理

Status: accepted-pending

## 文脈

[ADR 0103](0103-import-haskell-modules-via-mimoid.md) では、`mimoid-hs` 経由で Haskell モジュールを直接 `import` する際、言語サブセットを無拡張の `StrictHaskell2010` に限定し、すべての `{-# LANGUAGE ... #-}` プラグマと `foreign import` を拒否する方針を定めた。
この方針により、型システムの複雑化や外部 C FFI の混入を防ぎつつ、Emet との相互運用を確立できた。

しかし、`tett23/peg-hs` の 7 パッケージを対象とした [到達範囲調査（2026-12-18）](../research/2026-12-18-peg-hs-haskell-import-coverage.md) により、実用的な Haskell パッケージを無改造に近く取り込むには 3 つの制約が障害になることが判明した。
第一に、`peg-runtime`、`peg-codegen`、`peg-lsp` などの純粋モジュールであっても、`OverloadedStrings`、`LambdaCase`、`BangPatterns`、`ScopedTypeVariables` といった構文糖衣を使用しており、一律拒否では取り込めない。
第二に、`peg-lsp` などは `.hs` ファイル先頭にプラグマを書かず、`.cabal` ファイルの `default-extensions` で拡張を有効化しているため、ソースファイル単体の検査だけでは有効な拡張を把握できない。
第三に、`emet.toml` の `dependencies.<name>.path` 解決がプロジェクトルート外への相対パス参照（`..`）を拒否するため、隣接リポジトリに置いた `peg-hs` パッケージを参照できない。

そこで本 ADR では、`StrictHaskell2010` の安全性を維持したまま `peg-hs` 等の実用パッケージを取り込めるよう、安全な構文糖衣の許可範囲、`.cabal` の `default-extensions` 参照、および `emet.toml` の Haskell 依存パス指定を整理して定義する。

## 調査した事項

[src/haskell_import.rs](../../src/haskell_import.rs#L483-L486) は `HaskellCompileOptions` に `HaskellSubsetPolicy::StrictHaskell2010` を固定で渡している。
`mimoid` 側の `validate_strict_haskell2010`（`languages/haskell/src/program.rs:373-490`）は、任意の `{-# LANGUAGE ... #-}` プラグマと `foreign import` 宣言を字句走査で検出し、例外なくエラーを返している。

[tett23/peg-hs の調査報告](../research/2026-12-18-peg-hs-haskell-import-coverage.md) によると、`peg-hs` の各パッケージは `.cabal` の `default-language: GHC2021` に加え、`peg-lsp` や `peg-clib`、`peg-cli` では `default-extensions` に `LambdaCase` や `OverloadedStrings` を指定している。
一方で、`peg-runtime` の `Peg.Runtime.Cbor.Direct` は `MagicHash`、`UnboxedTuples`、`UnboxedSums`、`RankNTypes` を、`peg-clib` は `ForeignFunctionInterface` を、`peg-cli` は `CPP` を、`peg-hooks` は `StaticPointers` を使用している。

[src/manifest.rs](../../src/manifest.rs#L1506-L1580) および `is_valid_dependency_path`（[src/manifest.rs](../../src/manifest.rs#L1721-L1731)）は、`lang = "haskell"` の依存に `path` を必須とし、空文字列、バックスラッシュ、`NUL` 文字、`/` 始まり、および絶対パスを拒否する。
さらに、`is_valid_dependency_path` が失敗して `path` が `None` のままになると、`lang == Some(DependencyLang::Haskell) && path.is_none()` の分岐（[src/manifest.rs](../../src/manifest.rs#L1559-L1564)）も発火し、エラーが重複して報告される。
また、[src/haskell_import.rs](../../src/haskell_import.rs#L147) は `provider.resolve_contained`（[src/runtime/mod.rs](../../src/runtime/mod.rs#L207-L235)）を用いて依存パスを解決しているため、`..` を含むプロジェクトルート外の相対パスは `path traversal is disallowed inside host sandbox` で拒否される。

## 実装すること

### 1. 安全な構文糖衣（Safe Sugar）の許可範囲

[ADR 0103](0103-import-haskell-modules-via-mimoid.md) の `StrictHaskell2010` を拡張し、型システムの健全性と実行時サンドボックスの安全性を損なわない構文糖衣だけを許可リスト（ホワイトリスト）で受け入れる。
具体的には、次の拡張を安全な構文糖衣として許可する。

- `OverloadedStrings`（文字列リテラルの `IsString` 多相化）
- `LambdaCase`（`\case` 構文糖衣）
- `BangPatterns`（`!x` 正格パターン束縛）
- `ScopedTypeVariables`（レキシカルスコープ付き型変数）
- `MultiWayIf`（`if | ...` 多分岐構文糖衣）
- `TupleSections`（タプルセクション構文糖衣）
- `PatternSynonyms` および `ViewPatterns`（パターン同義語とビュー構文糖衣）
- 否定形およびエディション指定のうち上記以外を暗黙有効化しない宣言（`NoImplicitPrelude` 等の無害な否定プラグマ、および `Haskell2010`）

許可リストに含まれない拡張はすべて fail-closed で拒否し、診断コード `E03006`（`CODE_HASKELL_IMPORT`）を返す。
引き続き禁止する対象は、型システムを拡張または不決定化する拡張（`TypeFamilies`、`GADTs`、`RankNTypes`、`ImpredicativeTypes`、`DataKinds`、`PolyKinds`、`UndecidableInstances`、`AllowAmbiguousTypes`、`OverlappingInstances`、`IncoherentInstances`）、外部実行や前処理や低レベル表現を伴う拡張（`ForeignFunctionInterface`、`CPP`、`TemplateHaskell`、`QuasiQuotes`、`MagicHash`、`UnboxedTuples`、`UnboxedSums`、`StaticPointers`、`Unsafe`、`Trustworthy`）、および `foreign import` と `foreign export` 宣言である。
なお、許可リストに含まれる拡張であっても、`mimoid-hs` のパーサや降下器が構文自体に未対応である場合は、取り込み時の構文エラーまたは非対応診断として報告する。

### 2. `.cabal` ファイルの `default-extensions` 参照

`collect_haskell_dep_sources`（[src/haskell_import.rs](../../src/haskell_import.rs#L136)）は、Haskell 依存パスを収集する際に、対応する `.cabal` ファイルを探索して `default-extensions` と `default-language` を読み取る。
依存パスがディレクトリ（例: `../peg-hs/packages/peg-runtime/src`）を指す場合、そのディレクトリ直下と 1 階層上の親ディレクトリから拡張子 `.cabal` のファイルを探す。
単一の `.hs` ファイルを指す場合も同様に、その親ディレクトリとさらに 1 階層上の親ディレクトリまでを探索範囲とする。
探索範囲に `.cabal` ファイルが複数見つかり特定できない場合は、曖昧エラー（`E03006`）を返す。

抽出した `default-extensions` に対しては、ソースファイル内の `{-# LANGUAGE ... #-}` と同一の安全な構文糖衣許可リストを適用する。
`default-extensions` に非許可拡張が含まれる場合、そのパッケージ配下の `.hs` ファイルが該当構文を実際に使っているかに関わらず、取り込み時に `E03006` で拒否する。
`default-language: GHC2021` が指定されている場合は、`GHC2021` が暗黙に有効化する拡張のうち許可リストに含まれる構文糖衣だけを既定有効とし、非許可拡張は暗黙有効化しない。
許可された `default-extensions` の一覧は `HaskellCompileOptions` 経由で `mimoid-hs` へ渡し、ファイル先頭にプラグマを持たない `.hs` モジュールでも有効としてコンパイルできるようにする。

### 3. `emet.toml` の Haskell 依存パス指定の整理

`dependencies.<name>` で `lang = "haskell"` を指定する際の `path` 解決を、Emet 実行時のホストサンドボックス検証と分離する。
マニフェストの `path` はビルド時および検査時の静的依存指定であるため、`..` による親ディレクトリへの相対パス参照（例: `../peg-hs/packages/peg-codegen/src`）を許可する。
ただし、環境依存を防ぐため、空文字列、バックスラッシュ（`\`）、`NUL` 文字、および絶対パス（`/` 始まりや Windows ドライブ接頭辞）の拒否は維持する。

[src/manifest.rs](../../src/manifest.rs#L1506-L1579) では、`path` キーが存在し値が不正であった場合に、重複して `Haskell dependency ... must specify path` を出さないよう検証分岐を整理する。
また、`collect_haskell_dep_sources` では `provider.resolve_contained` ではなく、プロジェクトルート基準で `..` を正規化して解決する依存パス専用の解決手順を用いる。
解決先が存在しない場合や、ディレクトリでも `.hs` ファイルでもない場合、または配下に `.hs` ファイルが 1 つも見つからない場合は、`E03006` を返す。

## 実装しないこと

- `cabal build` の呼び出しや、Hackage からの外部パッケージ取得と解決の統合。
- `mimoid-hs` の `derive.rs:269` における `deriving` 再パース不備の修正（別タスクで対応する）。
- `mimoid-hs` の `BASE_LIBRARY` への不足モジュール追加（`Data.ByteString.Char8`、`Text.Read`、`Numeric.Natural` 等）および `HsBoundaryTy` への `ByteString` 境界追加（別タスクで対応する）。
- `Peg.Runtime.Cbor.Direct` のような `GHC.IO` や `MagicHash` や FFI を含むモジュールの取り込み許可。

## 型とデータ構造

[src/haskell_import.rs](../../src/haskell_import.rs#L30-L34) の `HaskellDepSources` に、`.cabal` から読み取った有効拡張一覧を保持するフィールドを追加する。
また、`mimoid-hs` の `HaskellSubsetPolicy` および `HaskellCompileOptions` に、安全な構文糖衣の許可モードと外部有効拡張リストを渡す構造を設ける。

```rust
pub struct HaskellDepSources {
    pub dep_name: String,
    pub files: Vec<HaskellSourceFile>,
    /// `.cabal` の `default-extensions` から抽出し検証済みの拡張名一覧。
    pub default_extensions: Vec<String>,
}
```

```rust
pub enum HaskellSubsetPolicy {
    Standard,
    StrictHaskell2010,
    /// StrictHaskell2010 に加え、安全な構文糖衣ホワイトリストを許可する。
    StrictHaskell2010SafeSugar,
}

pub struct HaskellCompileOptions {
    pub policy: HaskellSubsetPolicy,
    pub default_extensions: Vec<String>,
    pub external_symbols: Vec<HaskellExternalSymbol>,
}
```

## 不変条件

- I1: 安全な構文糖衣の許可リストに含まれる拡張だけを含む `.hs` モジュールはポリシー検査を通過し、許可リスト外の拡張または `foreign import` と `foreign export` 宣言を含む `.hs` モジュールは診断コード `E03006` で拒否される。
- I2: `.cabal` の `default-extensions` に記載された拡張は、パッケージ内の全 `.hs` モジュールに対してポリシー検査および有効拡張リストの伝播が行われ、非許可拡張が含まれる場合は `E03006` で拒否される。
- I3: `emet.toml` の `lang = "haskell"` 依存の `path` は `..` を含む `/` 区切りの相対パスをプロジェクトルート基準で解決して `.hs` ファイルと `.cabal` を収集し、絶対パス、バックスラッシュを含むパス、および空文字列はエラーとして重複なく拒否される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `{-# LANGUAGE OverloadedStrings, LambdaCase #-}` を含む `.hs` | ポリシー検査を通過し、拡張が有効になる | I1 |
| `{-# LANGUAGE TypeFamilies #-}`、`{-# LANGUAGE CPP #-}`、または `foreign import` を含む `.hs` | 診断 `E03006` で拒否される | I1 |
| `.hs` にプラグマが無く、`.cabal` に `default-extensions: LambdaCase OverloadedStrings` がある | 検査を通過し、`LambdaCase` と `OverloadedStrings` が有効になる | I2 |
| `.cabal` の `default-extensions` に `StaticPointers` または `RankNTypes` がある | 診断 `E03006` で拒否される | I2 |
| `.cabal` が探索範囲に存在しない Haskell 依存 | `default_extensions` が空として正常に収集される | I2 |
| `emet.toml` で `path = "../peg-hs/packages/peg-codegen/src"` を指定 | 親ディレクトリ相対パスが解決され、`.cabal` と `.hs` を収集する | I3 |
| `emet.toml` で `path = "/abs/path/src"` または `path = ""` を指定 | マニフェスト検証エラーが 1 件だけ報告され、拒否される | I3 |

## 受けいれ条件

- A1: `tests/adr0111.rs` が不変条件 `I1` から `I3` を検証し、`cargo test --locked` の全テストが通過する。
- A2: `peg-codegen` および `Cbor.Direct` を除いた `peg-runtime` を隣接ディレクトリの相対パスで `emet.toml` に指定して `emet check` を実行したとき、`StrictHaskell2010 rejects GHC LANGUAGE pragma` および `path traversal is disallowed inside host sandbox` が発生しない。

## テスト設計

`tests/adr0111.rs` に次のテストを実装する。

- `adr0111_i1_accept_safe_sugar_extensions`: `OverloadedStrings`、`LambdaCase`、`BangPatterns`、`ScopedTypeVariables`、`MultiWayIf` を含む `.hs` モジュールがポリシー検査を通過することを検証する。
- `adr0111_i1_reject_unsafe_or_type_system_extensions`: `TypeFamilies`、`RankNTypes`、`CPP`、`MagicHash`、`ForeignFunctionInterface`、および `foreign import` が `E03006` で拒否されることを検証する。
- `adr0111_i2_apply_cabal_default_extensions`: ソース先頭にプラグマを持たない `.hs` モジュールに対して、親ディレクトリの `.cabal` に書かれた `default-extensions: LambdaCase OverloadedStrings` が収集および適用されることを検証する。
- `adr0111_i2_reject_disallowed_cabal_default_extensions`: `.cabal` の `default-extensions` に `StaticPointers` が含まれる場合、ソースがそれを使っていなくても `E03006` で拒否されることを検証する。
- `adr0111_i2_missing_cabal_defaults_to_empty`: `.cabal` が存在しない構成でも `default_extensions` が空として正常に収集されることを検証する。
- `adr0111_i3_resolve_parent_relative_haskell_dep_path`: `..` を含む相対パス指定（例: `../ext_hs/src`）から `.cabal` と `.hs` ファイル群を収集できることを検証する。
- `adr0111_i3_reject_invalid_haskell_dep_paths_without_duplicate_errors`: 絶対パス、バックスラッシュを含むパス、空文字列に対してマニフェスト診断が重複せず 1 件だけ出力されることを検証する。

## トレードオフ

安全な構文糖衣を許可リストで受け入れる方式は、無改造の `peg-hs` モジュールを取り込める利点がある一方で、`mimoid-hs` 側のパーサと降下器が許可リスト内の構文（たとえば `PatternSynonyms` や `ViewPatterns`）をまだ完全にサポートしていない場合、ポリシー検査を通過した後に構文エラーとなる可能性がある。
しかし、ポリシー層で安全性（型システム非破壊と FFI と CPP の禁止）を担保し、構文サポートの拡大を `mimoid-hs` 側で段階的に進められるため、責務の分離が明確になる。

また、`emet.toml` で `..` を含む相対パスを許可する方式は、ローカルのマルチリポジトリ開発で隣接リポジトリを即座に参照できる利点がある一方で、絶対パスを禁止しているため別ドライブや完全に独立したパスにあるパッケージを参照する際はシンボリックリンクや相対配置が必要となる。
プロジェクトの再現性と環境非依存性を優先し、相対パスのみを許可する方針を採る。

## 参考文献

- [調査報告: peg-hs の Emet Haskell import 到達範囲調査（2026-12-18）](../research/2026-12-18-peg-hs-haskell-import-coverage.md)
- [ADR 0103: mimoid 経由での無拡張 Haskell モジュール直接 import と相互再帰](0103-import-haskell-modules-via-mimoid.md)
- [src/haskell_import.rs](../../src/haskell_import.rs)
- [src/manifest.rs](../../src/manifest.rs)
