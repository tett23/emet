# ADR 0041: CEK 評価器の非複製共有式 IR、継続スライス化、および環境キャッシュ

Status: accepted-pending

## 文脈

[ADR 0040](0040-frontend-formatter-eval-and-lsp-optimizations.md) では、`EnvNode::SmallScope`（上限 `8` 束縛）と `0` 束縛時の親環境再利用によって CEK 評価器（[src/eval.rs](../../src/eval.rs)）におけるパターン照合ごとの `BTreeMap` 確保を削減し、`fib`（`11554` 呼出）の自己時間を基準の `28397 us` から `19080 us`（`main` 統合後実測、事前の比較記録は [builtin-profiler-baseline-measurements.md](../research/builtin-profiler-baseline-measurements.md)）まで短縮した。
しかし `1` 呼び出しあたり依然として約 `1.65 us` から `2.03 us` を要しており、また [ADR 0040](0040-frontend-formatter-eval-and-lsp-optimizations.md) のトレードオフで先送りした式 AST 自体の非複製評価（`Rc` 化やバイトコード化）および評価時環境の再構築排除が未解決のまま残っている。

`emet` の CEK 評価器は、テスト実行（`emet test`）、REPL および doctest、限定継続を含む代数的エフェクト（`handle`、`perform`、`resume`）、遅延サンクと循環検出、GADT 型ヒント付き数値拡幅、`assume` 検査、ならびにスレッド跨ぎのクロージャ凍結および解凍（`FrozenVal`）を一貫して担っている。
したがって、評価器の意味論や公開 API を崩さず、毎ステップ発生している式 AST の深い複製、継続ごとの `Vec` や `VecDeque` の構築、関数呼び出しごとの `top_env` 全量再構築、および束縛ごとの `String` 確保を根本から取り除く設計を本 ADR で定める。

## 調査した事項

現行の [src/eval.rs](../../src/eval.rs)（`1323c1f`）および [src/syntax.rs](../../src/syntax.rs) を調査し、次の一次事実を確かめた。

- **評価ステップごとの AST 所有と深い複製（[src/syntax.rs](../../src/syntax.rs)、[src/eval.rs](../../src/eval.rs)）**：
  - [src/syntax.rs](../../src/syntax.rs) の `Expr`（`498-550` 行）、`EqBody`（`335-338` 行）、`GuardBranch`（`342-345` 行）、および `CaseBranch`（`554-557` 行）は共有参照を持たず、部分式を `Box<Spanned<Expr>>` や `Vec<Spanned<...>>` として値で所有している。
  - [src/eval.rs](../../src/eval.rs) 全体では `.clone()` が `460` 箇所（`rg -c` で計測）に上り、`Control::Eval`（`1837-1841` 行）、`Control::MatchCase`（`1858-1864` 行）、`ThunkState::Pending`（`253-258` 行）、`HandlerOpFrame`（`203-208` 行）、ならびに `Frame`（`1869-2022` 行）がすべて所有型の `Expr`、`Vec<CaseBranch>`、`Vec<GuardBranch>`、および `VecDeque<Expr>` を保持している。
  - その結果、`step_match_case`（`3950-4001` 行）、`eval_guard_at`（`4003-4058` 行）、`step_match_op_clauses`（`3593-3697` 行）、`step_eval` 内の `Expr::App` スパイン分解（`3056-3074` 行、`while let Expr::App` で毎回 `spine: Vec` を確保）、`Frame::AppHead`（`4197-4227` 行、`lazy_flags: Vec<bool>` と `VecDeque<(Expr, bool)>` を確保）、ならびに各種集合および演算構文の評価のたびに部分木複製とヒープベクタ確保が繰り返されている。
- **関数呼び出しごとの `Program::top_env` 全量再構築（[src/eval.rs](../../src/eval.rs)）**：
  - `Program::from_modules_with_entry_and_host`（`1140`、`1175`、`1220` 行）が登録するエントリーモジュール側のトップレベル関数 `FnDef`（`374-381` 行）は `captured_env: None` で構築される。
  - `step_invoke_fn`（`3783-3812` 行）は `captured_env` が `None` のたびに `self.program.top_env()`（`1248-1262` 行）を呼び出しており、`top_env()` は呼び出しごとに `self.functions` 全要素（`arity > 0`）を走査して新しい `BTreeMap<String, RuntimeVal>` と `Env::module_scope` を毎回確保している。
- **呼び出しごとの `where` 再分類とパターン束縛 `String` 確保（[src/eval.rs](../../src/eval.rs)）**：
  - `build_where_env`（`3814-3860` 行）は `where_clauses` を持つ関数の呼び出しごとに `where_eqs: BTreeMap<String, Vec<FunEq>>` と `where_sigs: BTreeMap<String, TypeExpr>` を新規構築し、`FunEq`、`TypeExpr`、`Expr` を複製している。
  - `try_match_pattern_into`（`9772-9885` 行）は `Pattern::Var(name)` 一致ごとに `name.clone()` で新しい `String` をヒープ確保し、`EnvNode::SmallScope` へ渡す前に変数数未確定の `Vec` を成長させている。
- **すべての評価入口および公開 `FrozenVal` 境界の把握（[src/eval.rs](../../src/eval.rs)）**：
  - `src/` 全体および `tests/` を走査した結果、評価の入口（`eval_modules_with_host_and_entry` `1704-1751` 行、`eval_module_binding_frozen_with_stats` `10998-11020` 行、`invoke_frozen_callable` `11024-11044` 行、`eval_repl_expr_with_imports` `11067-11127` 行）はすべて最初に `Program` を構築してから `Machine` を動かしている。
  - また `pub enum FrozenVal`（`10922-10971` 行）を `src/eval.rs` の外から `PartialFn` として構築またはパターン照合している箇所はなく、公開データ型の互換性を保ったまま内部表現だけを刷新できる。

## 実装すること

### 1. 評価器内部の共有不変式 IR（`EvalExpr` 群）導入（[src/eval.rs](../../src/eval.rs)）

[src/syntax.rs](../../src/syntax.rs) の公開 AST 型（型検査、フォーマッタ、および `mCore` 降下が依存）には手を加えず、[src/eval.rs](../../src/eval.rs) 内部に不変参照カウント共有の式、等式、分岐、ハンドラ、およびパターンの表現（`EvalExprRef` すなわち `Rc<EvalExpr>` の薄いラッパー、`EvalEqBody`、`EvalFunEq`、`EvalCaseBranch`、`EvalGuardBranch`、`EvalHandlerOp`、`EvalPattern`）を導入し、`Program::from_modules_with_entry_and_host` および `thaw_frozen_val`（`11376-11480` 行）で変換時に 1 度だけ生成する。

`EvalExpr` への変換では次の事前処理を行い、実行時ステップの分岐と計算量を削る。

1. `Expr::App` の左結合ネストを `EvalExpr::App { head: EvalExprRef, args: Rc<[EvalExprRef]> }` へ平坦化し、`step_eval` 内のループと毎回のスパイン構築を廃止する。
2. `Expr::FieldAccess` に対する `extract_field_chain`（`11129-11145` 行）の連鎖抽出を変換時に 1 回だけ行い、通常フィールド参照と修飾候補連鎖を明示的なバリアントへ分ける。
3. `Expr::Con("True")`、`Expr::Con("False")`、`Expr::Unit`、ならびにリテラル定数を即時返却可能な定数ノードまたは固定文字列キー付きノードへ変換する。
4. `classify_handler_clause` による末尾再開、中断、および一般継続の分類ならびに末尾再開時引数式を `EvalHandlerOp` 構築時に確定させておく。

### 2. `Control`、`ThunkState`、および `Frame` の零複製スライスカーソル化（[src/eval.rs](../../src/eval.rs)）

`Control::Eval`（`1837-1841` 行）、`Control::MatchCase`（`1858-1864` 行）、`ThunkState::Pending`（`253-258` 行）、および `Expr`、`Vec<CaseBranch>`、`Vec<GuardBranch>`、`VecDeque` を保持するすべての `Frame` バリアント（`1869-2022` 行）を、`EvalExprRef`（`Rc` 参照増加のみ）と `(Rc<[T]>, usize)` のスライスおよび現在位置インデックスへ置き換える。
これにより、関数等式や `case` 分岐への遷移、`eval_guard_at`（`4003-4058` 行）、短絡および三項演算、サンク強制、ならびに限定継続の捕捉および再開（`CapturedCont` 内の `frames.clone()`）における式と分岐ベクタの深い複製をゼロにする。

合わせて `Frame::AppHead`（`4197-4227` 行）では、毎回の `lazy_flags: Vec<bool>` と `VecDeque<(Expr, bool)>` 構築を廃止し、`PartialFn` の場合は既存の `fn_def.lazy_params` スライスと事前評価済み個数 `prev_len` をそのまま参照して `idx: usize` で順番に進める。

### 3. `Program::cached_top_env` および事前グループ化 `EvalWhereTemplate`（[src/eval.rs](../../src/eval.rs)）

`Program`（`421-435` 行）に `cached_top_env: Env` を保持させて構築末尾で 1 度だけ生成し、`Program::top_env`（`1248-1262` 行）は `self.cached_top_env.clone()` のみを返すようにする。
合わせて `EvalFunEq` に事前グループ化済みの `where_template: Option<Rc<EvalWhereTemplate>>`（`0` 引数遅延サンク定義と型ヒント一覧、および局所関数グループ一覧を事前整理した構造）を持たせ、`build_where_env`（`3814-3860` 行）で毎回作っていた `where_eqs: BTreeMap` と `where_sigs: BTreeMap` および AST 複製を廃止する。

### 4. `EvalPattern` の `Rc<str>` キー化と静的スコープ判定 `is_local`（[src/eval.rs](../../src/eval.rs)）

`EnvNode::SmallScope`（`265-280` 行）および `EvalPattern::Var` の束縛変数名キーを `String` から `Rc<str>` へ切り替え、`EvalFunEq` と `EvalCaseBranch` に事前計算済み束縛変数上限（`binding_hint: usize`）を持たせることで、`try_match_pattern_into`（`9772-9885` 行）での束縛ごとの `String` 割り当てをなくしつつ `Scope` や `WhereFrame` および `freeze_env`（`11322-11374` 行）との整合を維持する。

さらに `EvalExpr` 変換時に各関数、`where`、`case`、`handle` が構文上導入するローカル束縛名集合を辿り、`EvalExpr::Var` に局所束縛の可能性を示す `is_local: bool` と解決対象の静的タグを付与する。
`is_local == false` の変数は局所 `SmallScope` および `WhereFrame` 連鎖で一致し得ないためローカルフレーム線形探索を飛ばし、`captured_env` を持たないエントリーモジュール内の既知トップレベル識別子であれば `cached_top_env` の `BTreeMap` 探索も経由せず直接 `Program` 側の登録値または遅延ディスパッチへ到達させる。

### 5. `FrozenVal` 互換維持と文書、計測比較の同期

`pub enum FrozenVal`（`10922-10971` 行）は既存の `PartialFn { equations: Vec<FunEq>, ... }` 形式を維持し、`FnDef` が元等式の共有参照 `raw_equations: Rc<[FunEq]>` を保持することで `freeze_runtime_val`（`11222-11320` 行）の動作をそのまま保つ。
実装完了後、[builtin-profiler-baseline-measurements.md](../research/builtin-profiler-baseline-measurements.md) に `ADR 0041` 実装後の `emet test`（`fib`）と `emet repl` の実測値を追記し、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) を同期する。

## 実装しないこと

- [src/syntax.rs](../../src/syntax.rs) の公開 AST 型（`Expr` や `FunEq` 等）への `Rc` 導入（型検査、フォーマッタ、`mCore`、ファジング等に波及させず `src/eval.rs` 内部に閉じる）。
- オペランドスタック方式のバイトコード VM や JIT コンパイルへの全面刷新（限定継続捕捉 `CapturedCont`、遅延サンク強制再開、および `ADR 0039` 評価器プロファイラの構造をそのまま保つ）。
- 任意精度数値型（`BigNat`、`BigInt`、`BigRat`、[src/numeric.rs](../../src/numeric.rs)）の表現変更や小整数タグ付き数値への置換。
- [Cargo.toml](../../Cargo.toml) への依存追加（`tett23/mimoid` 単一依存契約の維持）。

## 不変条件

- I1（評価結果、診断、限定継続、およびサンク意味論の等価性）：すべてのテストケース（`adr0001` から `adr0040`、REPL および doctest 式評価、複数モジュール import、`FrozenVal` によるスレッド跨ぎクロージャ実行、多回再開限定継続 `handle`、`perform`、`resume`、GADT 数値拡幅、`assume` 検査）に対して、最適化前と同一の値、効果トレース、終了コード、および診断コード（`E02101`、`E02102`、`E04001`、`E04005`、`E04006`、`E04007`、`E04100`、`E04101`、`E04102`、`E04105` 等）を返す。
- I2（共有 IR、継続スライス、および遅延引数の非複製評価契約）：`Control::Eval`、`ThunkState::Pending`、および全 `Frame` バリアントが `syntax::Expr` や `VecDeque` を都度複製および割り当てすることなく、`EvalExprRef` とスライス添字カーソルのみで評価を進め、左結合複数引数適用および部分適用と過剰適用ならびに遅延引数パラメータを正しく処理する。
- I3（`cached_top_env` と事前グループ化 `EvalWhereTemplate` の不変性および再入隔離）：`Program::top_env()` が `cached_top_env` の `Rc` 複製を返し、`where` 付き再帰関数および `0` 引数 `where` サンクを繰り返し呼び出してもサンクのメモ化状態が呼び出し間で共有されず独立に生成され、循環評価は `E04102` を返す。
- I4（`EvalPattern` 束縛と `is_local` 最適化のシャドウイングおよびインポート整合性）：`EvalPattern` の `Rc<str>` 束縛および `is_local == false` の高速解決は、同一名の関数仮引数、`where`、`case`、`handle`（`__resume` を含む）によるシャドウイング規則、修飾とフィールド鎖呼び出し、および `captured_env` を持つインポート先モジュール関数の定義スコープ優先（[ADR 0035](0035-module-imports-exhaustiveness-and-load-time-effects.md) `I2`）を一切崩さない。
- I5（`FrozenVal` 互換性、プロファイラ整合、およびビルドと予算の契約）：`FrozenVal::PartialFn` の凍結と解凍、`ADR 0039` 組み込みプロファイラの全項目（`calls`、`tail`、`self`、`total`、`thunks`、`effects`）、`wasm32-wasip1` `staticlib`、静的 `x86_64-unknown-linux-musl`、[Cargo.toml](../../Cargo.toml) 単一依存、ならびに [docs/budgets.md](../budgets.md) の全 5 予算をすべて満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空引数 `0` 関数、単一および複数引数部分適用、過剰適用、ならびに遅延仮引数付き関数適用 | 平坦化 `EvalExpr::App` と遅延引数判定のみで正しくサンク化および飽和適用される | I1, I2 |
| `0` 引数遅延 `where` サンクを含む関数を複数回連続呼び出し、および相互循環 `where` | 呼び出しごとに独立した新サンクが作られて正常完了し、循環定義のみ `E04102` を返す | I1, I3 |
| トップレベル関数と同名のローカル仮引数、`case` 変数、`where`、`handle` パラメータ、`>= 9` 束縛の混合、およびインポート先関数内からの参照 | `is_local` と `captured_env` に従い常に最内側の静的および動的レキシカル束縛を優先して解決する | I1, I4 |
| 多回再開（multi-shot）限定継続を伴う `case`、ガード、および多引数適用中の `perform` | 継続の捕捉と複製のたびに AST を深い複製せず、各再開経路で正しい最終値を返す | I1, I2 |
| `eval_module_binding_frozen` から `invoke_frozen_callable` 経由の別スレッドおよび別文脈呼び出し、ならびに `--profile` 計測 | 凍結前と同一のクロージャ評価結果を返し、`calls`、`tail`、および `thunks` が整合する | I1, I5 |

## 受けいれ条件

- A1：`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo clippy --target wasm32-wasip1 --lib --locked -- -D warnings`、および `cargo build --target wasm32-wasip1 --lib --locked` がすべて警告およびエラーなしで通過する。
- A2：新設する `tests/adr0041.rs` と `adr0001` から `adr0040` までの全ユニットおよび結合テスト（`Cargo.toml` 単一依存と静的 `musl` 契約検証を含む）が失敗およびスキップなしで通過し、かつ `EMET_BIN="$PWD/target/release/emet" sh scripts/ci/validate-budgets.sh /Users/tett23/dotfiles/bin/budget-check` が全 5 項目を通過する。
- A3：リリースビルド `./target/release/emet` を用いて `ADR 0039` プロファイラで再計測した `fib`（`11554` 呼出）および木構造と相互末尾再帰ワークロードの評価時間が、`ADR 0040` 時点の基準値（[builtin-profiler-baseline-measurements.md](../research/builtin-profiler-baseline-measurements.md) の `fib` `self=19080 us` / `23497 us`、`sumTree` `844 us`）から有意に短縮されている。
- A4：[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [builtin-profiler-baseline-measurements.md](../research/builtin-profiler-baseline-measurements.md) が最新状態で同期し、`adr-guard`、リンク検査、および精読を通過する。

## テスト設計

- `ADR 0041` の実装に入る前に、次のテスト識別子を先行して `tests/adr0041.rs` に作成して失敗（初期未実装失敗またはベンチ計測未同期失敗）を確認してから実装する。
  - `adr0041_i1_eval_equivalence_continuations_thunks_repl_and_diagnostics`（多回再開限定継続、ガード連鎖、`case`、`assume`、REPL doctest、`E02102`、`E04102`、`E04105` 等の診断一致を検証）
  - `adr0041_i2_app_spine_field_chain_partial_excess_and_lazy_args`（複数引数、部分適用、過剰適用、遅延パラメータ、フィールド鎖解決、多分岐ガードと `case` 内の `NeedForce` 中断再開を検証）
  - `adr0041_i3_cached_top_env_and_where_template_isolation_per_call`（`where` 0 引数サンクと局所再帰関数の複数回呼び出し独立性および循環 `E04102` を検証）
  - `adr0041_i4_is_local_shadowing_large_pattern_and_imported_scope_resolution`（`SmallScope` と `9` 個以上の `BTreeMap` フォールバック、トップレベル関数名やクラスメソッド名へのローカルシャドウイング、修飾呼び出し、およびインポート先モジュール関数の定義元解決を検証）
  - `adr0041_i5_frozen_val_roundtrip_eval_profiler_counts_and_wasi_contract`（`eval_module_binding_frozen` と `invoke_frozen_callable` の往復、`EvalProfile` の呼び出し、末尾呼び出し、およびサンク統計、`Cargo.toml` 単一依存とターゲット設定整合を検証）
  - `adr0041_a4_docs_specs_readme_and_profiler_comparisons_synced`（本 ADR、`docs/specifications.md`、`README.md`、`README.ja.md`、および `docs/research/builtin-profiler-baseline-measurements.md` の記載とリンク整合を検証）

## トレードオフ

- `src/syntax.rs` の公開 `Expr` 自体を `Rc` 化するのではなく、`src/eval.rs` 内部だけにコンパイル済み `EvalExpr` と `EvalPattern` の層を設けることで、パーサ、型検査、フォーマッタ、および `mCore` バックエンドへの大規模な波及と不要な参照カウントオーバーヘッドを避けつつ、評価時の AST 複製ゼロ化、適用スパイン平坦化、`where` 事前整理、`is_local` 静的分類を一括で導入できる。
- 一方で、`Program` 構築時および `thaw_frozen_val` 時に `syntax::Module` から `EvalExpr` への 1 回限りの変換コストが加わるが、反復、再帰、または複数テストケースを実行するプログラムでは呼び出しごとの深い複製コスト消滅がそれを上回る（実測の起動遅延影響も A3 の計測で合わせて確認する）。
- また、完全なバイトコード VM への書き換えではなく `EvalExprRef` と添字カーソルを軸にした CEK 遷移を保つことで、複数回再開可能な限定継続のスタック捕捉と遅延サンクの任意地点停止および再開を設計変更なしで維持できる一方、さらなる高速化が必要になった場合は今回の `EvalExpr` 上のローカルスロット番号付けへ発展させる余地を残す。

## 参考文献

- [組み込みプロファイラ（ADR 0039）の基準計測結果とボトルネック分析](../research/builtin-profiler-baseline-measurements.md)
- [ADR 0035: 取り込み解決、網羅性検査、および名前衝突診断の修正と閉包検査およびロード時エフェクト検証](0035-module-imports-exhaustiveness-and-load-time-effects.md)
- [ADR 0039](0039-builtin-pipeline-lsp-and-eval-profiler.md)
- [ADR 0040: 型検査、フォーマッタ、`mCore`、LSP、および CEK 評価器の非破壊高速化](0040-frontend-formatter-eval-and-lsp-optimizations.md)
