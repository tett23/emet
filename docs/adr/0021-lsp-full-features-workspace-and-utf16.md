# ADR 0021: LSP の全機能実装とワークスペース解決および UTF-16 位置整合

Status: accepted-pending

## 文脈

[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) および [CLI 仕様提案](../research/cli-specification-proposal.md) は、`emet lsp`（LSP: Language Server Protocol サーバー）について、`parsedPrefix` 構文エラー復旧を用いた診断、セマンティックハイライト、階層アウトライン、定義と型定義への移動、参照検索、スコープ対応リネーム、補完、コード整形連携、局所変数の型ホバー、およびコードアクションを提供することを掲げている。
[src/lsp.rs](../../src/lsp.rs) には JSON-RPC 2.0 通信と単一ファイル向けの最小限の土台がすでに実装されているものの、機能群とマルチモジュール対応の多くが簡略化または未実装のままである。
そこで、[ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md) のフォーマッタおよび [ADR 0020](0020-scope-resolved-linter-and-package-analysis.md) の共通スコープ解決基盤を前提として、未実装機能と位置エンコーディングの欠陥を一貫して完成させるため本 ADR を起票する（採択時に [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) への補足関係を記録する）。

## 調査した事項

- [src/lsp.rs](../../src/lsp.rs#L138-L150) の `initialize` 応答は `textDocumentSync: 1`、`hoverProvider`、`definitionProvider`、`documentSymbolProvider`、`renameProvider`、および `codeActionProvider` だけを返し、`semanticTokensProvider`、`referencesProvider`、`typeDefinitionProvider`、`completionProvider`、`documentFormattingProvider`、および `prepareRename` を一切持たない。
- [src/lsp.rs](../../src/lsp.rs#L547-L554) の `offset_to_line_col` と [src/lsp.rs](../../src/lsp.rs#L565-L575) の `word_at_position` は行内の列位置を Unicode スカラー値数（`chars().count()`）で数えており、LSP 標準既定の UTF-16 コード単位（`len_utf16`）と一致しないため、サロゲートペアを含む行で位置がずれる。
- [src/lsp.rs](../../src/lsp.rs#L578-L597) の `extract_word_around` は ASCII 英数字とアンダースコアとアポストロフィだけを語と見なすため、モジュール修飾名（`Mod::fn`）やフィールド名や非 ASCII 識別子を切り出せない。
- [src/lsp.rs](../../src/lsp.rs#L72-L103) の `top_level_decl_boundaries` は括弧の深さを単純にバイト単位で数えており、コメントや文字列や文字リテラルに含まれる括弧を読み飛ばさないため、コメント内に括弧があると `parsedPrefix` 復旧が途中で止まる。
- [src/lsp.rs](../../src/lsp.rs#L174-L192) および [src/lsp.rs](../../src/lsp.rs#L246-L270) は増分編集（`contentChanges` の `range` パッチ）や文書 `version` 管理を行わず、更新時にも単一ファイル用の `lint_source` しか呼ばないため、`emet.toml` プロジェクトの他モジュールを開いている編集バッファやディスク上の依存モジュールと統合されていない。
- [src/lsp.rs](../../src/lsp.rs#L272-L351) の `handle_hover` と `handle_definition` は現在ファイルの最上位宣言配列を線形検索するだけであり、型推論のみの関数シグネチャ、仮引数、パターン変数、`where` 束縛、構築子、レコードフィールド、型クラスメソッド、エフェクト操作、および他モジュールからのインポート先を表示または追跡できない。
- [src/lsp.rs](../../src/lsp.rs#L435-L460) の `document_symbols_json` は `TypeSig`、`Import`、`Instance` を飛ばし、複数等式を重複出力し、`children`（`where` 束縛、構築子、フィールド、メソッド）を返さず、`selectionRange` に識別子名ではなく宣言全体の範囲を返している。
- [src/lsp.rs](../../src/lsp.rs#L353-L387) の `handle_rename` はスコープ解決を使わず `find_ident_occurrences` でファイル内の同一綴りを無差別に置換し、新名称の妥当性検査や衝突検査および複数モジュール跨ぎの変更を行わない。
- [src/lsp.rs](../../src/lsp.rs#L389-L432) の `handle_code_action` は要求 `range` と `context.only` を無視して `E07101` と `E02109` だけを削除しており、`E07102`（未使用パターン変数）への `_` 接頭辞クイックフィックス（`tett23/golem ADR 0555` 相当）を持たない。

## 実装すること

1. **UTF-16 位置変換と通信および `parsedPrefix` 復旧の堅牢化と形式検証（`formal/LspUtf16.lean`）**：
   - LSP 仕様既定の `positionEncoding: "utf-16"` に準拠し、改行（`\n` および `\r\n`）およびサロゲートペアを含む任意の UTF-8 テキストについて、`utf8_offset_to_lsp_pos` と `lsp_pos_to_utf8_offset` を `char::len_utf16` ベースで正確に実装する。
   - `textDocumentSync` を `openClose: true`、`change: 2`（Incremental）、および `save: true` に拡張し、複数アイテムからなる増分 `contentChanges` パッチと文書 `version` 番号を正しく維持する（`range` なしの全文置換も互換受理する）。
   - `top_level_decl_boundaries` で `--` 行コメントおよび文字列と文字リテラル内の括弧を読み飛ばし、`recover_parsed_prefix` がコメント中の括弧で誤作動しないようにする。
   - `read_lsp_frame` は大文字小文字を区別せず `Content-Length` ヘッダを解析し、過大フレームを制限（`MAX_LSP_FRAME_BYTES`、例として 16 MiB）し、不正 JSON に対してサイレント無視ではなく `-32700`（Parse error）を返す。
   - `formal/LspUtf16.lean`（Lean 4 v4.7.0、`sorry` および `admit` ゼロ）を追加し、有効なスカラー列上での UTF-8 バイト位置と UTF-16 コード単位位置の単調性と往復対応を証明する。
2. **ワークスペース共有状態および型推論スナップショットの統合（[src/lsp.rs](../../src/lsp.rs)、[src/typesys.rs](../../src/typesys.rs)）**：
   - 開いているバッファ群（`self.docs`）をオーバーレイとし、ディスク上の `emet.toml` プロジェクト解決（[resolve_project_from_dir](../../src/module.rs#L596)）および `std::*` と統合したワークスペース解析状態を構築し、編集に応じて現在ファイルおよび依存元開バッファの `publishDiagnostics` を更新する。
   - [TypeCheckArtifacts](../../src/typesys.rs#L858-L861) を拡張し、最上位関数の推論済みシグネチャおよび局所束縛（等式仮引数、`case` パターン、`where` 束縛、`handle` 節変数）の位置付き推論型を記録できるようにする。
   - 位置ずれによる誤った局所型表示を防ぐため（`tett23/golem ADR 0170`）、局所変数の位置引きホバーと型定義ジャンプは最後に型検査が通ったテキスト内容（`last_checked_text`）と現行テキストが一致するときだけ有効とする。
3. **セマンティックトークン、階層アウトライン、コード整形連携、および補完**：
   - `textDocument/semanticTokens/full` を実装し、コメント、キーワード、宣言および参照の関数、仮引数、変数、型、型変数、列挙要素（構築子）、名前空間、プロパティ（レコードフィールド）、文字列、数値、演算子、および効果マクロを含む凡例を宣言して、解析不能時でも `parsedPrefix` 範囲のトークンを UTF-16 相対 5 整数組として返す（複数行コメントや文字列は行ごとに分割する）。
   - `textDocument/documentSymbol` は `TypeSig` と対応 `FunEq` を一つの `Function` シンボルへ統合してシグネチャを `detail` へ格納し、子の `where` 束縛（関数または変数）、`Data`（1 個のレコード構築子なら `Struct`、複数なら `Enum` と子の `EnumMember` および `Field`）、`Class`（子の `Method`）、`Effect`（子の操作）、`Instance`、`TypeAlias`、および `Import`（`Module`）を返し、各 `selectionRange` を識別子名の正確な範囲に設定する。
   - `textDocument/formatting` を実装して [ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md) の `format_source` へ接続し、差分がある場合は文書全体の置換 `TextEdit` を返し、すでに整形済みなら空配列を、構文エラー時は編集配列を返さず安全に応答する。
   - `textDocument/completion` を実装し、カーソル行末尾切り落としまたはプレースホルダ補填による部分解析復元を行いながら、スコープ内の局所変数と `where` 束縛、現在のファイルの宣言、インポートしたモジュールの公開シンボル（非修飾および `Mod::` 修飾）、構築子とフィールド、`std::` モジュール名、エフェクト名、およびキーワードを補完する。
4. **ホバー、定義、型定義、参照検索、スコープ対応リネーム、およびコードアクション**：
   - `textDocument/hover` で、局所変数および `where` の推論型、シグネチャ省略関数の推論型、明示的 `TypeSig`、データ型、構築子、フィールド、型クラス、エフェクト、ならびに他モジュールと `std::` の定義を表示する。
   - `textDocument/definition` は [ADR 0020](0020-scope-resolved-linter-and-package-analysis.md) のスコープ解決を用いて局所束縛、最上位宣言（シグネチャと等式の両方または宣言位置）、構築子、フィールド、メソッド、エフェクト操作、および他モジュールまたは `import` 先ファイルへジャンプする。
   - `textDocument/typeDefinition` は、対象の名前が持つ宣言型または推論型に含まれる型名（`data`、`type`、`class`、`effect`）の定義箇所（インポート元を含む）を返す。
   - `textDocument/references` は、スコープ解決で同じ対象を指す全出現を開バッファおよびインポート関連ファイルから集め、`context.includeDeclaration` に従って宣言箇所を含めるか除外する。
   - `textDocument/prepareRename` と `textDocument/rename` は、組み込み名やキーワードやリテラルを拒否し、局所名の改名範囲をその関数内に限定し、公開最上位名の改名ではワークスペース内のインポート元ファイルも含めた単一 `WorkspaceEdit` を生成する。
   - 改名前に `newName` が有効な識別子規則（小文字系と大文字系の別、予約語除外）と同一スコープ衝突およびシャドーイング衝突（`E02104` / `E02108`）を満たさない場合は改名を行わず JSON-RPC エラー（`-32602`）を返す。
   - `textDocument/codeAction` は要求の `range` と `context.only`（`quickfix` 等）を尊重し、現行テキストで有効性を再検証した上で、`E07102`（診断ありとカーソル範囲直接選択の双方）に対して同じパターン内で名前衝突しない場合に `_<name>` への置換クイックフィックスを返し、`E07101` および `E02109` については行末改行を含めて安全に削除する編集を返す。

## 実装しないこと

- 外部クレート依存や独立デーモンまたはファイル監視プロセスの常駐。
- `textDocument/semanticTokens/full/delta` および自動一括修正（`source.fixAll`）。
- 未検査ファイル上での古いオフセットに基づく局所型ホバーの推測返却。

## 不変条件

- I1: サロゲートペア（例として絵文字）および複数行入力を含む全テキストに対し、`utf8_offset_to_lsp_pos` と `lsp_pos_to_utf8_offset` は UTF-16 コード単位で定義される位置を正確に往復変換し、`formal/LspUtf16.lean` が対応する境界と単調性を `sorry` なしで証明する。
- I2: `textDocument/rename` は対象識別子のレキシカルスコープ（局所または最上位とインポート関連ファイル）外の同名識別子を決して書き換えず、不正な識別子、予約語、組み込み名、または衝突を引き起こす `newName` を変更ゼロで拒否する。
- I3: 構文エラーを含む編集中バッファであっても、コメントや文字列中の括弧に阻害されずに `parsedPrefix` 範囲の `semanticTokens`、`documentSymbol`、`definition`、および `completion` が応答を返す。
- I4: `emet.toml` プロジェクト内の開バッファを変更すると、同一プロジェクトのインポート元またはインポート先を含む診断、`definition`、`typeDefinition`、`references`、`hover`、`formatting`、`codeAction`（`E07102` の `_` 接頭辞修正を含む）、およびインポート横断リネームが最新のバッファ内容を優先して一貫動作する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 先頭に絵文字を含む行の識別子に対する hover と semanticTokens | UTF-16 コード単位 2 つ分のずれがなく正しい列位置で応答する | I1 |
| 同名の仮引数 `x` を持つ二つの関数の一方で `x` を `y` へリネーム | 他方の関数の `x` は一切変わらず、予約語 `where` や衝突名にはエラーを返す | I2 |
| コメント内に `-- (` があり末尾に未完式があるソース | `parsedPrefix` が直前の有効宣言までを復旧しトークン色付けとアウトラインを返す | I3 |
| 未使用引数 `unused` に対する `codeAction` と他モジュールシンボルへの `definition` / `references` / `formatting` | `_unused` 置換案、跨ファイル位置、および整形式編集が返り、パターン内 `_unused` 重複時は候補を出さない | I4 |

## 受けいれ条件

- A1: `initialize` が全機能（`semanticTokensProvider`、`referencesProvider`、`typeDefinitionProvider`、`completionProvider`、`documentFormattingProvider`、`prepareProvider`、増分 `textDocumentSync: 2`）を宣言し、JSON-RPC `--stdio` 結合テストが通る。
- A2: 局所推論型ホバー、階層シンボル、`parsedPrefix` 復旧下でのハイライトと補完、スコープ対応と複数ファイル横断リネーム、および `E07102` コードアクションの回帰テストと境界テストが通る。
- A3: `lean formal/LspUtf16.lean` が `sorry` なしで通過し、[formal-verification-models.md](../research/formal-verification-models.md) が更新され、`cargo test --locked --all-targets` および `cargo clippy --all-targets -- -D warnings` が通る。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0021 I1: UTF16位置変換と増分同期がサロゲートペアとCRLFで正確かつLeanモデルが通る`
  - `ADR 0021 I2: スコープ対応リネームが別関数の同名識別子を保護し不正名と衝突を拒否する`
  - `ADR 0021 I3: コメント内括弧下のparsedPrefix復旧とsemanticTokensおよびoutlineおよびcompletionが動作する`
  - `ADR 0021 I4: ワークスペース跨ファイル参照と型定義と局所ホバーと整形とE07102アクションが動作する`
  - `ADR 0021 A1: initialize全機能広告とJSON_RPC_stdio全リクエスト結合テストが通過する`
  - `ADR 0021 A2: 古い検査スナップショット時の局所型非表示と準備リネーム拒否テストが通過する`
  - `ADR 0021 A3: formal_LspUtf16検証とclippyおよび全テストスイートが通過する`

## トレードオフ

- 複数ファイル構成と型推論成果物の保持により単一ファイル編集時よりメモリ保持量は増えるが、ワークスペース規模に対して設計上十分小さく、他モジュールを巻き込んだ定義移動、参照検索、およびリネームの一貫性をエディタの保存前編集まで含めて保証できる。
- LSP 機能仕様の確定を待って 3 本目の ADR へ分離したことで [ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md) のフォーマッタと [ADR 0020](0020-scope-resolved-linter-and-package-analysis.md) のスコープ解決器を前提として明示でき、実装粒度を保てる。

## 参考文献

- [ADR 0002: Cargo 型プロジェクトマニフェスト `emet.toml` と 1 ファイル 1 モジュール解決規則](0002-project-manifest-and-module-resolution.md)
- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](0005-diagnostic-principles-and-explain.md)
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0019: ロスレス CST フォーマッタの完全化と構造改行およびレイアウト整合](0019-lossless-cst-formatter-and-layout-completion.md)
- [ADR 0020: スコープ解決とパッケージ横断検査を備えたリンタの完全化](0020-scope-resolved-linter-and-package-analysis.md)
- [cli-specification-proposal.md](../research/cli-specification-proposal.md)
- [golem-emet-specification.md](../research/golem-emet-specification.md)
- [formal-verification-models.md](../research/formal-verification-models.md)
