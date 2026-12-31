# ADR 0020: スコープ解決とパッケージ横断検査を備えたリンタの完全化

Status: superseded [{"part":"実装すること","by":["docs/adr/0028-empty-import-syntax-and-semantics.md"],"kind":"supplement","note":"空の取り込み行の E07101 除外および重複・矛盾取り込み E03009 と E03010 を追加"},{"part":"不変条件","by":["docs/adr/0187-reject-unreachable-branches-and-repeated-pattern-variables.md"],"kind":"replace","note":"E07100 は警告でなく誤りになり、emet lint の終了コードは 1 になる。ほかの警告は変えない"}]

## 文脈

[ADR 0005](0005-diagnostic-principles-and-explain.md)、[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md)、および [CLI 仕様提案](../research/cli-specification-proposal.md) は、`emet lint` について、型およびエフェクトおよび網羅性検査に加えて、`Golem.Emet.Lint` と同等の静的規則（未使用インポート、未使用変数、未使用プライベート宣言）をパッケージ単位かつ決定論的に報告することを定めている。
しかし、現行の [src/lint.rs](../../src/lint.rs) は単一ファイル前提と名前文字列の集合比較だけで書かれているため、複数モジュールからなる `emet.toml` プロジェクトやスコープのシャドーイングで誤検出と見逃しが起きている。
さらに、未使用の非 `pub` 最上位宣言の検査が未実装のままであるため、リンタのスコープ解決とプロジェクト横断検査を確立する本 ADR を起票する（採択時に [ADR 0005](0005-diagnostic-principles-and-explain.md) と [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) への補足関係を記録する）。

## 調査した事項

- [src/lint.rs](../../src/lint.rs#L528-L658) の `run_lint_cli` は引数またはディレクトリ探索で集めた各 `.emet` ファイルに単一ファイル用の `lint_source`（[src/lint.rs](../../src/lint.rs#L637)）を個別に適用するだけで、プロジェクト向けの [check_project_dir](../../src/check.rs#L15-L18) や [resolve_project_from_dir](../../src/module.rs#L596) を呼ばない。
- その結果、`emet.toml` 配下にあるプロジェクトでも孤立インスタンス（`E02113`）、モジュール循環参照（`E03001`）、可視性違反（`E03002`）、および未解決モジュール（`E03006`）が `emet lint` で検査されない。
- [src/lint.rs](../../src/lint.rs#L76-L95) の未使用インポート判定（`E07101`）は、インポート先の末尾モジュール名が `collect_module_refs` の文字列集合に含まれるかだけを確認している。
- 一方、[src/typesys.rs](../../src/typesys.rs#L5574) は `export_public_into` によってインポート先の公開シンボルを非修飾のままインポート元スコープへ導入するため、非修飾で関数や型を呼び出した `import` に対して `E07101` を誤って報告し、逆に同じ綴りの局所識別子があると未使用インポートを見逃す。
- [src/lint.rs](../../src/lint.rs#L111-L298) および [src/lint.rs](../../src/lint.rs#L314-L397) の未使用パターン変数検査（`E07102`）は本体側で登場する変数名を単純な `BTreeSet` として集めるため、`f x = case y of { x -> x }` のように内側の束縛が外側の仮引数 `x` を隠す（シャドーイング）場合に外側の `x` の未使用を見逃す。
- [src/explain.rs](../../src/explain.rs#L568-L573) は `E07100` を到達不能パターン分岐へ割り当て済みであり、`Golem.Emet.Lint` にある「`pub` なしの未使用最上位宣言（関数、データ型、型別名、型クラス、エフェクト）」を報告するパスおよび専用診断コードが存在しない。

## 実装すること

1. **レキシカルスコープおよびシンボル解決インデックスの構築（`src/scope.rs` または [src/lint.rs](../../src/lint.rs) 共有基盤）**：
   - 解析済み AST（Abstract Syntax Tree、抽象構文木）の `Module` とインポート先の公開シンボル表（[src/module.rs](../../src/module.rs) および [src/typesys.rs](../../src/typesys.rs) から取得）を入力として、ファイル内のすべての束縛部位（`BinderId`、バイト範囲、名前空間、可視性）と参照部位（`ScopeTarget::Local(BinderId)`、`ScopeTarget::TopLevel(ModuleId, Namespace, Name)`、`ScopeTarget::Imported(ImportSpan)`、または `ScopeTarget::Builtin`）を対応づける決定論的な名前解決器 `resolve_module_scope` を実装する。
   - 解決器は関数引数、`where` 束縛、`case` 選択肢、ガード、および `handle` の戻り節と操作節のネスト規則に従い、シャドーイング時の解決先を最も内側の束縛へ一意に決定する。
   - この解決結果は [ADR 0021](0021-lsp-full-features-workspace-and-utf16.md) の LSP 定義ジャンプ、参照検索、およびリネームからも共通利用する。
2. **スコープ解決に基づくリンタ規則の厳密化と `E07103` の導入（[src/lint.rs](../../src/lint.rs)、[src/explain.rs](../../src/explain.rs)）**：
   - `E07101`（未使用 `import`）は、`Prelude` を除く各 `import` 宣言について、そのモジュールが公開するいずれの関数、コンストラクタ、型、型クラス、インスタンス、またはエフェクト（非修飾参照および `Module::name` 修飾参照の双方）もインポート元から解決参照されていない場合だけ報告する。
   - `E07102`（未使用パターンまたは仮引数変数）は、`_` で始まらない各局所 `BinderId` について、`ScopeTarget::Local(id)` への参照が 0 件のときだけ報告し、内側の同名束縛による誤抑制を排除する。
   - [ADR 0005](0005-diagnostic-principles-and-explain.md) の 1 原因 1 コード原則に従い、[src/explain.rs](../../src/explain.rs) へ新規コード `E07103`（「未使用のプライベート最上位宣言」）を 1 対 1 で登録する。
   - `E07103` は `VisibilitySpec::Private` な最上位宣言のうち他宣言から参照されないもの（関数、いずれの構築子とフィールドも参照されないデータ型、型別名、型クラス、エフェクト）へ警告を出し、`pub`、限定公開（`pub(package)` 等）、`main`、および `test_tree_binding_names` に属するテスト宣言を除外する。
3. **`emet.toml` プロジェクト横断型の `emet lint` 実行経路**：
   - `run_lint_cli` で引数省略（`.`）またはディレクトリ指定時に [find_manifest_root](../../src/manifest.rs) で `emet.toml` を検出した場合、プロジェクトグラフ全体をトポロジカル順に解決および型検査（`check_project_dir` 相当）し、各モジュールの公開エクスポート表を引き継いだ上で上記リンタ規則を実行する。
   - 単一ファイルの直接指定や `emet.toml` のない単独ファイルについても既存の単体 lint 動作を維持する。
   - `--deny warnings`、`--no-notices`、`--format human|json`、終了コード `0`、`1`、`2`、およびファイルパスと位置に基づく診断の決定論的ソート順（[ADR 0005](0005-diagnostic-principles-and-explain.md)）を全モードで保つ。

## 実装しないこと

- 警告をファイル内の特殊コメントや属性で局所無効化する `#[allow(...)]` 構文の追加（`_` 接頭辞規約と公開修飾子を用いる）。
- ソースファイルを自動で書き換える `emet lint --fix` CLI フラグの実装（クイックフィックスは LSP のコードアクションで扱う）。
- 既存の `E07100`（「到達不能パターン分岐」）の意味変更や上書き。

## 不変条件

- I1: 任意の有効モジュールにおいて、シャドーイングを含む局所束縛に対する `E07102` は真に参照されない `BinderId` のみを報告し、`import` 元の公開シンボルを非修飾または修飾形式で参照する有効な `import` には `E07101` を誤報告しない。
- I2: 未使用プライベート最上位宣言の警告は専用コード `E07103` で報告され、[src/explain.rs](../../src/explain.rs) に解説が存在し、`pub` 付き宣言、`main`、およびテスト宣言を誤って報告しない。
- I3: `emet.toml` プロジェクトに対する `emet lint` は跨モジュール型クラス孤立（`E02113`）、モジュール循環（`E03001`）、可視性（`E03002`）、および全ファイルの `E07100` から `E07103` と `E02109` を実行順やファイル探索順に依存しない同一順序で出力する。
- I4: `emet.toml` の無い単独 `.emet` ファイルに対する `emet lint` は従来どおり単体解析で終了コード規約（警告のみは 0、`--deny warnings` またはエラーありは 1、不正引数は 2）を守る。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `f x = case y of { x -> x }` の外側の未参照 `x` | 外側の `x` に `E07102` を出し、内側の `x` には出さない | I1 |
| `import package::util` の公開関数 `helper` を非修飾で呼ぶモジュール | `E07101` を報告せず、何もしない未使用 `import` だけ `E07101` を出す | I1, I3 |
| 未使用の `privateHelper` と未使用の `pub pubHelper` と `main` | `privateHelper` のみに `E07103` を出し、`pubHelper` と `main` は報告しない | I2 |
| `emet.toml` プロジェクトに循環参照または別モジュール可視性違反を追加 | `emet lint` が跨モジュール診断と通常 lint 診断を決定論的順で出力し終了コード 1 を返す | I3 |
| マニフェストなしの単独ファイルに警告だけがある状態と `--deny warnings` 付き実行 | 警告のみ既定は終了コード 0、`--deny warnings` 指定時は終了コード 1 になる | I4 |

## 受けいれ条件

- A1: レキシカルスコープ解決とシャドーイング、`E07101` の非修飾および修飾シンボル判定、ならびに `E07103` と [src/explain.rs](../../src/explain.rs) の 1 対 1 整合テストがすべて通過する。
- A2: `emet.toml` マルチモジュール環境での `emet lint` CLI 結合テストおよび単独ファイル互換テストが `--format json` と `--deny warnings` を含めて通過する。
- A3: 全診断コードテストと `cargo test --locked --all-targets` および `cargo clippy --all-targets -- -D warnings` が通過する。

## テスト設計

- 単体テストおよび結合テストを以下の命名で実装する。
  - `ADR 0020 I1: シャドーイング下の未使用仮引数E07102と非修飾インポート判定E07101が正確である`
  - `ADR 0020 I2: 未使用プライベート宣言がE07103で報告されpubとmainとexplain整合を満たす`
  - `ADR 0020 I3: emet_tomlプロジェクトでの跨モジュールlintと診断ソート決定性が成り立つ`
  - `ADR 0020 I4: 単独ファイルlint互換性とdeny_warningsおよびno_notices終了コード規約が通る`
  - `ADR 0020 A1: 共通スコープ解決器とlint詳細回帰テストが通過する`
  - `ADR 0020 A2: CLIでのJSON出力とマルチモジュールパッケージlint結合テストが通過する`
  - `ADR 0020 A3: explain全コード登録検査とclippy検査が通過する`

## トレードオフ

- `ScopeTarget` による名前解決を AST 解析の後に追加するため `lint_source` と LSP の処理は一段増えるが、フォーマッタ、リンタ、および LSP の 3 者が名前解決を重複実装して挙動が食い違う問題を一度に防げる。
- 未使用プライベート宣言を既存コード `E07100` へ相乗りさせず `E07103` として新設したため `Golem` とはコード番号が 1 つ異なるが、[ADR 0005](0005-diagnostic-principles-and-explain.md) の「1 つの原因に 1 つのコード」原則を維持できる。

## 参考文献

- [ADR 0002: Cargo 型プロジェクトマニフェスト `emet.toml` と 1 ファイル 1 モジュール解決規則](0002-project-manifest-and-module-resolution.md)
- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](0005-diagnostic-principles-and-explain.md)
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0008: 本体統合の標準テストライブラリ、`emet test`、およびバイナリ実行履歴最適化](0008-integrated-testing-library-and-parallel-runner.md)
- [ADR 0021: LSP の全機能実装とワークスペース解決および UTF-16 位置整合](0021-lsp-full-features-workspace-and-utf16.md)
- [cli-specification-proposal.md](../research/cli-specification-proposal.md)
