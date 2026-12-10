# ADR 0032: ホスト公開種別宣言、キーワード引数、およびコマンド形式呼び出し API の導入

Status: superseded-pending [{"part":null,"by":["docs/adr/0033-declaration-annotations-and-structured-ide-queries.md"],"kind":"replace","note":"Golem固有修飾語と専用コマンド構文を取りやめ、汎用宣言注釈@ident(...)と構造化IDE問い合わせへ置換"}]

## 文脈

組版システム `tett23/golem` などのホスト環境は、組み込み先スクリプトとして記述された `.emet` 関数群を単なる固定 arity（引数個数）の位置引数呼び出しだけでなく、Golem プラグインの `block-command` に相当する構造化された呼び出し形態（種別、外部公開名、省略時既定値を持つキーワード引数、可変長または本体スロット）で利用する。
現行 `emet` の埋め込みライブラリと C ABI（Application Binary Interface、[src/embed.rs](../../src/embed.rs)、[src/ffi.rs](../../src/ffi.rs)、[include/emet.h](../../include/emet.h)、[ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md)）は、`LoadedProgram::exports` で公開関数名とシグネチャ文字列と `arity` のみを返し、`LoadedProgram::call_function` と `emet_call_cbor` で位置引数配列のみを受け取る設計にとどまっている。

[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md) は `Inline` や `Block` などの Golem 固有型に対する言語核側の予約排除（`E01013`）を撤廃し、`HostModuleSpec` で任意のホスト型を注入可能にする。
その上で、`.gm` から `pub block "price-table" priceTable` や `pub inline wareki` のようなコマンドやフィルタ関数を型安全かつ安全境界を保って呼び出すには、Golem 固有型を `emet` 本体へ持ち込まずに汎用的な公開種別修飾宣言、キーワード引数構文、メタデータ抽出、およびコマンド形式呼び出し API を備える必要がある。
本 ADR の実装は、[ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md) による `src/syntax.rs`（1869–1881 行）の `E01013` 検査撤廃を前提とする。

## 調査した事項

現行 `emet`（`7424989`）および `tett23/golem` の設計と実例を調査し、次の一次事実を確かめた。

- **現行 `emet` の公開メタデータと C ABI 境界（[src/embed.rs](../../src/embed.rs)、[src/ffi.rs](../../src/ffi.rs)、[include/emet.h](../../include/emet.h)）**：
  - `ExportInfo`（[src/embed.rs](../../src/embed.rs) 189–193 行）は `name: String`、`signature: String`、および `arity: usize` の 3 フィールドのみを持ち、公開種別、外部公開名、キーワード引数名と既定値、戻り値型、およびエフェクト要件を構造化データとして保持していない。
  - `emet_call_cbor`（[src/ffi.rs](../../src/ffi.rs) 331–424 行、CBOR は Concise Binary Object Representation、RFC 8949）および `LoadedProgram::call_function`（[src/embed.rs](../../src/embed.rs) 583–589 行、設定付き `call_function_with_config` 592–612 行）は `fn`（内部識別子名）と `args`（位置引数配列）のみを受け付ける。
  - また、[include/emet.h](../../include/emet.h)（31–72 行）にはプログラム単位のエクスポート一覧取得用関数がない。
- **現行 `emet` の公開修飾と構文解析（[src/syntax.rs](../../src/syntax.rs)）**：
  - `parse_top_decl`（[src/syntax.rs](../../src/syntax.rs) 1923–2081 行）は `parse_visibility`（1863–1921 行）で可視性を読み取り、続く型シグネチャまたは関数等式 `parse_sig_or_eq`（2724–2730 行では等式直付け `pub` を `E01009` で拒否）を解析する。
  - さらに型式内の `is_dep_fun_param`（2872–2905 行）が `(ident :: Type) -> Ret` 形式を既存の依存関数型 `TypeExpr::DepFun` として判定する。
  - [ADR 0031](0031-complete-stdlib-and-unreserve-golem-types.md) が `1869–1881` 行の `E01013` 検査を撤廃した後の状態でも、公開種別語（`inline`、`block`、`filter`、`book`、`fn`）、外部公開名文字列（`"tax-included"` 等）、および型式内の既定値付きキーワード引数 `(title :: String = "注意")` を表す AST（Abstract Syntax Tree、抽象構文木）ノードが存在しない。
- **`tett23/golem` における `.gm` 向け公開および呼び出し仕様（`docs/golem-emet/specifications.md`、`docs/adr/0122`、`docs/adr/0162`、`Golem/Emet/Check.hs`、`Golem/Emet/Gm.hs`、`examples/driver/emet-samples/fn/*.emet`）**：
  - 宣言形式（`docs/golem-emet/specifications.md` 69–86 行、`examples/driver/emet-samples/fn/blocks.emet` 13, 33, 86 行、`dates.emet` 18, 52 行、`filters.emet` 13, 39 行）：`pub` の後ろに種類の語（`inline`、`block`、`filter`、`book`、`fn`）を 1 つ置き、その後に任意の外部公開名文字列（`"price-table"` 等）と内部関数名を続けて宣言する。種類の語を付けない通常の `pub` は他 `.emet` モジュールからのみ見える一般公開関数である。
  - キーワード引数（`docs/golem-emet/specifications.md` 81–82 行）：型シグネチャ上の引数位置に `(名前 :: 型 = リテラル既定値)` または `("ケバブ名" :: 型 = リテラル既定値)` を記述する。`pub fn` では識別子名（`[a-z][a-z0-9]*`）かつ引数並び末尾のみに限定され、文字列キーおよび中間位置は診断対象となり、`pub filter` はキーワード引数を持てない。なお、`.emet` コード内部から呼び出す場合はキーワード引数も通常どおり位置引数として渡す契約である。
  - エクスポート情報と `block-command` 連携（`Golem/Emet/Check.hs` 124–146 行、`Golem/Emet/Gm.hs` 43–160 行、`docs/adr/0122`）：`Export` は `Kind`、`exName`（外部名）、`exFunction`（内部名）、モジュールパス、各引数分類（位置引数、キーワード引数名と型と既定値、および本体や散文に相当する入力スロット）、戻り値型、宣言位置、およびシグネチャ原文を返し、展開サイズ超過時には呼び出し元に加えて宣言行も関連情報として通知する契約になっている。なお `Gm.hs`（116 行）の `E06104` は `tett23/golem` 側の中間表現検証診断コードである。

## 実装すること

### 1. 文脈公開種別語、外部名文字列、およびキーワード引数構文（`src/syntax.rs`, `src/peg_json.rs`, `src/fmt.rs`, `src/lsp.rs`）

Golem 固有型名（`Inline`、`Block` 等）を予約せず汎用的にホスト公開関数を記述できるよう、構文解析、外部パーサ復号、ロスレスフォーマッタ（`src/fmt.rs`）、および LSP（Language Server Protocol、`src/lsp.rs`）を拡張する。

- **文脈公開種別語と外部公開名文字列（[src/syntax.rs](../../src/syntax.rs)）**：
  - `inline`、`block`、`filter`、`book`、および `fn` は言語予約語にはせず、通常位置では小文字識別子（`inline x = x` 等）として受理する。
  - `pub`（および限定公開 `pub(...)` を含む非 `Private` 可視性）の直後にこれら 5 語のいずれかが現れ、かつ後続の最大 3 トークン先読み（LL(3)）が文字列リテラル `"..."` と識別子（または `::`）、あるいは別の小文字識別子と `::` である場合のみ、公開種別 `ExportKind`（`Inline`、`Block`、`Filter`、`Book`、`Fn`）として読み取る。
  - 種別語の直後に `::` が来る場合（`pub inline :: Int -> Int`）はその語自体を関数名（`ExportKind::Plain`）とする。型シグネチャを持たない関数等式への直接 `pub` 付与（`pub f x = x` や `pub inline x = x`）や、内部名または `::` を欠く `pub block "x" = 1`、種別語の二重指定、ならびに `data`、型別名、クラス、エフェクト、および `import` 宣言への種別語付与は、既存の `src/syntax.rs`（2724–2730 行）と整合する構文エラー `E01009` で拒否する。
  - 許容された種別宣言の任意文字列リテラル外部公開名 `"exposed-name"` と内部識別子名を受け取り、宣言 AST `Decl::TypeSig` へ `export_kind: ExportKind` および `exposed_name: Option<String>` を保持する。
- **シグネチャ内のキーワード引数構文（[src/syntax.rs](../../src/syntax.rs)）**：
  - 既存の依存関数型 `(ident :: Type) -> Ret`（`TypeExpr::DepFun`、既定値 `=` なし）との衝突を避けるため、`is_dep_fun_param`（2872–2905 行）は括弧内最上位に `=` トークンが存在しない場合のみ `DepFun` と判定し、括弧内最上位に `=` が存在する場合のみ関数矢印左辺の `TypeExpr::KeywordParam`（`name`、`is_quoted`、`ty`、`default_expr`）として解析する。
  - `(ident :: Type = DefaultLiteral)` および `("str" :: Type = DefaultLiteral)` の既定値位置には式リテラル（整数、単項負数、有理数、文字列、文字、真偽値 `True` と `False`、シンボル、ユニット `()`、空リスト `[]` 等）のみを受理する。
  - 引用符付き文字列キーで既定値 `=` を欠く `("str" :: Type)`、`=` 以降の式欠落や非リテラル既定値 `(k :: Bool = x + 1)`、および関数シグネチャの矢印左辺引数位置以外（戻り値型、`data` フィールド、タプルや括弧入れ子内）での `TypeExpr::KeywordParam` 出現は構文エラーまたは専用の静的診断で拒否する。
- **整形、外部パーサ、および LSP 整合（[src/peg_json.rs](../../src/peg_json.rs), [src/fmt.rs](../../src/fmt.rs), [src/lsp.rs](../../src/lsp.rs)）**：
  - `src/peg_json.rs` の AST 変換に公開種別と外部公開名およびキーワード引数ノードの復号を加える。
  - `src/fmt.rs` は `pub block "price-table" priceTable :: (title :: String = "注意") -> Blocks -> Blocks` を単一スペース区切りでロスレスかつ冪等に整形する。
  - `src/lsp.rs` のセマンティックトークン、アウトライン（`document_symbols`）、ホバー、補完、および定義ジャンプで公開種別と外部公開名およびキーワード引数宣言が正しく表示および追跡されるようにする。

### 2. 型検査規則と互換性規則の整備（`src/typesys.rs`, `src/explain.rs`）

- **公開種別とキーワード引数の静的事前検査（[src/typesys.rs](../../src/typesys.rs)）**：
  - すべての公開宣言において、キーワード引数の既定値式がその引数型と一致することを型検査で検証する。
  - `pub inline`、`pub block`、`pub fn` 以外の宣言（種別なし `pub`、`pub filter`、`pub book` 等）に対するキーワード引数付与は静エラーとする（なお `VisibilitySpec` が `pub(...)` であっても同じ `ExportKind` 規則を適用する）。
  - `pub fn` 宣言のキーワード引数は識別子形式（`[a-z][a-z0-9]*` のみ、文字列キー不可）かつすべての非キーワード位置引数より後ろの位置に限定する。
  - 同一関数宣言内でのキーワード引数名の重複および同一公開種別内での外部公開名の重複を検査する。
  - `.emet` コード内部から当該関数を呼び出す際は、キーワード引数定義を含めて通常の位置引数関数型として型検査および評価できるようにする。
- **診断コード登録（[src/explain.rs](../../src/explain.rs)）**：
  - [ADR 0005](0005-diagnostic-principles-and-explain.md) に従い、非リテラル既定値、引用符キー既定値欠落、および許可されない位置や種別へのキーワード引数付与など原因ごとの診断コードを登録し、`emet explain` で参照可能にする。

### 3. 構造化 `ExportInfo` とコマンド形式呼び出し API（`src/embed.rs`, `src/ffi.rs`, `include/emet.h`, `src/eval.rs`）

`emet` 本体は Golem の IR（Intermediate Representation、中間表現）型名を知らないまま、ホストが `block-command` やインラインコマンドやフィルタを構築および実行できる汎用メタデータと実行境界を提供する。

- **拡張 `ExportInfo` とパラメータ分類（[src/embed.rs](../../src/embed.rs)）**：
  - 既存の `ExportInfo`（`name`、`signature`、`arity`）を保ちつつ、`kind: ExportKind`、`exposed_name: String`（外部名省略時は `name` と同一）、`module_path: String`、`declaration_line: usize`、`params: Vec<ExportParam>`（宣言順のまま `Positional { type_repr }` または `Keyword { name, is_quoted, type_repr, default_value }` を表現）、`return_type: String`、および `effects: Vec<String>` を付与する（合わせて公開 `data` コンストラクタ一覧メタデータも取得可能にする）。
  - `load_project_internal` では `checked.parsed`（または `SourceProvider`）が保持するモジュールソース文字列と `Decl::TypeSig` の開始バイト位置 `span.start` から 1 始まりの `declaration_line` を算出して格納する。
  - 既存の `LoadedProgram::exports(&self) -> &[ExportInfo]` から外部公開名、種別、キーワード既定値、および引数の並び順をそのまま取得できる。
- **コマンド形式呼び出し API（[src/embed.rs](../../src/embed.rs)）**：
  - `CommandCallRequest`（`kind: Option<ExportKind>`、`name: String`、`positional: Vec<Value>`、`keywords: BTreeMap<String, Value>`、`trailing_slots: Vec<Value>`、`config: Option<EvalConfig>`）を受け取る `LoadedProgram::call_command` を追加する。
  - `kind` が `Some(k)` の場合は `export.kind == k` かつ `(export.exposed_name == req.name || export.name == req.name)` に一致する宣言を選び、`kind` が `None` の場合は全公開宣言から名前一致を検索する。一致が 0 件なら未定義コマンドエラー、異なる種別に跨って複数一致が存在する場合は `kind` 指定を求める曖昧さエラーを返す。
  - 引数並びの組み立てでは `ExportInfo::params` を先頭から順に走査し、`ExportParam::Positional` には先頭側から `req.positional` を順に割り当て、消費し終えた残余の位置引数スロットには `req.trailing_slots` を順に割り当てる。`ExportParam::Keyword` には `req.keywords.get(&name)` の値を与え、未指定時は `default_value` を自動補完する。
  - 未知のキーワード引数、位置引数と `trailing_slots` の総数不整合、または型不整合は評価前に明示的エラーとして報告し、展開サイズ制限超過（`E04107`）などの実行時診断には呼び出し対象の `module_path` と `declaration_line` を添えて返す。
- **C ABI 拡張（[src/ffi.rs](../../src/ffi.rs), [include/emet.h](../../include/emet.h)）**：
  - `emet_exports_cbor(program, out_resp_cbor)`：ロード済み `EmetProgram` の全 `ExportInfo` を RFC 8949 CBOR 配列として返す。
  - `emet_call_command_cbor(program, req_cbor_ptr, req_cbor_len, out_resp_cbor)`：CBOR で渡された `kind`、`name`、`args`、`kwargs`、`slots`（または `body`）、および `config` を用いて `call_command` を実行し、戻り値と統計および診断 CBOR を返す（既存関数と同じく `catch_unwind` でパニック捕捉 `-1` を回避し、`emet_buffer_free` で解放する契約を守る）。
  - また、[include/emet.h](../../include/emet.h)（31–72 行の直後）へ両関数の C プロトタイプを追加する。

## 実装しないこと

- `Golem.Inline`、`Golem.Block`、`Inlines`、`Blocks`、および `Varargs` などの Golem 固有型の解釈、予約、または `tett23/golem` 側の `E06104` 意味論 IR バリデーション（Golem 固有型の注入と IR 不変条件検査は引き続き Golem 側の責務とする）。
- `.gm` 独自のマークアップ書式（`@box` や `[wareki 2026]`）自体の `emet` パーサへの取り込み。
- `import` 文における `.` 区切りパス構文（`import Foo.Bar`）の追加（[ADR 0028](0028-empty-import-syntax-and-semantics.md) の `::` 区切りを維持する）。

## 不変条件

- I1: `pub`（または `pub(...)`）の後に続く `inline`、`block`、`filter`、`book`、`fn` の 5 種別語、外部公開名文字列 `"..."`、および型シグネチャ内のキーワード引数 `(name :: Type = literal)` と `("kebab-name" :: Type = literal)` は正しく構文解析かつロスレス冪等整形され、一方で既定値のない `(name :: Type) -> Ret` は既存の依存関数型 `TypeExpr::DepFun` として保持され、通常位置の小文字識別子 `inline`、`block`、`filter`、`book`、`fn` も予約語にならず定義と参照できる。
- I2: キーワード引数の既定値型不一致、引用符キー既定値欠落 `("name" :: Type)`、非リテラル既定値、矢印左辺以外での `KeywordParam` 配置、`pub filter` 等でのキーワード引数付与、および `pub fn` での文字列キーワードまたは末尾以外のキーワード位置はすべて静的エラーとして報告され、`.emet` 内部から呼ぶ場合はキーワード引数も位置引数順の関数型として型検査および評価できる。
- I3: `LoadedProgram::exports` と C ABI の `emet_exports_cbor` は全公開関数の `kind`、`exposed_name`、内部 `name`、`module_path`、キーワード引数と既定値を含む宣言順パラメータ並び、`return_type`、`effects`、および宣言行番号を正確に出力する。
- I4: `LoadedProgram::call_command` および `emet_call_command_cbor` は `kind` と `exposed_name`（または内部名）による一意解決と種別曖昧時の拒否、省略されたキーワード引数への既定値補完、位置引数と残余位置スロット（本体および散文スロット）の宣言順結合、未知キーワードと個数不整合の事前エラー拒否、展開上限（`E04107`）と宣言位置情報の付与、および FFI（Foreign Function Interface、外部関数インタフェース）境界での非 `-1` 応答を保証する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `pub block "price-table" priceTable :: (title :: String = "注意") -> List a -> List a`、依存型 `(n :: Int) -> List a`、および `inline x = x` | すべて構文エラーなしで解析され、`TypeExpr::DepFun` を保ったまま `fmt` の再整形が冪等になる | I1 |
| `("tax" :: Bool)`（引用符キー既定値欠落）、`(tax :: Bool = 123)`（型不一致）、`(tax :: Bool = x + 1)`（非リテラル）、`pub filter f :: (a :: Int = 1) -> Int -> Int` | いずれも既定値および位置規則違反の構文エラーまたは静的エラーとして拒否される | I2 |
| `ExportInfo` と `emet_exports_cbor` へ上記モジュールを読み込み問い合わせ | `kind = Block`、`exposed_name = "price-table"`、`keywords = [{name: "title", default: "注意"}]`、および `declaration_line` が返る | I3 |
| `call_command` / `emet_call_command_cbor` で `name = "price-table"`, `kwargs = {}`, `trailing_slots = [...]`（および一部上書き）を呼ぶ | 未指定時は `"注意"` が補完され、指定時は上書き値で評価され、未知キーまたは `kind` 曖昧時はエラーが返る | I4 |

## 受けいれ条件

- A1: `src/syntax.rs`、`src/peg_json.rs`、`src/fmt.rs`、`src/lsp.rs`、`src/typesys.rs`、および `src/explain.rs` が公開種別宣言（`inline`、`block`、`filter`、`book`、`fn`）、外部公開名文字列、既存の依存関数型 `TypeExpr::DepFun` と共存するキーワード引数構文、文脈識別子互換、および静的規則を実装し、既存の全構文、型検査、整形、および LSP テストと整合する。
- A2: `src/embed.rs`、`src/eval.rs`、`src/ffi.rs`、および `include/emet.h` に拡張 `ExportInfo`、`LoadedProgram::call_command`、`emet_exports_cbor`、および `emet_call_command_cbor` が実装され、`HostModuleSpec` で Golem 相当の不透明型と効果ハンドラを与えた `block-command` 風呼び出し（位置引数、キーワード既定値補完、残余本体スロット、および展開上限 `E04107` 保護）が C ABI 経由を含めて動作する。
- A3: [docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が更新され、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルド（[Cargo.toml](../../Cargo.toml) 依存は `mimoid` のみ）がすべて通過する。

## テスト設計

- 統合テスト `tests/adr0032.rs` で次の識別子名のテストを実装し、あわせて手動および CI 検査を実行する。
  - `adr0032_i1_export_kinds_exposed_names_keyword_syntax_and_non_reserved_idents`（5 種別語、外部名文字列、既存 `DepFun` と共存するキーワード引数構文、`fmt` 冪等性、および通常識別子 `inline`/`block`/`filter`/`book`/`fn` の共存を検証）
  - `adr0032_i2_keyword_default_typecheck_positions_and_internal_emet_calls`（既定値型チェック、引用符キー既定値欠落や非リテラル既定値や誤位置の拒否、`pub filter` 制約、および `.emet` 内からの位置引数呼び出しを検証）
  - `adr0032_i3_exports_metadata_and_c_abi_exports_cbor_complete`（`LoadedProgram::exports` および `emet_exports_cbor` が種別、外部名、省略時の内部名補完、キーワード既定値、エフェクト、および 1 始まり宣言行番号を正確に返すことを検証）
  - `adr0032_i4_call_command_defaults_override_body_slots_and_unknown_key_errors`（`call_command` および `emet_call_command_cbor` による既定値補完、上書き、本体および末尾スロット受け渡し、未知キーや曖昧種別の拒否、`E04107` と宣言位置情報、ならびに FFI 非 `-1` 返却を検証）
  - `adr0032_a1_syntax_peg_fmt_lsp_and_diagnostics_integrated`（LSP のトークン、アウトライン、ホバー、定義ジャンプと `peg_json` 変換および `emet explain` の整合を検証）
  - `adr0032_a2_host_module_block_command_end_to_end_via_c_abi`（`HostModuleSpec` で不透明ブロック型、インライン型、ホスト関数、およびエフェクトを注入し、`pub block`、`pub inline`、および `pub filter` 関数を `emet_call_command_cbor` で実行する結合テストを検証）
  - `adr0032_a3_docs_specs_readme_roadmap_and_full_ci_synced`（[docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の整合と静的 `musl` 契約を検証。合わせて `cargo test --locked --all-targets` 通過を確認）

## トレードオフ

- **5 種別語の文脈修飾化と汎用属性構文の対比**：任意の属性名 `@export(kind=...)` を新設する案もあるが、Golem の実在 `.emet` コード（`pub block box :: ...` や `pub inline wareki :: ...`）との構文互換性を保ちつつ予約語衝突を避けるため、`pub` 直後の文脈判定を選ぶ。将来別の種別を追加する際は文脈リストへの 1 語追加で拡張できる。
- **独立した `emet_exports_cbor` と `emet_call_command_cbor` の追加**：既存 `emet_load_memory_project` および `emet_call_cbor` の返却スキーマを破壊変更せず C ABI に 2 関数を追加するため、`include/emet.h` の関数数は増えるが既存の `ADR 0024` / `ADR 0025` 利用者との後方互換性を完全に保てる。

## 参考文献

- `tett23/golem` `docs/adr/0122-block-commands-in-plugins.md`、`docs/adr/0162-calling-emet-functions-from-gm.md`、`docs/golem-emet/specifications.md`（67–86 行）、`modules/golem-emet/src/Golem/Emet/{Check,Gm}.hs`
- `tett23/golem` `examples/driver/emet-samples/fn/{blocks,dates,filters,numbers,text,xsampa}.emet`
