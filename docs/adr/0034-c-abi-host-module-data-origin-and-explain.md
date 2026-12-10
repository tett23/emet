# ADR 0034: C ABI ホストモジュール登録および関数呼び戻し、`$data` 定義モジュール修飾、および `explain` C ABI の導入

Status: accepted-pending

## 文脈

組版システム `tett23/golem` は、`emet` の静的ライブラリを自身の実行ファイルおよび `wasm32-wasip1` バイナリへ結合し、[include/emet.h](../../include/emet.h) が公開する C ABI（Application Binary Interface）のみを通じてプロジェクト読み込み、関数評価、および診断説明参照を行う（`tett23/golem` ADR 0659 P1、P3、P6）。
しかし現行 `emet` の C ABI には次の 3 つの欠落がある。

1. 不透明型、ホスト関数、および独自ホストエフェクトを含むホストモジュールの登録（`EmbedEngine::register_host_module`）は Rust API のみに存在し、C ABI から呼び出せない（P1）。
2. `$data` 値の CBOR（Concise Binary Object Representation、RFC 8949）表現には非修飾の型名 `type` とコンストラクタ名 `ctor` しかなく、利用者が同名型を別途定義した場合と `golem::types` で定義された本来の IR（Intermediate Representation、中間表現）型を値だけから区別できない（P3）。
3. `emet explain` が提供する診断コード説明を C ABI 経由で取得する関数がなく、`golem explain emet/E02102` が説明文を引けない（P6）。

そのため、本 ADR は C ABI からのホストモジュール登録および関数コールバック呼び戻し、`$data` 値と CBOR における定義元モジュール名の保持、ならびに診断コード説明の C ABI 公開を定める。

## 調査した事項

現行 `emet`（`bd2498b`）の埋め込みファサード、C ABI 境界、値表現、および診断レジストリを調査し、次の一次事実を確かめた。

- **ホストモジュール登録 API の現状（[src/embed.rs](../../src/embed.rs)、[src/ffi.rs](../../src/ffi.rs)、[include/emet.h](../../include/emet.h)、[src/effects.rs](../../src/effects.rs)）**：
  - [src/embed.rs](../../src/embed.rs) の `EmbedEngine`（198–202 行）は `register_host_module(&mut self, spec: HostModuleSpec)`（259–269 行）を備え、`HostModuleSpec`（118–123 行）に `module_name`、`opaque_types: Vec<HostOpaqueTypeSpec>`（75–78 行）、`functions: Vec<HostFunctionSpec>`（82–88 行、`required_effect: Option<String>` と `callback: HostFnCallback`）、および `effects: Vec<HostEffectSpec>`（111–114 行、`HostEffectOpSpec` 103–107 行）を保持する。
  - ただし現行 `register_host_module`（259–269 行）の戻り値は `()` であり、`PROTECTED_HOST_EFFECTS` との重複検証を行わない。
  - [src/ffi.rs](../../src/ffi.rs) にはエフェクト用の `emet_engine_set_host_callback`（206–225 行、`EmetHostCallback` 61–72 行、`CAbiHostHandler` 84–166 行）のみが存在し、`host_modules` を登録または削除または消去する C 関数が存在しない。また `emet_engine_set_host_callback`（216–221 行）は `None` を渡した際のクリア処理を行わず、`CAbiHostHandler`（131–134 行）および `emet_buffer_free`（585 行）は `cap > 0` の `EmetBytes` を `Vec::from_raw_parts` で解放する契約になっているが、C 側から Rust アロケータで `EmetBytes` を確保するヘルパが存在しない。
  - [src/effects.rs](../../src/effects.rs)（9–11 行）は 11 個の組込ホストエフェクト（`PROTECTED_HOST_EFFECTS`：`File`、`Dir`、`Path`、`Env`、`Exit`、`Timeout`、`Process`、`Time`、`Net`、`Console`、`Clock`）を保護している。
- **`$data` 値の定義元モジュール保持状況（[src/eval.rs](../../src/eval.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/compiler/mcore.rs](../../src/compiler/mcore.rs)、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、[src/compiler/mssa.rs](../../src/compiler/mssa.rs)、[src/ffi.rs](../../src/ffi.rs)）**：
  - `Value::Data`（[src/eval.rs](../../src/eval.rs) 92–97 行）、`RuntimeVal::Data`（149–154 行）、`RuntimeVal::PartialCtor`（159–165 行）、`CtorDef`（[src/eval.rs](../../src/eval.rs) 305–312 行、[src/typesys.rs](../../src/typesys.rs) 837–843 行）、`CoreExpr::MakeCon`（[src/compiler/mcore.rs](../../src/compiler/mcore.rs) 214–220 行）、`CtorMeta`（405–412 行、`mcore_ir.rs` 9, 1520 行で参照）、`SsaInst::AllocCon`（[src/compiler/mssa.rs](../../src/compiler/mssa.rs) 63–70 行）、および `VmVal::Data`（918–924 行）はいずれも定義モジュール名を持たず、`Decl::Data` 解決箇所（[src/typesys.rs](../../src/typesys.rs) 6952 行、[src/eval.rs](../../src/eval.rs) 728, 929 行、[src/compiler/mcore.rs](../../src/compiler/mcore.rs) 684 行）も非修飾の `type_name` のみを記録している。
  - [src/module.rs](../../src/module.rs)（149–166 行）の `Display for ModuleId` は、`PackageOrigin::Current` のエントリモジュールを `"package"`（サブモジュールを `"package::<seg>"`）、依存パッケージモジュールを `"<dep_name>::<seg>"`（例 `"golem::types"`）として書式化する。
  - [src/ffi.rs](../../src/ffi.rs) の `value_to_json`（851–872 行）は `{"$data": {"type": type_name, "ctor": ctor_name, "fields": ..., "field_names": ...}}` のみを生成し、定義元モジュール欄を持たない。
- **`explain` API の現状（[src/explain.rs](../../src/explain.rs)、[src/diagnostic.rs](../../src/diagnostic.rs)、[src/ffi.rs](../../src/ffi.rs)）**：
  - [src/explain.rs](../../src/explain.rs) は `DiagnosticRegistry::builtin()`（45 行）、`get(&self, code: DiagnosticCode)`（101 行）、`render_entry(&entry)`（120 行）、および `render_list(&self)`（110 行）を公開し、`DiagnosticCode::parse_normalized`（[src/diagnostic.rs](../../src/diagnostic.rs) 69 行）でコードを正規化するが、[src/ffi.rs](../../src/ffi.rs) に公開入口が存在しない。

## 実装すること

### 1. C ABI ホストモジュール登録、置き換え、および関数呼び戻し（`include/emet.h`, `src/ffi.rs`, `src/embed.rs`）

- **`emet_bytes_new` と `EmetHostFnCallback` 契約の確立（[include/emet.h](../../include/emet.h), [src/ffi.rs](../../src/ffi.rs)）**：
  - `EmetBytes emet_bytes_new(const uint8_t *ptr, size_t len)` を追加する（`len == 0` または `ptr == NULL` のときは `EmetBytes::empty()` として `cap = 0` を返し、`len > 0` のときは `ptr..ptr+len` を Rust 側ヒープの `Vec<u8>` へ複製して所有権付き `EmetBytes` を返す）。
  - C 側の `EmetHostCallback` および新設する `EmetHostFnCallback` が `*out_result_cbor` を返す際は、必ず `emet_bytes_new` で確保した `EmetBytes`（または空の `cap == 0` な `EmetBytes`）を書き込み、C 側の `malloc` 領域をそのまま渡してはならない契約とする（これにより `CAbiHostHandler` 側の `Vec::from_raw_parts` 解消と二重定義を防ぐ）。
  - [include/emet.h](../../include/emet.h) へホストモジュール内関数呼び戻し用の C 関数ポインタ型 `EmetHostFnCallback` を追加する。引数は `(void *user_data, const uint8_t *module_ptr, size_t module_len, const uint8_t *fn_ptr, size_t fn_len, const uint8_t *args_cbor_ptr, size_t args_cbor_len, EmetBytes *out_result_cbor)`、戻り値は `int32_t`（`0` で成功とし `*out_result_cbor` に戻り値 CBOR、非 `0` はホスト失敗として診断メッセージ CBOR または空の `EmetBytes` を扱う）とする。
- **検証共通化と登録、削除、および消去 API の追加（[include/emet.h](../../include/emet.h), [src/ffi.rs](../../src/ffi.rs), [src/embed.rs](../../src/embed.rs)）**：
  - [src/embed.rs](../../src/embed.rs) に共通検証 `HostModuleSpec::validate(&self) -> Result<(), Diagnostic>` および `EmbedEngine::try_register_host_module(&mut self, spec: HostModuleSpec) -> Result<(), Diagnostic>` を追加し、`effects` 名が `PROTECTED_HOST_EFFECTS`（`File`、`Dir`、`Path`、`Env`、`Exit`、`Timeout`、`Process`、`Time`、`Net`、`Console`、`Clock`）または `BUILTIN_TEST_EFFECTS`（`Fail`、`Rand`、`Trace`）と重複する場合に明示的な `Diagnostic` を返して拒否する。既存の `EmbedEngine::register_host_module(&mut self, spec)` は後方互換のため維持する。
  - [include/emet.h](../../include/emet.h) および [src/ffi.rs](../../src/ffi.rs) へ次の 3 つの C 関数を追加する。
    1. `emet_engine_register_host_module_cbor(EmetEngine *engine, const uint8_t *spec_cbor_ptr, size_t spec_cbor_len, EmetHostFnCallback fn_callback, void *user_data, EmetBytes *out_diag_cbor) -> i32`：CBOR で渡された `module_name`、`opaque_types`（`[{name, type_params}]`）、`functions`（`[{name, signature, arity, required_effect}]`）、および `effects`（`[{name, ops: [{op, args, ret}]}]`）を `try_register_host_module` で検証および登録（同名既存時は置換）し、検証失敗時は `out_diag_cbor` へエラー詳細を書いて `1` を返す。
    2. `emet_engine_unregister_host_module(EmetEngine *engine, const uint8_t *name_ptr, size_t name_len) -> i32`：指定名のホストモジュールを外す。
    3. `emet_engine_clear_host_modules(EmetEngine *engine) -> i32`：登録済み全ホストモジュールを消去し、さらに既存の `emet_engine_set_host_callback`（[src/ffi.rs](../../src/ffi.rs) 206–225 行）に `NULL` を渡したときは登録済み `host_handler` を `None` に戻す。
  - `functions` が非空にも関わらず該当ホスト関数が呼ばれ `fn_callback` が `NULL` である場合は明示的なホスト診断エラーを返し、すべての新 C ABI 関数を `catch_unwind` で包んでパニック時も `-1` を返す。

### 2. `$data` 値と CBOR 表現への定義元モジュール付与（`src/eval.rs`, `src/typesys.rs`, `src/compiler/mcore.rs`, `src/compiler/mcore_ir.rs`, `src/compiler/mssa.rs`, `src/ffi.rs`, `src/runtime/mod.rs`, `src/testing/sandbox.rs`）

- **全中間および実行時表現への `type_module: Option<String>` 追加**：
  - `CtorDef`、`Value::Data`、`RuntimeVal::Data`、`RuntimeVal::PartialCtor`、`CoreExpr::MakeCon`、`CtorMeta`、`SsaInst::AllocCon`、および `VmVal::Data` に `type_module: Option<String>` を追加し、`eval.rs`（`4109` 行含む全構築点）および `mcore_ir.rs`（9, 1520 行の `CtorMeta` 参照側）を更新する。
  - `Decl::Data` で宣言された型については、`Display for ModuleId`（[src/module.rs](../../src/module.rs) 149–166 行）の正準モジュール識別子（エントリは `"package"`、サブモジュールは `"package::<seg>"`、依存パッケージは `"<dep>::<seg>"` 例 `"golem::types"`、標準ライブラリ `.emet` は `"std::<Module>"`）を `Some(...)` として設定し、他モジュールへ `import` されたコンストラクタを呼び出した場合も定義元のモジュール識別子をそのまま保持する。
  - Rust 評価器またはコンパイラ内部プリミティブが直接構築する組込 `Data` 値（`Maybe`、`Ordering`、`Bytes` 等、ソース上の `Decl::Data` を経由しない値）は一意に `None` とする。
- **CBOR/JSON 変換への `"module"` フィールド常時出力と往復対応（[src/ffi.rs](../../src/ffi.rs) 851–872, 954–987 行）**：
  - `value_to_json` の `"$data"` マップに `"module"` キーを常に含める（`type_module` が `Some(m)` のときは文字列 `m`、`None` のときは `null`）。
  - `json_to_value` でも省略可能な `"module"` フィールド（文字列または `null`）を読み取り、`Value::Data::type_module` へ復元する。

### 3. 診断コード説明取得の C ABI 公開（`include/emet.h`, `src/ffi.rs`, `src/explain.rs`）

- **`emet_explain_cbor` 関数の追加と `"explain"` IDE 問い合わせ（[include/emet.h](../../include/emet.h), [src/ffi.rs](../../src/ffi.rs)）**：
  - `int32_t emet_explain_cbor(const uint8_t *code_ptr, size_t code_len, EmetBytes *out_resp_cbor)` を [include/emet.h](../../include/emet.h) と [src/ffi.rs](../../src/ffi.rs) へ追加し、`DiagnosticCode::parse_normalized` と `DiagnosticRegistry::builtin().get(code)` を用いて検索する。存在するコードなら `0` を返し、`{"ok": true, "code": "E02102", "title": ..., "cause": ..., "explanation": ..., "example": ..., "text": ...}` の CBOR を書き込む。不正または空コードなら `2`、未知コードなら `1` と `{"ok": false, "error": ...}` を書き込む。
  - 合わせて [ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) で拡張する `emet_ide_query_cbor` でも `kind: "explain"`（入力フィールド `"code": "<コード>"`）を受け付け、成功時は `{"ok": true, "result": {"code": ..., "title": ..., "cause": ..., "explanation": ..., "example": ..., "text": ...}}`、未知または不正コード時はコード `1` または `2` のエラー CBOR を返す契約とする。

## 実装しないこと

- `HostCallContext` による C ABI ホスト関数からの再入呼び出し用ハンドルの追加（将来拡張は別関数として追加し、本 ADR では `EmetHostCallback` と整合するフラットな呼び戻しに絞る）。
- 既存の `EmbedEngine::register_host_module(&mut self, spec)` のシグネチャ変更（後方互換のため残し、検証付き版として `try_register_host_module` を追加する）。
- 診断説明文（`src/explain.rs`）の日本語翻訳および Golem 固有モジュール名 `"golem::types"` のハードコード。

## 不変条件

- I1: C ABI の `emet_engine_register_host_module_cbor` を用いて登録した不透明型、ホスト関数（C 関数ポインタ経由で呼ばれる）、および独自ホストエフェクトは、Rust の `EmbedEngine::try_register_host_module` と同等に型検査、効果検査、および実行ができ、`PROTECTED_HOST_EFFECTS` および `BUILTIN_TEST_EFFECTS` との重複は静的登録エラー `1` として拒否される。また `unregister`、`clear`、および `set_host_callback(NULL)` によりエンジン環境を差し替えられる。
- I2: 任意モジュールで定義された `data` 値を構築して entry 経由または `emet_call_cbor` で返却した際、`$data` CBOR には常に `"module"` 欄が含まれ、同じコンストラクタ名や型名を持つ別モジュールの `data`（`"golem::types"` の `Inline` と `"package"` の `Inline` 等）が互いに異なる `"module"` 値を持つ。
- I3: `emet_explain_cbor` および `emet_ide_query_cbor(kind="explain")` へ既存の全 `DiagnosticRegistry::builtin()` コードを渡したとき、すべてのコードについて非空の `title`、`cause`、`explanation`、および `text` を含む CBOR（戻り値 `0`）が返り、未知コードに対してはエラー応答（戻り値 `1`）が返り、パニックしない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| C ABI のみで不透明型、関数、および効果 `GolemEnv` を登録して実行（かつ `File` を登録試行） | `GolemEnv` モジュールは呼び戻し成功、組込保護 `File` 登録は戻り値 `1` で拒否される | I1 |
| 依存パッケージ `golem::types` の `data Inline = Text String` とエントリの `data Inline = Text String` を返す | `$data` CBOR にそれぞれ `"module": "golem::types"` と `"module": "package"` が出力される | I2 |
| `emet_explain_cbor` に `"E02102"`、`"e02102"`、および `"E99999"` を渡す | `"E02102"` と `"e02102"` は `0` と説明文入り CBOR を返し、`"E99999"` は `1` を返す | I3 |

## 受けいれ条件

- A1: [include/emet.h](../../include/emet.h)、[src/embed.rs](../../src/embed.rs)、および [src/ffi.rs](../../src/ffi.rs) に `try_register_host_module`、C ABI ホストモジュール登録、削除、消去、`EmetHostFnCallback`、および `emet_bytes_new` が実装され、Rust API と同等のホストモジュール登録を C ABI のみで利用できる（判定 P1 達成）。
- A2: `Value::Data` 経路と `$data` CBOR 出力（[src/eval.rs](../../src/eval.rs)、[src/compiler/](../../src/compiler/mcore.rs)、[src/ffi.rs](../../src/ffi.rs)）のすべてが定義モジュール名 `"module"` を保持および出力し、`emet_explain_cbor` が説明文を返す（判定 P3 および P6 達成）。
- A3: [docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が整合し、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルドを通過する。

## テスト設計

- 統合テスト `tests/adr0034.rs` で次の識別子名テストを実装する。
  - `adr0034_i1_c_abi_register_host_module_callback_replace_and_protected_reject`（C ABI 経由での不透明型、ホスト関数、およびホスト効果登録、`emet_bytes_new` を用いた C 関数ポインタ呼び戻し、再登録による置換、`unregister` / `clear`、`set_host_callback(NULL)`、ならびに `PROTECTED_HOST_EFFECTS` 拒否を検証）
  - `adr0034_i2_data_cbor_includes_defining_module_across_eval_and_compiler`（インタプリタ、`PartialCtor`、および `mcore`/`mcore_ir`/`mssa` 経路を通じた `Value::Data` と `$data` CBOR `"module"` 欄、ならびに `"golem::types"` と `"package"` の区別を検証）
  - `adr0034_i3_c_abi_explain_cbor_lookup_normalization_and_errors`（`emet_explain_cbor` と `emet_ide_query_cbor(kind="explain")` による全組込コード検索、小文字正規化、未知コード拒否、不正入力境界、および `emet_buffer_free` 解放を検証）
  - `adr0034_a1_c_abi_parity_with_rust_register_host_module`（`EmbedEngine::try_register_host_module` によるプログラム負荷および実行結果と C ABI 登録結果の一致を検証）
  - `adr0034_a2_p1_p3_p6_golem_style_roundtrip`（`golem::types` モジュール内 `data` 値と C ABI ホスト関数および説明検索を組み合わせた結合テストを検証）
  - `adr0034_a3_docs_specs_readme_and_musl_synced`（文書整合と `musl` 契約を検証）

## トレードオフ

- **`emet_bytes_new` の導入**：ホスト側 C コードが `EmetHostFnCallback` または `EmetHostCallback` 経由で `out_result_cbor` を返す際、ホスト側の `malloc` 領域を渡すと Rust 側の `Vec::from_raw_parts` が別アロケータを解放して破損する。これを防ぐため `emet_bytes_new` を公開し、ABI 境界でのメモリ所有権を単純化する。
- **`$data` マップへの `"module"` 常時出力**：既存の `"type"` や `"ctor"` と同列に `"module"` キーを追加するだけで既存 `JsonValue` 復号と互換を保ちつつ、ソース定義型（文字列）と組込プリミティブ由来（`null`）を明瞭に区別できる。

## 参考文献

- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- `tett23/golem` `docs/adr/0659-embed-tett23-emet.md`（P1、P3、P6）
