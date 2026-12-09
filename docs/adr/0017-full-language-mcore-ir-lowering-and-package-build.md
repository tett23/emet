# ADR 0017: フル言語機能対応の `mcore-ir` 降下、パッケージ単位解決、およびバックエンド連携

Status: superseded [{"part":"実装すること","by":["docs/adr/0023-builtin-package-wasm-build-and-target-boundaries.md","docs/adr/0025-mimoid-library-backend-and-mcor-v2.md","docs/adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md"],"kind":"supplement","note":"内蔵 Wasm パッケージビルド統合、ターゲット境界、mimoid クレート統合と MCOR v2 出力、ならびに相互再帰 where の LetRec 降下とマルチ .mcor 結合を追加"}]

## 文脈

[ADR 0016](0016-emit-binary-mcore-ir.md) により、純粋 Rust 製の `MCOR` v1 エンコーダとデコーダ、および `emet build --emit mcore-ir` の出力経路が整備された。
しかし、現行の [src/compiler/mcore.rs](../../src/compiler/mcore.rs) と [src/compiler/mod.rs](../../src/compiler/mod.rs) は単一ファイル内の最小純粋サブセットしか降下できず、実用的な Emet プログラムやパッケージでは以下の三つの壁により `mcore-ir` を出力できない。
第一に、`Expr::Perform`、`Expr::Handle`、および `Expr::Resume` が一律で `E04001` エラーとして拒否される。
第二に、`Decl::Class`、`Decl::Instance`、`Decl::Effect`、`Decl::Import`、および高階関数の部分適用クロージャ生成が降下されない。
第三に、`emet.toml` を持つ複数モジュールパッケージでも単一ファイルしか構文解析されず、外部コンパイラドライバへの `mcore-ir` 経由受け渡し経路も接続されていない。
本 ADR は、これらすべてを解決し、パッケージ構成とフル言語構文を含む Emet プログラムから実際に `mcore-ir` を生成してバックエンドへ渡せるようにする（採択時に [ADR 0016](0016-emit-binary-mcore-ir.md) への補足関係を記録する）。

## 調査した事項

- [src/compiler/mcore.rs](../../src/compiler/mcore.rs)（434〜440 行、1100〜1117 行）は `Decl::Import`、`Decl::Class`、`Decl::Instance`、`Decl::Effect` を空振りさせ、`Expr::Perform` と `Expr::Handle` と `Expr::Resume` を無条件に診断コード `E04001` で失敗させている。
- 一方で、[src/effects.rs](../../src/effects.rs)（240〜260 行）にはハンドラ節を `TailResumptive`、`Abortive`、および `GeneralCont` へ静的分類する `classify_handler_clause` が既に実装されており、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)（220〜230 行）にも `FrontendExpr::Perform`、`FrontendExpr::Handle`、`FrontendExpr::Resume`、および `FrontendExpr::Closure` のワイヤー符号化が実装済みである。
- [src/module.rs](../../src/module.rs)（551〜616 行）は `resolve_project_from_dir` によって `emet.toml` 基点の依存グラフ構築、トポロジカル整列、循環検出（`E03001`）、および `pub` 可視性検査（`E03002`）を提供するが、[src/compiler/mod.rs](../../src/compiler/mod.rs)（401〜437 行）は単一ファイル `parse_module` のみを使用している。
- `tett23/mimoid`（`tett23/mimoid ADR 0012` および `tett23/mimoid ADR 0016`）は `mimoid compile <input|-> --input-format mcore-ir -o <out> --target <triple>` により、`TailResumptive`、`Abortive`、および `GeneralCont` の各効果表現と辞書やクロージャを含む `MCOR` v1 バイナリをそのまま受理できる。

## 実装すること

1. **代数的エフェクト（`Perform`、`Handle`、`Resume`）の `mCore` および `mcore-ir` 降下（[src/compiler/mcore.rs](../../src/compiler/mcore.rs)、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)）**：
   - `CoreExpr` に `Perform { effect: Option<String>, op: String, args: Vec<CoreExpr> }`、`Handle { body: Box<CoreExpr>, handlers: Vec<CoreHandler>, ret: Option<(String, Box<CoreExpr>)> }`、および `Resume(Box<CoreExpr>)` を追加し、`CoreHandler`（`op`, `params`, `kind: HandlerKind`, `body`）を定義する。
   - [src/effects.rs](../../src/effects.rs) の `classify_handler_clause` を用いて各操作節を `TailResumptive`、`Abortive`、または `GeneralCont` へ分類し、`Handle` の `return` 節を `(var, body)` へ低下させて `CoreExpr::Handle` を生成する（内部 `Expr::Resume` は式位置の引数 `resume expr` を含め `CoreExpr::Resume(Box<CoreExpr>)` へ写像する）。
   - `lower_core_to_mcore_ir` はこれら三変種をそのまま `FrontendExpr::Perform`、`FrontendExpr::Handle`、および `FrontendExpr::Resume` へ変換して `MCOR` v1 バイナリへ出力する。
   - 従来の内蔵 [src/compiler/mssa.rs](../../src/compiler/mssa.rs) 経路については、`Handle` を含まない既定サブセットの回帰を一切壊さず、内蔵バックエンドで直接降下できない一般継続効果が残った場合のみ明示的診断エラーを返す（または純粋 `TailResumptive` / `Abortive` を妨げない）。
2. **型クラス（`class` / `instance`）、`where` 多相、および部分適用クロージャの降下**：
   - `Decl::Class`（メソッドシグネチャと既定実装）および `Decl::Instance`（型コンストラクタごとの実装関数群と基底インスタンス）を解析し、型検査情報と静的型実体に基づいて具象インスタンス関数名（例：`__inst_<Class>_<Type>_<method>`）への辞書解決および静的ディスパッチ降下を行い、多相シグネチャに型クラス制約が残る関数は `FrontendFunc.constraints` と辞書引数へ写像する。
   - `where` 定義の局所関数やトップレベル関数を引数不足または値位置で参照した場合（`Expr::Var`、`Expr::Qualified`、`lower_app_chain` での部分適用）、`CoreExpr::Closure`（キャプチャ一覧付き）およびカリー化ラッパ関数へ昇格させて `FrontendExpr::Closure` / `CallClosure` として `mcore-ir` へ出力する。
3. **複数モジュールおよび `emet.toml` パッケージ単位の統合降下（[src/compiler/mod.rs](../../src/compiler/mod.rs)）**：
   - `emet build` が明示入力ファイルまたはカレントディレクトリの `emet.toml` パッケージ内に位置する場合、`resolve_project_from_dir` と `check_project_dir` により全依存モジュールをトポロジカル順に検証して解決する（循環参照 `E03001` および可視性違反 `E03002` を含む全診断を報告し終了コード `1`）。
   - ルートパッケージのエントリモジュール公開エントリ（`main` 等 `pub` 関数）の名前を保持しつつ、別モジュールのシンボルおよび `Qualified` 参照（`Mod.fn` や `import` 経由シンボル）をモジュール ID プレフィックスで非衝突修飾（例：`__mod_<module_id>__<name>`）して単一の `CoreProgram` および `FrontendCoreModule` へ統合する。
   - プロジェクト外（`emet.toml` 不在）の単体 `.emet` ファイル指定時は従来どおり単一ファイルとして処理する。
4. **外部コンパイラバックエンド（`--mimoid` / `--emetc`）への `mcore-ir` 経由受け渡し**：
   - `emet build` に `--mimoid <PATH>`（および環境変数 `MIMOID`）を追加し、さらに `--emetc <PATH>` の実行ファイル名が `mimoid` である場合または `--emetc-mcore-ir` 指定時に、内部で生成した `MCOR` v1 バイナリを `compile - --input-format mcore-ir -o <OUTPUT> --target <TRIPLE>` 経由で渡してネイティブ実行ファイル、`.o`、および `.wasm` を生成できるようにする。
5. **Lean 4 形式検証の拡張（[formal/McoreIr.lean](../../formal/McoreIr.lean)）**：
   - [formal/McoreIr.lean](../../formal/McoreIr.lean) に `HandlerKind`（`TailResumptive`, `Abortive`, `GeneralCont`）分類の網羅性と一意性定理、ならびに `Perform`/`Handle`/`Resume` を含む拡張 `FrontendExpr` モデルにおける式深度上限 `4096` 停止性定理を追加し、`sorry` なしで証明する。

## 実装しないこと

- 複数回 `resume` を行うマルチショット継続の独自ネイティブランタイム（`HandlerKind::GeneralCont` として `MCOR` へ正しくタグ付けして出力し、単一ショットおよび一般継続の意味論展開は `tett23/mimoid` 側の契約に委ねる）。
- パッケージ外の任意相対パス参照を許す解決（[ADR 0009](0009-sandbox-path-containment-and-recursion-bounds.md) の封じ込め規則を維持する）。
- [Cargo.toml](../../Cargo.toml) の `[dependencies]` への外部クレート追加。

## 不変条件

- I1: 有効な `effect` / `perform` / `handle` / `resume`（`TailResumptive`、`Abortive`、および `GeneralCont` のすべてを含む）を含む Emet プログラムを `compile_source_to_mcore_ir` および `emet build --emit mcore-ir` へ渡すと、各操作節が正しい `HandlerKind` タグ（`0`/`1`/`2`）を伴う `MCOR` v1 バイナリとして符号化および復号に成功する。
- I2: `class` / `instance` メソッド呼出、GADT コンストラクタ、`where` 多引数または部分適用クロージャを含むプログラムが単相インスタンス関数と `Closure` 表現へ降下され、`from_binary_bytes` 後のモジュール検証を通過する。
- I3: `emet.toml` と複数モジュール `import`（可視性公開宣言および同名非公開補助関数を含む）から成るパッケージで `emet build --emit mcore-ir` を実行すると、全依存モジュールがトポロジカル順に統合され、モジュール間の名前衝突なく単一の `MCOR` バイナリが出力される（循環や可視性違反時は終了コード `1`）。
- I4: `--mimoid` または `mcore-ir` 連携 `--emetc` で `MCOR` バイナリ経由のビルドが行われ、また拡張 [formal/McoreIr.lean](../../formal/McoreIr.lean) の型検査（`sorry` なし）が終了コード `0` で通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `TailResumptive`、`Abortive`、および `GeneralCont` の各 `handle`/`perform`/`resume` を含む Emet ソース | 各節が対応する `HandlerKind` タグで `MCOR` へ出力され復号一致する | I1 |
| `class Eq` / `instance Eq Int` と関数値の部分適用およびクロージャを含む Emet ソース | 辞書または静的インスタンス関数と `Closure` ノードを含む `MCOR` が出力される | I2 |
| `src/main.emet` が `import SubMod` し両者が同名の非公開補助関数 `helper` を持つパッケージ | 名前衝突せず単一 `MCOR` に統合され、非公開越境 `import` は終了コード `1` で拒否される | I3 |
| `--emit mcore-ir` 出力の `--mimoid` 連携および拡張 `formal/McoreIr.lean` | `MCOR` 経由ビルドが成功し、`lean formal/McoreIr.lean` が終了コード `0` で通る | I4 |

## 受けいれ条件

- A1: `perform`/`handle`/`resume`、`class`/`instance`、および部分適用クロージャが `CoreExpr` と `FrontendCoreModule`（`MCOR` v1 バイナリ）へ降下され、`adr0017` 単体および結合テストが通る。
- A2: 複数モジュールパッケージ（`emet.toml` + `import` + モジュール間 `pub` / 非公開名前修飾）から `emet build --emit mcore-ir` が単一 `.mcore` バイナリを生成し、既存の全 `adr0001`〜`adr0016` テストも退行せず通過する。
- A3: `--mimoid` / `--emetc-mcore-ir` の引数配線と `MIMOID_BIN` 実機接続テストが通過し、`lean formal/McoreIr.lean` が `sorry` なしで通過して [formal-verification-models.md](../research/formal-verification-models.md) が更新される。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0017 I1: 代数的エフェクトのPerformとHandleとResumeがMCORバイナリへ出力される`
  - `ADR 0017 I2: 型クラスinstanceと部分適用クロージャがMCORバイナリへ降下される`
  - `ADR 0017 I3: 複数モジュールパッケージを名前衝突なく単一MCORへ統合出力する`
  - `ADR 0017 I4: mimoid連携経路とLean4拡張McoreIrモデルがsorryなしで検証される`
  - `ADR 0017 A1: フル言語機能サンプルのMCOR出力と往復復号およびHandlerKind分類が通る`
  - `ADR 0017 A2: パッケージ解決の可視性と循環エラーおよび既存全テストの非退行が通る`
  - `ADR 0017 A3: 実バイナリmimoid経由ビルドの相互接続とCI形式検査が通る`

## トレードオフ

- `class`/`instance` の全動的辞書多相を一度に一般化するのではなく、静的型解決できるインスタンス呼出の静的解決を基本としつつ制約メタデータも `MCOR` へ保持する段階設計とすることで、既存型検査器の型推論規則を過度に複雑化せずに実用コードをコンパイルできる。
- パッケージ全体を 1 つの `FrontendCoreModule` へ統合してモジュール ID で修飾する方式はモジュール分割キャッシュを増やす前の単純な実装だが、`MCOR` v1 が単一モジュール単位で最適化とコード生成を行う `mimoid` とそのまま噛み合う。

## 参考文献

- [ADR 0002: `emet.toml` と Rust 準拠のモジュール解決規則](0002-project-manifest-and-module-resolution.md)
- [ADR 0004: Koka 風 Algebraic Effect と開放行変数明示記法および未処理エフェクト検査](0004-algebraic-effects-and-open-row-syntax.md)
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0016: バイナリ形式 `mcore-ir` の生成、`--emit mcore-ir`、および形式検証](0016-emit-binary-mcore-ir.md)
- [formal-verification-models.md](../research/formal-verification-models.md)
