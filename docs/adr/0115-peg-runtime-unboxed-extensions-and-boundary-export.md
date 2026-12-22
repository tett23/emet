# ADR 0115: peg-runtime 無改造取り込みのための非ボックス化拡張と RankNTypes の許可および境界エクスポート制御

Status: superseded [{"part":"境界の型の適格性","by":["docs/adr/0153-keep-haskell-types-distinct.md"],"kind":"replace","note":"既知の境界の型に対応するかを、拒む条件に使わない"}]

## 文脈

Emet は [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) により、安全な構文糖衣（Safe Sugar）と `.cabal` の `default-extensions` 参照を導入し、Haskell パッケージの取り込み範囲を拡大した。
しかし、同 ADR では `MagicHash`、`UnboxedTuples`、`UnboxedSums`、および `RankNTypes` を引き続き拒否対象としており、`Peg.Runtime.Internal` や `Peg.Runtime.Cbor.Direct` の取り込みを範囲外としていた。

一方で、Emet は [ADR 0113](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md) により依存クレート `mimoid` および `mimoid-hs` を `6400689533a338eaba29d94586e0162152977d61` へ更新した。
`mimoid` 側はすでに `MagicHash`、`UnboxedTuples`、`UnboxedSums`、および `RankNTypes` を伴う `GHC.IO` や `Peg.Runtime.Cbor.Direct` のコンパイルと実行に対応している。

しかし、現在の Emet 側の `SAFE_SUGAR_EXTENSIONS` 検査はこれら 4 つの拡張を `E03006` で拒否するため、`peg-hs/packages/peg-runtime` を無改造のまま `lang = "haskell"` で取り込めない。
さらに、仮に拡張だけを許可した場合でも、`Peg.Runtime.Internal` 等がエクスポートする非ボックス化型やランク 2 `forall`、`IO`、`ST` を含む関数が Emet 境界ラッパー生成へそのまま流れ込むと、未定義型や値表現の不整合を引き起こす。

そこで本 ADR では、`SAFE_SUGAR_EXTENSIONS` に `MagicHash`、`UnboxedTuples`、`UnboxedSums`、および `RankNTypes` を追加した上で、Emet 境界ラッパー生成とシンボル公開に境界適格性フィルタおよび遅延エラー化を導入し、無改造の `peg-runtime` を Emet から利用可能にする設計を定める。

## 調査した事項

Emet 側の拡張検査は [src/haskell_import.rs](../../src/haskell_import.rs#L37-L57) の `SAFE_SUGAR_EXTENSIONS` と `is_allowed_haskell_extension` が担っている。
現在 `SAFE_SUGAR_EXTENSIONS` には `OverloadedStrings`、`LambdaCase`、`BangPatterns`、`ScopedTypeVariables`、`MultiWayIf`、`TupleSections`、`PatternSynonyms`、`ViewPatterns`、および `Haskell2010` の 9 種のみが登録されており、`validate_haskell_safe_sugar_source`（[src/haskell_import.rs](../../src/haskell_import.rs#L67-L125)）はこれ以外の拡張を診断コード `E03006` で拒否する。
なお、`compile_bundle`（[src/haskell_import.rs](../../src/haskell_import.rs#L994-L997)）は Emet 側の検証通過後に `mimoid-hs` へ `HaskellSubsetPolicy::Standard` を渡している。

`peg-hs` の `peg-runtime` パッケージ（`packages/peg-runtime/peg-runtime.cabal`、32〜50 行目）を確認した結果、`default-language: GHC2021` が指定されており、`exposed-modules` に `Peg.Runtime`、`Peg.Runtime.Cbor`、`Peg.Runtime.Cbor.Direct`、`Peg.Runtime.Entry`、`Peg.Runtime.Internal`、`Peg.Runtime.Json`、および `Peg.Runtime.Syntax` が含まれる。
ソースファイルの `LANGUAGE` プラグマを走査した結果、`Peg/Runtime/Internal.hs`（2〜7 行目）は `OverloadedStrings`、`LambdaCase`、`MagicHash`、`RankNTypes`、`UnboxedSums`、`UnboxedTuples` を使用している。
また、`Peg/Runtime/Cbor/Direct.hs`（2〜6 行目）は `BangPatterns`、`LambdaCase`、`MagicHash`、`OverloadedStrings`、`UnboxedTuples` を使用している。
その他のモジュール（`Cbor.hs`、`Json.hs`、`Syntax.hs`、`Input.hs`、`Entry.hs`、`Position.hs`、`Runtime.hs`）が使用する拡張は現行の `SAFE_SUGAR_EXTENSIONS` に収まっている。

`mimoid`（`6400689533a338eaba29d94586e0162152977d61`、Emet の [Cargo.toml](../../Cargo.toml#L14-L15) で固定済み）の実装を確認した結果、`mimoid-hs` はすでにこれら 4 拡張を降下できる。
`languages/haskell/src/lower.rs`（157〜168、509〜515、558、629、892〜903、949、1649、2212、2983 行目）は `GHC.Exts.State#`、`GHC.Prim.State#`、`GHC.Exts.Int#`、`GHC.Exts.Word#`、`GHC.Exts.Addr#`、および `_UTuple*` / `_USum*` を直接処理する。
また、`languages/haskell/src/infer.rs`（651〜675、2384〜2415 行目）はトップレベル `forall` を `sig_scheme_with_scoped` で処理し、高ランク（`depth > 0`）の内側 `forall` 束縛変数を `GHC.Exts.Any` へ置換する。
さらに、`languages/haskell/tests/adr0132.rs`（224〜311 行目、`adr0132_i3_cbor_direct_matches_legacy_cbor_bytes`）は無改造の `peg-runtime` ソース群（`Position.hs`、`Internal.hs`、`Json.hs`、`Syntax.hs`、`Cbor.hs`、`Cbor/Direct.hs`）を `compile_program` でコンパイルし、WASM と Native の両方で実行に成功している。

一方、Emet 側の境界変換である [src/haskell_import.rs](../../src/haskell_import.rs#L1242-L1345) の `hs_scheme_to_emet` と `hs_ty_to_boundary`、および `build_compiled_dep_with_prefix`（[src/haskell_import.rs](../../src/haskell_import.rs#L1475-L1587)）を確認した結果、非境界型の隔離が欠けていることが判明した。
`Peg/Runtime/Internal.hs`（403〜657、771〜1298 行目）は `enterWindow#`、`runST#`、`P r s a`、`runParser`、`newCtx`、`many` などの `Int#`、`State# s`、`_UTuple*`、`_USum*`、`ST s a`、ランク 2 `forall s.`（`infer.rs` 上では `GHC.Exts.Any`）を含むシグネチャを公開し、`Peg/Runtime/Cbor/Direct.hs`（99 行目）は `hPutCbor :: Handle -> Json -> IO ()` を公開している。
現在の `hs_ty_to_boundary` は未知の型コンストラクタをすべて `HsBoundaryTy::Poly`（1329 行目）へフォールバックし、`build_compiled_dep_with_prefix` はすべての `hs_exports` に対して無条件に `BridgeGen::emit_emet_to_hs_wrapper`（1928 行目）と `emit_hs_ret_only_wrapper`（1959 行目）を生成し、型検査器（[src/typesys.rs](../../src/typesys.rs#L2954-L3021)）とコード生成（[src/compiler/mcore.rs](../../src/compiler/mcore.rs#L910-L947)）へ全件登録している。
そのため、非ボックス化引数や `State#`（`lower.rs` で消去されるため `core_params_len` と `param_tys.len()` が一致しない）に対してサンク強制ラッパーが生成され、また `hs_scheme_to_emet` が `GHC.Exts.Int#` や `GHC.Exts.Any` をそのまま Emet 型として公開してしまう。

## 実装すること

### 1. `SAFE_SUGAR_EXTENSIONS` への 4 拡張追加

[src/haskell_import.rs](../../src/haskell_import.rs#L37-L47) の `SAFE_SUGAR_EXTENSIONS` に `MagicHash`、`UnboxedTuples`、`UnboxedSums`、および `RankNTypes` を追加し、あわせて [docs/specifications.md](../../docs/specifications.md#L41-L42) の許可リスト記述を更新する。
これらは `mimoid-hs` がすでに標準サブセットとして降下可能であり、`ForeignFunctionInterface` や `CPP` や `TemplateHaskell` のような外部コード実行や前処理を伴わないため、Emet の安全な取り込みポリシーと整合する。

なお、[tests/adr0111.rs](../../tests/adr0111.rs#L94-L121) の `adr0111_i1_reject_unsafe_or_type_system_extensions` は現在 `RankNTypes` と `MagicHash` を拒否対象としてテストしているため、本 ADR の実装時に当該 2 件を同テストから除外し、本 ADR のテストへ移管する。
`TypeFamilies`、`CPP`、`ForeignFunctionInterface`、`StaticPointers`、`TemplateHaskell` 等の残余の危険拡張および `foreign import` と `foreign export` の `E03006` 拒否は維持する。

### 2. 境界適格性判定（Boundary Eligibility Filter）の導入

`build_compiled_dep_with_prefix`（[src/haskell_import.rs](../../src/haskell_import.rs#L1431-L1607)）において、Emet 境界へ公開するエクスポート関数およびデータ型コンストラクタが境界適格であるかを判定する検査を導入する。
判定は `.cabal` の `exposed-modules` 単位ではなく、各エクスポートの `hty::Scheme` およびデータ型のコンストラクタ引数型に対して行う。
モジュール単位で遮断すると、`Peg.Runtime.Internal` 自身が `exposed-modules` に含まれつつ `Pos` や `Span` や `renderParseError` のような境界対応 API も持つ事実と噛み合わないためである。

境界非対応と判定する型（非境界型）は次のとおりとする。

- 非ボックス化型とアンリフテッド型: `Int#`, `Word#`, `Word8#`, `Word16#`, `Word32#`, `Word64#`, `Int8#`, `Int16#`, `Int32#`, `Int64#`, `Float#`, `Double#`, `Char#`, `Addr#`, `ByteArray#`, `MutableByteArray#`, `State#`, `RealWorld`, および先頭または修飾末尾が `_UTuple` または `_USum` で始まる型コンストラクタ（`GHC.Exts.` や `GHC.Prim.` の修飾付きを含む）。
- ランク 2 以上の多相消去型: `GHC.Exts.Any`（`mimoid-hs` の型推論器が内側 `forall` を置換して生成する型）。
- エフェクトモナドおよび低レベル I/O 抽象型: 型適用ヘッドまたはコンストラクタが `IO`（`GHC.IO.IO` や `System.IO.IO`）、`ST`（`Control.Monad.ST.ST`）、`Handle`（`System.IO.Handle`）、`IORef`、`STRef`、`MutableArray`、`SmallMutableArray`、`Ptr`、`ForeignPtr` に一致する型。
- 不透明な Haskell 標準型を含む露出: `is_opaque_hs_std_type`（1618 行目）に該当し、かつ `Int`, `Integer`, `Bool`, `Char`, `()`, `Double`, `Float`, `String`, `[]`, `Maybe`, `Either`, タプル `(,...)`, `ByteString`, `Text`, `Ordering` のいずれの既知境界型にも写像されない型（例: `Data.Set.Set` や `Data.Array.Byte.ByteArray`）。

関数エクスポートの `exp.scheme`（`preds` の型および `ty` の全引数と戻り値型を再帰走査）に上記の非境界型が 1 つでも含まれる場合、そのエクスポートを「非境界対応（`BoundaryIneligible`）」として扱う。
データ型についても、いずれかのコンストラクタ引数に非境界型を含む型（例: `P r s a`, `Ctx r s`）は Emet 側の `ctors` と `data_types` の公開対象から除外する。

### 3. ラッパー生成の抑止と遅延エラー化

`BoundaryIneligible` と判定された関数エクスポートについては、`build_compiled_dep_with_prefix` で `BridgeGen::emit_emet_to_hs_wrapper` および `emit_hs_ret_only_wrapper` を生成せず、`CompiledHaskellDep.exports` には含めない。
代わりに、`CompiledHaskellDep` に `ineligible_exports: BTreeMap<String, String>`（シンボル名から非境界理由の診断メッセージへの写像）を保持する。
これにより、Emet コードがそのシンボルを参照しない限り、ラッパー生成、`mcore-ir` 検証、および Emet 型検査のいずれも失敗しない。

同一バンドル内の Haskell モジュール間（例: `Peg.Runtime.Entry` や生成パーサモジュールから `Peg.Runtime.Internal` を `import` する場合）では、`mimoid-hs` の `compile_program_with_parser_and_options` がすべての Haskell 定義を単一バンドル内で解決およびコンパイルするため、非境界エクスポートも従来どおり制限なく呼び出せる。

一方、Emet コードが `ineligible_exports` に含まれるシンボルを明示的に参照した場合（`import dep::{runParser}` や修飾アクセス `dep.runParser`、あるいは `Peg.Runtime.Cbor.Direct.hPutCbor` の呼び出し等）には、名前解決および型検査フェーズ（[src/typesys.rs](../../src/typesys.rs#L2954-L3021) および [src/compiler/mod.rs](../../src/compiler/mod.rs#L1691-L1705)）で遅延エラーとして診断コード `E03006` を報告する。
`import dep::*`（`ImportItems::All`）やモジュール修飾読み込み（`ImportItems::Module`）では境界対応エクスポートのみをスコープへ導入し、`ineligible_exports` は無言でスキップする。

## 実装しないこと

- Emet 言語側での `Int#`、`State#`、`_UTuple*`、`_USum*`、およびランク 2 `forall` の第一級サポート（Emet から直接呼び出す API は `ByteString`、`Text`、`Int`、代数的データ型等の境界型に限定する）。
- `IO ()` や `Handle` を返す Haskell 関数を Emet のエフェクト系へ自動ブリッジする機能（`hPutCbor` 等の I/O 関数は遅延エラーとし、純粋な `renderParseResultCbor` や `parseCborCst` を用いる）。
- `peg-hs` 側ソースコードや `peg-runtime.cabal` の改変。

## 型とデータ構造

[src/haskell_import.rs](../../src/haskell_import.rs#L285-L292) の `CompiledHaskellDep` に、遅延エラー報告用の非境界エクスポート表を追加する。

```rust
pub struct CompiledHaskellDep {
    pub dep_name: String,
    pub module_name: String,
    pub prefix: String,
    pub exports: Vec<HaskellExportBridge>,
    pub data_types: Vec<HaskellDataBridge>,
    /// Emet 境界非対応のためラッパー生成を除外したエクスポート名と理由。
    pub ineligible_exports: BTreeMap<String, String>,
    pub core: FrontendCoreModule,
}
```

境界適格性判定は `hs_scheme_boundary_ineligible_reason(scheme: &hty::Scheme, data_map: &BTreeMap<String, String>) -> Option<String>` として実装し、非境界型を検出した最初の箇所で型名を含む理由文字列（例: `"uses unboxed or internal Haskell type `GHC.Exts.Int#`"`）を返す。

## 不変条件

- `I1`: `MagicHash`、`UnboxedTuples`、`UnboxedSums`、`RankNTypes` を含む Haskell ソースはポリシー検査を通過し、許可リスト外の拡張（`TypeFamilies`、`CPP`、`ForeignFunctionInterface`、`StaticPointers` 等）および `foreign import` と `foreign export` は `E03006` で拒否される。
- `I2`: 非境界型（`Int#`、`State#`、`_UTuple*`、`_USum*`、`GHC.Exts.Any`、`IO`、`ST`、`Handle` 等）を含む Haskell エクスポートに対しては境界ラッパーが生成されず、Emet コードがそれらを参照しない限り取り込みと型検査がエラーなく完了する。
- `I3`: 非境界対応として除外された Haskell エクスポートを Emet コードが名前指定インポートまたは修飾参照で参照した場合、診断コード `E03006` で拒否される。
- `I4`: 同一依存内の境界対応エクスポート（`ByteString`、`Text`、`Int`、代数的データ型等を扱う純粋関数）は Emet から呼び出し可能であり、かつ同一バンドル内の別 Haskell モジュールからは非境界対応の関数および型も制限なく参照および実行できる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `MagicHash`, `UnboxedTuples`, `UnboxedSums`, `RankNTypes` を含む `.hs` | ポリシー検査を通過する | `I1` |
| `ForeignFunctionInterface`, `CPP`, `StaticPointers`, `TypeFamilies`, `foreign import` | 診断 `E03006` で拒否される | `I1` |
| `Int#`, `State#`, または `IO` を含むエクスポートを定義し、Emet から別の純粋関数のみを呼ぶ | ラッパー未生成のままコンパイルと型検査が成功する | `I2, I4` |
| Emet から `import dep::{unboxedFn}` または `dep.hPutCbor` のように非境界エクスポートを明示参照する | 診断 `E03006` で拒否される | `I3` |
| Emet から `import dep::*` で取り込み、境界対応関数のみを呼ぶ | 境界対応関数だけが公開され、呼び出しが成功する | `I2, I4` |
| Haskell モジュール A がモジュール B の `Int#`, `ST`, またはランク 2 関数を呼び、Emet は A の純粋関数を呼ぶ | バンドル内コンパイルと Emet からの実行が成功する | `I4` |

## 受けいれ条件

- `A1`: `tests/adr0115.rs` が不変条件 `I1` から `I4` を検証し、`tests/adr0111.rs` の更新を含めて `cargo test --locked` の全テストが通過する。
- `A2`: 無改造の `peg-hs/packages/peg-runtime` を `emet.toml` の `lang = "haskell"` 依存として指定し、`Peg.Runtime.Entry.parseCborCst` または `Peg.Runtime.Cbor.Direct.renderParseResultCbor` を使用する Emet プロジェクトで `emet check` およびビルドと実行が成功する。

## テスト設計

`tests/adr0115.rs` に次のテストを実装し、あわせて `tests/adr0111.rs` の `adr0111_i1_reject_unsafe_or_type_system_extensions` から `RankNTypes` と `MagicHash` を除去する。

- `adr0115_i1_accept_unboxed_and_rankn_extensions`: `MagicHash`、`UnboxedTuples`、`UnboxedSums`、`RankNTypes` の単体および組み合わせプラグマが `validate_haskell_safe_sugar_source` を通過し、`CPP` や `ForeignFunctionInterface` や `StaticPointers` が引き続き `E03006` で拒否されることを検証する。
- `adr0115_i2_skip_wrapper_and_allow_unreferenced_ineligible_exports`: `Int#`、`State#`、`(# ... #)`、ランク 2 `forall`、`IO ()` を含む関数とデータ型をエクスポートする Haskell モジュールを取り込み、Emet から純粋関数のみを参照するプロジェクトで `check_project_dir` が成功し、非境界関数用の `__hs_wrap__` シンボルが生成されないことを検証する。
- `adr0115_i3_reject_explicit_reference_to_ineligible_export`: 非境界型を含むエクスポートを Emet の `import dep::{...}` または修飾呼び出しで参照したとき、`E03006` が報告されることを検証する。
- `adr0115_i4_haskell_internal_unboxed_call_via_pure_boundary`: モジュール B が `MagicHash` と `UnboxedTuples` を使った内部関数を公開し、モジュール A がそれを利用して純粋関数を Emet へ公開する構成で、Emet からのコンパイルおよび実行が正しい結果を返すことを検証する。
- `adr0115_a2_unmodified_peg_runtime_check_and_run`: `/Users/tett23/repositories/src/github.com/tett23/peg-hs/packages/peg-runtime`（存在時）または同等の `peg-runtime` 構造を無改造の `lang = "haskell"` 依存として `emet.toml` に指定し、`emet check` が通ることを検証する。

## トレードオフ

非境界エクスポートをモジュール全体で拒否するのではなく関数シグネチャ単位で除外し遅延エラー化する方式は、`Peg.Runtime.Internal` のような内部 API と公開 API が混在するモジュールを無改造で取り込める利点がある。
一方で、Emet 開発者が誤って `Peg.Runtime.Internal` の内部関数を呼ぼうとした場合、取り込み時ではなく名前解決および型検査時にエラーとなる。
しかし、遅延エラーに「なぜ境界非対応か（該当する非境界型名）」を明記し、コード基盤から未定義シンボルやサンク強制クラッシュを排除できるため、安全性と診断の明確さを両立できる。

## 参考文献

- [ADR 0111: Haskell import における安全な構文糖衣の許可、.cabal 参照、および依存パス指定の整理](0111-haskell-import-safe-sugar-and-cabal-config.md)
- [ADR 0113: mimoid を 6400689 へ更新し mcore-ir の ValType タグ 6..=8 に対応する](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)
- [docs/specifications.md](../../docs/specifications.md)
- `tett23/mimoid` `ADR 0132`: `docs/adr/0132-support-ghc-io-and-cbor-direct-for-parser-speedup.md`（コミット `6400689533a338eaba29d94586e0162152977d61`）
- `tett23/peg-hs`: `packages/peg-runtime/peg-runtime.cabal`、`Peg/Runtime/Internal.hs`、`Peg/Runtime/Cbor/Direct.hs`
