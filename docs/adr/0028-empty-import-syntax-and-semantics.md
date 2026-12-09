# ADR 0028: 空の取り込み構文 `import M ()` および `import "<path>" ()` の導入と解決および整形整合

Status: accepted-pending

## 文脈

`tett23/golem` の `root ADR 0658` は、Golem が読み込む `.emet` ファイル向けに Golem 固有のライブラリ群を自動取り込みする機能とあわせて、一般的な Emet 文法として空の取り込み構文 `import M ()` および `import "パス" ()` を追加した。
同 ADR（51–52 行および 205–206 行）は、別のリポジトリで開発されている Emet コンパイラにもこの一般構文を同じ意味で取り込む必要があると記している。

一方、`Golem.Prelude` の自動取り込みと Golem 固有モジュール群の可視性制御は、組み込みホスト側の Golem が受け持つべき責務であり、`emet` 本体の言語核へ `Golem.Prelude` や Golem 固有規則を持ち込むべきではない。
本 ADR は、`Golem.Prelude` の存在を `emet` に持ち込まずに、Emet 本体の構文、AST、モジュール解決、重複および矛盾取り込み検査、スコープおよびリンタ、LSP、ならびにフォーマッタへ汎用機能としての空の取り込み `import M ()` と `import "<path>" ()` を統合する仕様を定める（採択時に [ADR 0001](0001-language-core-syntax-and-evaluation.md)、[ADR 0002](0002-project-manifest-and-module-resolution.md)、[ADR 0005](0005-diagnostic-principles-and-explain.md)、[ADR 0019](0019-lossless-cst-formatter-and-layout-completion.md)、および [ADR 0020](0020-scope-resolved-linter-and-package-analysis.md) への補足関係を記録する）。

## 調査した事項

`tett23/golem`（`.worktrees/adr-emet-prelude`、`HEAD` = `17c15be2d`、未追跡 `docs/adr/0658-golem-prelude-for-emet.md` 216 行版）および現行の `emet`（`b420958`）を調査し、次の一次事実を確かめた。

- **`golem root ADR 0658` が定める一般仕様**：`0658-golem-prelude-for-emet.md`（69–114 行）は、文字列パスまたはモジュール名を指定する `import` の末尾に空の括弧 `()` を認める構文を定義している。括弧内の空白とコメントは許容され、括弧内に名前を書く形（`import M (a)` 等）は構文エラーとする。意味論として、`import "パス" ()` は相手ファイルを読み込んで検査と診断を行いつつ公開名を一切取り込まない（82–83 行）。診断については、同じ対象の同一形での繰り返しには重複エラー（95–97 行）を、同じ対象への括弧ありと無しの併用には重複とは別の矛盾エラー（90–92 行）を定義している。さらに、空の取り込み行は未使用 lint（`E07101`）の対象外とし（102 行）、フォーマッタは `import`、対象、および `()` の間に半角スペース 1 つだけを置く形へ整える（113 行）。
- **現行 `emet` の字句解析、パーサ、および外部 AST 変換（[src/syntax.rs](../../src/syntax.rs)、[src/peg_json.rs](../../src/peg_json.rs)）**：[src/syntax.rs](../../src/syntax.rs) の字句解析（658–666 行）は空白を含まない `()` を `TokKind::UnitLit` として切り出す。`Decl::Import`（155–158 行）は `vis` と `target`（`ImportTarget::ModulePath(Vec<String>)` または `RelativePath(String)`）のみを持ち、`parse_top_decl`（1906 行以降、1920–1968 行の `import` 節）は後続の `()` や `UnitLit` を解釈せず `E01009` として拒否する。また、[src/peg_json.rs](../../src/peg_json.rs)（82–91、539–577、678–683 行）の `AstValue` は `Null`、`Text`、`List`、および `Node` の 4 バリアントのみを持ち、真偽値バリアントを持たない。
- **モジュール解決とスコープとコード生成（[src/module.rs](../../src/module.rs)、[src/scope.rs](../../src/scope.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/compiler/mod.rs](../../src/compiler/mod.rs)、[src/embed.rs](../../src/embed.rs)、[src/fmt.rs](../../src/fmt.rs)）**：[src/module.rs](../../src/module.rs) の `ImportItems`（356–360 行）は `Module`、`Named`、および `All` の 3 種のみである。`parse_module_unit`（1809–1845 行）と `parse_import_line`（1822, 1883–1966 行）は行単位解析であり `parse_import_line`（1931–1951 行）と `parse_import_named_items`（[src/scope.rs](../../src/scope.rs) 746, 1962–1989 行）が現在接続されて `import foo::bar (a, b)` を読む一方、`RelativePath`（`import "a.emet"`）の解決を持たない。さらに `ImportItems` を分岐する箇所が [src/module.rs](../../src/module.rs)（1370–1404 行）、[src/compiler/mod.rs](../../src/compiler/mod.rs)（946–988 行、特に 955–963 行で別名も無条件登録）、[src/embed.rs](../../src/embed.rs)（312–335 行）、および [src/typesys.rs](../../src/typesys.rs)（1188–1267 行）に分散し、[src/typesys.rs](../../src/typesys.rs)（5789–5828, 6030–6060, 6111–6128 行）、[src/eval.rs](../../src/eval.rs)（585, 805 行）、および [src/repl.rs](../../src/repl.rs)（471, 694 行）は `ImportTarget::ModulePath` のみに一致して無条件で名前や別名を注入している。[src/fmt.rs](../../src/fmt.rs)（1148–1165, 1236–1241 行）は空括弧の内側密着規則を持つ一方、`canonicalize_decl` が `Decl::Import` を無変更で比較する。
- **ホスト境界の既存設計**：[docs/specifications.md](../specifications.md)（53 行）および [src/explain.rs](../../src/explain.rs)（351, 365, 456–461 行）において、`emet` 本体は Golem 固有語を除外し `E02108` と `E02110` を別用途へ割り当て済みであり、Golem 向けモジュール注入は `HostModuleSpec`（[src/embed.rs](../../src/embed.rs)）経由で行う契約になっている。`E03009` 以降は未使用である。

## 実装すること

### 1. 空の取り込み構文と AST 拡張（[src/syntax.rs](../../src/syntax.rs)、[src/peg_json.rs](../../src/peg_json.rs)）

- [src/syntax.rs](../../src/syntax.rs) の `Decl::Import` へ `pub empty: bool` を追加して `Decl::Import { vis, target, empty }` とし、コード全体（[src/lsp.rs](../../src/lsp.rs)、[src/scope.rs](../../src/scope.rs)、[src/fmt.rs](../../src/fmt.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/eval.rs](../../src/eval.rs)、[src/repl.rs](../../src/repl.rs)、[src/peg_json.rs](../../src/peg_json.rs)）のすべての `Decl::Import` パターンマッチを合わせる。
- `parse_top_decl`（`src/syntax.rs:1906, 1920-1968`）は、`import "<path>"`（`ImportTarget::RelativePath`）または `::{...}` と `::*` の接尾辞を持たない `import <ModulePath>`（`ImportTarget::ModulePath`）の直後に次のどちらかが現れた場合に `empty: true` とし、`Import` のスパンを閉じ括弧 `)` の終端まで伸ばす。
  1. `TokKind::UnitLit`（空白なしの `()`、例：`import M ()` および `import "a.emet" ()`）。
  2. `TokKind::LParen` に続いて直後に `TokKind::RParen`（字句解析が間の空白と `--` 行コメントを除去するため、`import M ( )` および複数行にわたる `--` 行コメントの挟み込みを含む）。
- 閉じ括弧の欠落、`(` の内側への識別子や記号の記述（例：`import M (a)`、`import M (Inline)`）、ならびに `import foo::{a} ()` と `import foo::* ()` の併用は構文エラー `E01009` で拒否する。
- [src/peg_json.rs](../../src/peg_json.rs) の `convert_decl`（678–683 行）では、`ImportDecl` ノードの第 3 要素に `AstValue::Text("empty")` または `AstValue::Node { constructor, .. }` で `"Empty"` か `"True"` が与えられたとき `empty: true` とし、省略時やそれ以外は `empty: false` とする。

### 2. 解決と検査および診断 `E03009` と `E03010`（[src/module.rs](../../src/module.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/compiler/mod.rs](../../src/compiler/mod.rs)、[src/embed.rs](../../src/embed.rs)、[src/eval.rs](../../src/eval.rs)、[src/repl.rs](../../src/repl.rs)、[src/explain.rs](../../src/explain.rs)）

- [src/module.rs](../../src/module.rs) の `ImportItems`（356 行）へ `Empty` バリアントを追加し、`parse_import_line`（1883–1966 行）の旧 `import foo::bar (a, b)` 括弧内名前列許容を削除する。代わりに、`parse_module_unit`（1809–1845 行）と `parse_import_line` が `parse_module` の結果（複数行にわたる `import M (\n)` を含む）または同一正規化規則を用いて空括弧 `()` を `ImportItems::Empty` として抽出し、括弧内の非空要素には構文エラーと整合する `E01009` を報告する。名前指定取り込みには既存標準の `::{...}` を維持する。
- [src/module.rs](../../src/module.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/compiler/mod.rs](../../src/compiler/mod.rs)、[src/eval.rs](../../src/eval.rs)、および [src/repl.rs](../../src/repl.rs) へ文字列パスによる相対取り込み（`import "<path>"` と `import "<path>" ()`）の解決と検査を接続する。`"<path>"` は呼び出し元ファイルの親ディレクトリを起点に解決し、[ADR 0009](0009-sandbox-path-containment-and-recursion-bounds.md) に従いパッケージルート外越境やシンボリックリンク逸脱を `E03006` で拒否したうえで、対象ファイルを構文解析、依存循環検査（`E03001`）、および型検査へ含める。括弧なしの `import "<path>"` は対象ファイルの公開定義を修飾なしで取り込み（`ImportItems::All`）、`import "<path>" ()` は公開定義とモジュール別名を一切取り込まない（`ImportItems::Empty`）。
- [src/module.rs](../../src/module.rs)（1370–1404 行）、[src/compiler/mod.rs](../../src/compiler/mod.rs)（946–988 行の `qualified_aliases` 登録と `ImportItems` 分岐）、[src/embed.rs](../../src/embed.rs)（312–335 行）、[src/typesys.rs](../../src/typesys.rs)（1188–1267 行の `load_host_module`、5789–5828 行の REPL 依存取り込み、6030–6060 行のプロジェクト取り込み、および 6111–6128 行の `load_std_module_imports`）、[src/eval.rs](../../src/eval.rs)（585, 805 行）、および [src/repl.rs](../../src/repl.rs)（471, 694 行）のすべてにおいて、`empty == true` または `ImportItems::Empty` の場合は公開シンボル、修飾別名、ホストモジュール、および `std::` エクスポートを一切導入せず、他モジュールへも推移させない。また、[src/repl.rs](../../src/repl.rs) が宣言を保持または表示する際も空の取り込み表記を失わない。
- [src/explain.rs](../../src/explain.rs) へ次の 2 つの診断コードを 1 対 1 登録する（`golem root ADR 0658` の原因分離および [ADR 0005](0005-diagnostic-principles-and-explain.md) に準拠）。
  - `E03009`（`Duplicate module import`）：同一ファイル内で同一モジュール対象（解決後 `ModuleId`、または正規化後の未解決対象名と相対パス）を同じ形（どちらも空でない取り込み、またはどちらも `()` 付き空の取り込み）で $k \ge 2$ 回書いたとき、2 行目以降の $k - 1$ 箇所へ 1 件ずつ報告する。
  - `E03010`（`Conflicting regular and empty import`）：同一ファイル内で同一モジュール対象に対し、通常の取り込み（括弧なし、`::{...}`、または `::*`）と空の取り込み（`()` 付き）の両方を混在させたとき、その対象につき 1 件、後に現れた形の最初の行へ報告する。
- なお、同一ファイル内の `import` 行の記述順序を入れ替えても診断コードの多重集合（矛盾時は後の行位置のみ入れ替え）と有効取り込み集合は一致し、空の取り込み行の追加と削除によって他の取り込み行の可視シンボル集合は変化しない。

### 3. スコープ、リンタ、フォーマッタ、および LSP の整合（[src/scope.rs](../../src/scope.rs)、[src/lint.rs](../../src/lint.rs)、[src/fmt.rs](../../src/fmt.rs)、[src/lsp.rs](../../src/lsp.rs)）

- [src/scope.rs](../../src/scope.rs) の `ImportUsage`（158–167 行）と `PreparedImport`（565–573 行）および `collect_imports`（734–822 行）へ `is_empty: bool`（`Decl::Import` の `empty` から取得）を追加し、旧 `parse_import_named_items`（1962–1989 行）の括弧内名前列スキャンを削除する。`is_empty` が真の取り込みでは `aliases` と `exports` を空、`has_known_exports = true` とし、`ScopeIndex::unused_imports()`（455–460 行）から除外して未使用取り込み警告 `E07101` の対象外とする。
- [src/fmt.rs](../../src/fmt.rs)（1148–1165 行および 1236–1241 行）は、`import M  (  )` および `import "a.emet"  (  )` を `import`、対象、および `()` の間に半角スペース 1 つだけ置き括弧内を空にした `import M ()` と `import "a.emet" ()` へ整形する（括弧間にコメント行がある場合は既存のコメント保持規則に従う）。合わせて `canonicalize_decl` にも `empty` を含め、`verify_formatted_output`（1167–1208 行）が通過するようにする。
- [src/lsp.rs](../../src/lsp.rs)（1269, 1436, 1933, 4500–4515 行）は、`is_empty` が真の取り込みを `E07101` クイックフィックスや補完およびホバーの名前供給元にせず、アウトライン（`document_symbols`）やシンボルの名前変更後も `empty` 情報を保つ。

## 実装しないこと

- `Golem.Prelude` という固有モジュール名、`Golem.Inline` 等の Golem 固有 6 モジュール構成、および Golem 向けファイル自動 prelude 機能の `emet` 本体への組み込み（`Golem.Prelude` の管理は Golem 側の責務とする）。
- 括弧内に識別子列を書く取り込み形式（`import M (a, b)`）および除外指定 `hiding` の導入。
- `.` 区切りのモジュール名構文（`import Foo.Bar`）の追加（[ADR 0002](0002-project-manifest-and-module-resolution.md) の `::` 区切りを維持する）。
- Golem の診断番号 `E02108` と `E02110` の意味変更（`emet` では `E03009` と `E03010` を用いる）。

## 不変条件

- I1: `import <ModulePath> ()` および `import "<path>" ()`（連続 `()` の `UnitLit` と空白またはコメント挟み込みの `LParen`/`RParen` を含む）は `Decl::Import { empty: true }` と `ImportItems::Empty` として解析され、非空の `import M (a)`、`import M (`、`import M::{a} ()`、および `import M::* ()` は `E01009` で拒否される。
- I2: `import M ()` および `import "a.emet" ()` は対象モジュールやファイルの存在、依存循環（`E03001`）、および相手ファイル内部の診断を検査する。
- I3: `import M ()` および `import "a.emet" ()` は呼び出し元モジュールのスコープ（値、型、別名、`std::`、`HostModuleSpec`、REPL を含む）へ公開名を一切追加せず、他モジュールへも推移させない。
- I4: 空の取り込み行の追加と削除によって同一ファイル内の他の有効な取り込み行が見せるシンボルは変化せず、取り込み行の順序を入れ替えても有効取り込み集合と診断コードの多重集合は一致する。
- I5: 同一対象の同形重複取り込みは 2 行目以降ごとに `E03009` を報告し、通常取り込みと空の取り込みの併用は対象ごとに後出形の先頭行へ `E03010` を報告する。
- I6: 空の取り込み行に対して `emet lint` は `E07101` を出さず、`emet fmt` は `import M  (  )` と `import "a.emet"  (  )` を単一スペース区切りの `import M ()` と `import "a.emet" ()` へ冪等に整形する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `import pkg::helper ()`、`import "a.emet" ()`、および `import pkg::helper ( )` | `empty: true` で受理され、`helper` 等の公開名と別名はスコープへ入らない | I1, I3 |
| `import pkg::helper (x)`、`import "a.emet" (`、および `import pkg::helper::{x} ()` | いずれも構文エラー `E01009` で拒否される | I1 |
| `import "a.emet" ()`（`a.emet` に型誤りあり、または相互 `import` 循環） | `a.emet` の型診断または `E03001` 循環エラーが報告され、呼び出し元への名導入は起きない | I2, I3 |
| `import pkg::helper ()` の重複（2 行） | 2 行目へ `E03009` が出力され、他の取り込みが提供するシンボルは不変である | I4, I5 |
| `import pkg::helper` と `import pkg::helper ()` の併用、および行順入替 | 後に出現した形の行へ `E03010` が出力され、順入替でも診断コード集合が一致する | I4, I5 |
| `import pkg::helper ()` と `import "a.emet"  (  )` への `lint` と `fmt` | `E07101` は出ず、`fmt` が `import pkg::helper ()` と `import "a.emet" ()` へ整形する | I6 |

## 受けいれ条件

- A1: `src/syntax.rs`、`src/peg_json.rs`、`src/module.rs`、`src/typesys.rs`、`src/compiler/mod.rs`、`src/embed.rs`、`src/eval.rs`、`src/repl.rs`、および `src/explain.rs` が空の取り込み構文、相対パス解決、重複診断 `E03009` と矛盾診断 `E03010`、および非公開および非推移の意味論を実装し、既存全テストを含めて通過する。
- A2: `src/scope.rs`、`src/lint.rs`、`src/fmt.rs`、および `src/lsp.rs` が `E07101` 除外、空の取り込みの整形、ならびに補完、ホバー、およびクイックフィックスの境界を満たす。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が更新され、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルドがすべて通過する。

## テスト設計

- 単体テストおよび結合テストを `tests/adr0028.rs` へ以下の識別子名で実装し、加えて `A3` の検査コマンドを実行して通過を確かめる。
  - `adr0028_i1_empty_import_syntax_comments_and_non_empty_reject`
  - `adr0028_i2_empty_import_validates_target_and_cycles`
  - `adr0028_i3_empty_import_blocks_symbols_aliases_std_host_and_transitivity`
  - `adr0028_i4_empty_import_independence_and_order_invariance`
  - `adr0028_i5_duplicate_e03009_and_conflict_e03010`
  - `adr0028_i6_lint_e07101_exclusion_and_fmt_idempotence`
  - `adr0028_a1_relative_path_host_module_and_repl_integration`
  - `adr0028_a2_lsp_scope_and_quickfix_exclusion`
  - `adr0028_a3_docs_specs_readme_and_explain_sync`
  - `A3` コマンド検証：`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および `RUSTFLAGS="-C target-feature=+crt-static" cargo build --locked --bin emet --target x86_64-unknown-linux-musl` の通過を確認する。

## トレードオフ

- `Golem.Prelude` と Golem 固有モジュールの存在を `emet` へ持ち込まないことで、汎用言語核としての `emet` の独立性と既存 [ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md) のホスト抽象境界をそのまま保てる一方、Golem 側の自動 prelude 注入と解除判定は引き続き Golem 側（`golem-emet`）で維持する必要がある。
- 旧来の実装に残っていた `import foo::bar (a, b)` スキャンを廃止して `()` を空の取り込み専用とすることで、選択的取り込みは `::{...}` のみに一本化され `golem root ADR 0658` の文法と衝突しなくなる。

## 参考文献

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0002: `emet.toml` と Rust 準拠のモジュール解決規則](0002-project-manifest-and-module-resolution.md)
- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](0005-diagnostic-principles-and-explain.md)
- [ADR 0009: パス封じ込め強制、パーサ再帰深度上限、および境界形式検証](0009-sandbox-path-containment-and-recursion-bounds.md)
- [ADR 0019: ロスレス CST フォーマッタの完全化と構造改行およびレイアウト整合](0019-lossless-cst-formatter-and-layout-completion.md)
- [ADR 0020: スコープ解決とパッケージ横断検査を備えたリンタの完全化](0020-scope-resolved-linter-and-package-analysis.md)
- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- `tett23/golem` `.worktrees/adr-emet-prelude/docs/adr/0658-golem-prelude-for-emet.md`（`Status: proposed`）
