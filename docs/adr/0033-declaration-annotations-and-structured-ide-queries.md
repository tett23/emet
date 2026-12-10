# ADR 0033: 汎用宣言注釈構文 `@name(...)`、公開シグネチャ構造、および取り込み一覧の IDE 問い合わせ拡張

Status: accepted-pending

## 文脈

組版システム `tett23/golem`（`tett23/golem` ADR 0659）は、従来の自前 Haskell 実装を `tett23/emet` の静的ライブラリおよび C ABI（Application Binary Interface）埋め込みへ置き換える方針を採り、`.gm` から呼び出す関数の命令種別、引用符付き外部公開名、およびキーワード引数の既定値を Golem 固有キーワードではなく `emet` の汎用注釈で記述することを求めた（P2）。
あわせて、`golem` パッケージの prelude（`import golem::types::*` 等）を利用者ソースの末尾へ自動付与するかどうかを判定するため、ならびに `.gm` からの呼び出し型検査のため、ファイルの `import` 一覧と公開関数の構造化された型およびエフェクト情報を C ABI の IDE（Integrated Development Environment、統合開発環境）問い合わせから取得できる必要がある（P7）。

先に採択待ちとして起草した [ADR 0032](0032-host-command-exports-and-keyword-args.md) は `pub inline` や `pub block` のような Golem 固有の文脈種別語およびキーワード引数構文を言語本体へ追加する設計であった。
しかし、[ADR 0001](0001-language-core-syntax-and-evaluation.md) が定める汎用言語の独立性を保つため、本 ADR により [ADR 0032](0032-host-command-exports-and-keyword-args.md) を置換（`superseded`）し、Golem 固有語を一切言語核へ持ち込まない汎用宣言注釈構文 `@ident(...)` と構造化メタデータ問い合わせ API を定める。

## 調査した事項

現行 `emet`（`bd2498b`）の字句解析、構文解析、整形、LSP（Language Server Protocol）、および C ABI を調査し、次の事実を確かめた。

- **汎用注釈トークン `@` および `Decl::Import` の現状（[src/syntax.rs](../../src/syntax.rs)、[src/fmt.rs](../../src/fmt.rs)、[src/lsp.rs](../../src/lsp.rs)、[src/peg_json.rs](../../src/peg_json.rs)）**：
  - [src/syntax.rs](../../src/syntax.rs) の `TokKind`（548–593 行）および `lex`（878–919 行）は `@` を解釈せず、`E01009`（`unexpected character`）を報告する。
  - `LosslessTokKind`（1355–1373 行）および `scan_lossless_tokens`（1561–1605 行）は `@` を `LosslessTokKind::Other("@")` と扱い、[src/fmt.rs](../../src/fmt.rs) の `needs_space`（1107–1165 行）は `@` 直後へ空白を挿入する規則になっている。
  - 既存の `tests/`、`docs/`、`stdlib/` には `.emet` 構文としての `@` 利用は存在しない。
  - `Decl` AST（Abstract Syntax Tree、抽象構文木、[src/syntax.rs](../../src/syntax.rs) 154–203 行）は注釈フィールドを持たず、`parse_top_decl`（1909–2067 行）は `parse_visibility`（1921 行）の直後に宣言キーワードや小文字識別子を期待する。さらに `Decl::Import`（155–159、1938–1958 行）および [src/peg_json.rs](../../src/peg_json.rs)（1734–1748 行）は `::*` と `::{...}` の項目区分を捨てて `empty: bool` のみ保持している。
  - [src/lsp.rs](../../src/lsp.rs) の `find_ident_span_in_tokens`（5293–5338 行）および `find_ident_span_in`（5340–5380 行）は `pub(...)` のみスキップしており、宣言先頭に注釈が付くと宣言識別子位置の検出に影響する。
- **IDE 問い合わせおよび公開メタデータの現状（[src/ffi.rs](../../src/ffi.rs)、[src/embed.rs](../../src/embed.rs)、[include/emet.h](../../include/emet.h)）**：
  - `emet_ide_query_cbor`（[src/ffi.rs](../../src/ffi.rs) 519–574 行、[include/emet.h](../../include/emet.h) 65–70 行）が呼ぶ `dispatch_ide_query`（552、603–708 行）は `format`、`lint`、`semantic_tokens`、`document_symbols`、`hover`、`definition`、`type_definition`、`references`、`completions`、`rename`、および `code_actions` のみを受け付け、`&EmetEngine` を受け取らないため登録済み `host_modules` を参照できない。
  - `ExportInfo`（[src/embed.rs](../../src/embed.rs) 189–193 行）は `name` と `signature` の 2 つの文字列および `arity` の 1 つの数値の計 3 フィールドのみを持ち、引数ごとの型構造、戻り値型、エフェクト一覧、および宣言注釈を持たない。

## 実装すること

### 1. 汎用宣言注釈構文 `@ident` および `@ident(...)` と `Decl::Import` 項目保持（`src/syntax.rs`, `src/peg_json.rs`, `src/fmt.rs`, `src/lsp.rs`）

- **字句および構文解析（[src/syntax.rs](../../src/syntax.rs)）**：
  - `TokKind::At` および `LosslessTokKind::At` を追加し、トップレベル宣言 `Decl`（`TypeSig`、`FunEq`、`Data`、`TypeAlias`、`Class`、`Instance`、`Effect`、`Import`、`Default`）の直前に 0 個以上の宣言注釈 `Annotation` を前置できるようにする。
  - 注釈の形は `@<ident>` または `@<ident>(<arg>, ...)` とする。`<ident>` は `@` の直後に空白なしで続く通常の識別子字句 `TokKind::Lower`（先頭は `[a-z_]`、後続は `[a-zA-Z0-9_']`）のみを受理し、数字始まり（`@123`）、大文字始まり（`@Foo`）、予約キーワード（`@data`、`@import` 等）、および `@` と識別子の間の空白は構文エラー `E01009` で拒否する。
  - 複数の注釈を宣言の上に縦に積めるようにし、各注釈終端後の改行は宣言区切りではなく後続注釈および本体宣言へ継続する `Nl` 扱いとする。
  - 注釈引数 `<arg>` は位置引数 `<val>` またはキーワード引数 `<key> = <val>`（`key` は識別子 `TokKind::Lower` または文字列リテラル `TokKind::String`）を受理する。`<val>` は識別子、整数、単項負数、有理数、文字列、文字、真偽値 `True` と `False`、シンボル、ユニット `()`、要素のリスト `[...]`、およびタプル `(...)` を表す `AnnotationValue` として解析する。
  - 括弧の閉じ忘れ、注釈後の宣言本体の欠落、ならびにトップレベル宣言以外の式内部や型式内部への `@` 配置はすべて既存の構文エラーコード `E01009` で拒否する。
  - 同じ宣言の `TypeSig` と対応する `FunEq` の双方に注釈が付いた場合は、`TypeSig` 側の注釈列の後ろへ `FunEq` 側の注釈列をソース登場順で結合して `ExportInfo` と IDE 問い合わせへ渡す（重複除去は行わず、複数節 `FunEq` が並んだ場合も出現順に結合する）。
  - 言語本体（`src/typesys.rs`、`src/eval.rs`、`src/compiler/`）は注釈の名前の集合や引数の意味を解釈せず、意味論や予約語を一切追加しない。
  - あわせて `Decl::Import`（[src/syntax.rs](../../src/syntax.rs) 155–159 行）へ `items: ImportItems`（`Module`、`All`、`Named(Vec<String>)`、`Empty`）を保持させ、`import M`、`import M::*`、`import M::{a, b}`、および `import M ()` を構文 AST 上で厳密に区別する。
- **外部パーサ、フォーマッタ、および LSP 整合（[src/peg_json.rs](../../src/peg_json.rs), [src/fmt.rs](../../src/fmt.rs), [src/lsp.rs](../../src/lsp.rs)）**：
  - [src/peg_json.rs](../../src/peg_json.rs) の `convert_decl`（1723–1909 行）で注釈配列復号および `Decl::Import` の `items` 復号に対応する。
  - [src/fmt.rs](../../src/fmt.rs) は `@` と `ident` の間および `ident` と `(` の間に空白を入れず、引数間の `, ` と `=` 前後の単一空白を保ち、各注釈を宣言直前の独立行としてロスレスかつ冪等に整形する。
  - [src/lsp.rs](../../src/lsp.rs) では `@` と注釈名をセマンティックトークンへ出力し、`is_type_sig_colon_at`（1439–1450 行）、`collect_decl_ident_spans_cached`（1485–1579 行）、`find_ident_span_in_tokens`（5293–5338 行）、および `find_ident_span_in`（5340–5380 行）が先頭 `@ident(...)` をスキップして本体宣言名を正確に特定できるようにする。

### 2. 構造化 `ExportInfo`、公開注釈、および取り込み一覧の IDE 問い合わせ拡張（`src/embed.rs`, `src/ffi.rs`）

- **構造化メタデータ型と JSON/CBOR スキーマ（[src/embed.rs](../../src/embed.rs)）**：
  - `AnnotationArg { key: Option<String>, key_quoted: bool, value: AnnotationValue }`、`AnnotationInfo { name: String, args: Vec<AnnotationArg> }`、および再帰型表現 `TypeStruct` を定義する。
  - `AnnotationValue` の CBOR（Concise Binary Object Representation、RFC 8949）符号化は `src/ffi.rs` の既存値変換規約（整数、文字列、真偽、およびリストは素の値、負整数、過大整数、有理数、文字、シンボル、識別子、タプル、およびユニットはそれぞれ `{"$int": ...}`、`{"$rat": ...}`、`{"$char": ...}`、`{"$symbol": ...}`、`{"$ident": ...}`、`{"$tuple": [...]}`、`null`）に従う。
  - `TypeStruct` は CBOR マップ `{"kind": ...}` として構築する。取りうる `kind` は `"unit"`、`"con"`（`name`, `args`）、`"qual_con"`（`module`, `name`, `args`）、`"var"`（`name`）、`"list"`（`elem`）、`"tuple"`（`elems`）、`"arrow"`（`param`, `ret`, `effects`, `open_row`）、および `"app"`（`head`, `args`）とする。
  - 既存の `ExportInfo`（`name`、`signature`、`arity`）を保ちつつ、`visibility: String`、`annotations: Vec<AnnotationInfo>`、`params: Vec<TypeStruct>`、`return_type: TypeStruct`、`effects: Vec<String>`、`open_row: Option<String>`（開放エフェクト行変数名、閉じている場合は `None`）、および `declaration_line: usize` を付与する。また `IdeDocumentSymbol` に `annotations: Vec<AnnotationInfo>` フィールドを追加する。
- **C ABI IDE 問い合わせ（[src/ffi.rs](../../src/ffi.rs) `emet_ide_query_cbor` 519–574 行および `dispatch_ide_query` 603–708 行）**：
  - `dispatch_ide_query` へ `&eng.inner`（`&EmbedEngine`）を渡し、`engine` に登録済みの `host_modules` を参照してプロジェクト型検査を実行できるようにする。
  - `emet_ide_query_cbor` に次の 3 つの `kind` を追加する。
    1. `"annotations"`：指定ファイル（`files` マップと `file`、または単独 `source`）の全宣言に付いた注釈一覧 `[{"declaration_kind": ..., "declaration_name": ..., "visibility": ..., "line": ..., "annotations": [...]}]` を CBOR 配列で返す。
    2. `"exports"`：指定ファイル内の全公開宣言から `ExportInfo` 配列を返す。`files` マップ指定時は登録済み `host_modules` を含む型検査で解決済み `Scheme` から型とエフェクトを構築し、型エラーや単一未解決ソース時は対象宣言の `Decl::TypeSig` 構文から `TypeStruct` を構築したうえで返却マップ内に `"diagnostics"` 配列を含めて通知する契約とする（返却のトップ `result` は `{"exports": [...], "diagnostics": [...]}` とする）。
    3. `"imports"`：指定ファイルの全 `import` 宣言を宣言順の CBOR 配列で返す。各要素は `target_kind`（`"module"` または `"relative"`）、`module_path`（`"module"` 時は文字列配列 `"["golem", "types"]"` 相当、`"relative"` 時は `null`）、`relative_path`（`"relative"` 時は文字列、`"module"` 時は `null`）、`raw_target`（文字列）、`items`（`"all"`、`"module"`、`"empty"`、または `{"named": [...]}`）、`empty`（真偽値）、`visibility`（文字列）、および `line`（整数）とする。
  - 合わせて `"document_symbols"` の結果要素にも `"annotations"` 配列を出力する。

## 実装しないこと

- `inline`、`block`、`filter`、`book`、`fn` などの Golem 固有修飾語や意味論の `emet` 言語核への追加（`ADR 0032` で予定していた固有構文と `emet_call_command_cbor` は導入せず、本 ADR で `ADR 0032` を置き換える）。
- 注釈の妥当性（特定の注釈キーが必須か、特定の型と組む必要があるか）の `emet` 側での検証（意味解釈と検証はホストの責務とする）。
- `emet.h` 既存 C 関数の関数一覧や既存 `kind` スキーマの破壊変更。

## 不変条件

- I1: 任意のトップレベル宣言の前に付した `@ident` および `@ident(...)`（複数行積載、引用符付きキー `kebab` 含む各種リテラル値、位置および `key = value` 引数）は `E01009` にならず構文解析およびロスレス冪等整形され、同時に通常識別子 `inline`、`block`、`filter`、`book`、`fn` および `@` を含まない既存全構文は不変である。
- I2: `emet` の型検査器と評価器は注釈の意味や未定義の注釈名によってエラーを出さず、注釈が宣言位置で構文上不正（単独の `@`、`@123`、`@Upper`、`@data`、空白挟み `@ f`、括弧欠落、式内部の `@`、後続宣言なし）のときだけ `E01009` 構文エラーを報告する。
- I3: `emet_ide_query_cbor` の `"annotations"` および `"exports"` 問い合わせは、`TypeSig` と `FunEq` 上の注釈を入力順かつ型付き `AnnotationValue` CBOR で返し、さらに `"exports"` は `engine` の `host_modules` を反映した引数 `TypeStruct` 配列、戻り値 `TypeStruct`、エフェクト一覧、`open_row`、および `diagnostics` を返す。
- I4: `emet_ide_query_cbor` の `"imports"` 問い合わせは、`import golem::inline`、`import golem::types::*`、`import m::{a, b}`、`import golem::prelude ()`、および `import "./a.emet"` の全形式を `target_kind`、`module_path` / `relative_path`、および `items` で区別可能な構造化 CBOR 配列として返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `@cmd("block", "price-table", title = "注意")` を付けた `pub f :: Int -> Int` と無印 `inline x = x` | 両方が構文解析と型検査を通過し、`fmt` 再整形が冪等かつ `@cmd` に余分な空白が入らない | I1, I2 |
| 単独の `@`、`@123`、`@Upper`、`@ f`、`@bad(`、および関数式内部の `f x = @a x` | いずれも `E01009` 構文エラーとして拒否される | I2 |
| `host_modules` 付き `EmetEngine` へ `"annotations"` と `"exports"` を問い合わせ（`<|HostEff \| e>` 付き関数含む） | `@cmd` 引数構造、`params` と `return_type` の `TypeStruct`、`HostEff` と `open_row: "e"` が返る | I3 |
| `import golem::types::*`、`import golem::inline`、`import m::{x}`、`import golem::prelude ()`、`import "./sub.emet"` への `"imports"` | 5 件すべての `target_kind`、`module_path`/`relative_path`、`items`、および `empty` が正確に返る | I4 |

## 受けいれ条件

- A1: `src/syntax.rs`、`src/peg_json.rs`、`src/fmt.rs`、および `src/lsp.rs` が宣言注釈 `@ident(...)` と `Decl::Import` の `ImportItems` 保持、整形、および LSP 対応を実装し、既存の全構文、整形、および LSP テストと共存する。
- A2: `src/embed.rs` および `src/ffi.rs` が `engine` のホスト定義を反映した `"annotations"`、`"exports"`、および `"imports"` の IDE 問い合わせと `document_symbols` 注釈を CBOR 構造で返し、判定 P2 および P7 を満たす。
- A3: [ADR 0032](0032-host-command-exports-and-keyword-args.md) のステータスを本 ADR による置換（`superseded`）へ更新し、[docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) を整合させ、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` 契約を通過する。

## テスト設計

- 統合テスト `tests/adr0033.rs` で次の識別子名テストを実装する。
  - `adr0033_i1_annotation_syntax_parsing_stacking_and_idempotent_fmt`（単独および複数積載、各種リテラル、引用符付きキー、`TypeSig` と `FunEq` 結合順の解析と `fmt` 冪等性、および通常識別子 `inline`/`block` 不変性を検証）
  - `adr0033_i2_annotation_agnostic_semantics_and_invalid_placement_rejects`（未定義 `@unknown(...)` 許容と、`@123`/`@Upper`/`@data`/空白/式内 `@` の `E01009` 拒否を検証）
  - `adr0033_i3_ide_query_annotations_and_structured_exports_cbor`（`host_modules` を持つ `EmetEngine` に対する `"annotations"` と `"exports"` が注釈、`TypeStruct`、エフェクト、`open_row`、および `diagnostics` を返すことを検証）
  - `adr0033_i4_ide_query_imports_all_forms_cbor`（`"imports"` がモジュール、glob、名前指定、空 `()`、および相対パスの各形式を正確に構造化返却することを検証）
  - `adr0033_a1_syntax_peg_fmt_and_lsp_declaration_spans_consistent`（`peg_json`、`fmt`、および LSP のセマンティックトークン、ホバー、定義位置、`document_symbols` 注釈の整合を検証）
  - `adr0033_a2_p2_and_p7_host_workflow_end_to_end_via_cbor`（`.emet` の prelude 判定と注釈コマンド抽出を C ABI 経由のみで再現する結合テストを検証）
  - `adr0033_a3_docs_specs_readme_and_adr0032_superseded_synced`（`ADR 0032` 置換記録と仕様書、README、および `musl` 契約の整合を検証）

## トレードオフ

- **注釈引数での任意式制限と `AnnotationValue`**：完全な式 `Expr` を許容すると `fmt` や IDE クエリから値を取り出す際に式評価が必要になり結合度が上がるため、リテラル、識別子、リスト、タプル、および `key = value` へ絞った構造体値で表す。
- **`dispatch_ide_query` への `&EmbedEngine` 受け渡し**：従来のステートレスな構文および通常プロジェクト検査に加えて `EmetEngine` 登録済みの `host_modules` を `"exports"` 型解決で利用できるようになり、P1 で登録したホスト型を含む関数の型構造を C ABI から直接取得できる。

## 参考文献

- [ADR 0032: ホスト公開種別宣言、キーワード引数、およびコマンド形式呼び出し API の導入](0032-host-command-exports-and-keyword-args.md)（本 ADR により置換対象）
- `tett23/golem` `docs/adr/0659-embed-tett23-emet.md`（P2、P7）
