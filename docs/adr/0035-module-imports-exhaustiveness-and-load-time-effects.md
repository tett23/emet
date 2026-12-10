# ADR 0035: 取り込み解決、網羅性検査、および名前衝突診断の修正と閉包検査およびロード時エフェクト検証

Status: accepted-pending

## 文脈

`tett23/golem` による実地検証（`tett23/golem` ADR 0659）の結果、現行の `tett23/emet` にはマルチモジュール連携とホスト制限の境界において 5 件の不具合および未定義仕様（P4）と、ロード時エフェクト制約の欠落（P9）があることが判明した。
具体的には、取り込んだ `data` 型に対する `case` の非網羅誤診、entry 経由で呼び出した別モジュール関数内の取り込み先名前未解決、`import ...::*` による無診断の名前隠蔽および自モジュール定義との衝突未定義、entry 同階層配下の未参照 `.emet` ファイルの全件検査、および `allowed_effects` 外のエフェクト（到達しない枝を含む）の実行時まで先送りされる検証である。

本 ADR はこれらの解決境界と検査時期を言語および埋め込みプロジェクト境界の仕様として修正および確定する（なお [ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) による `Decl::Import` の `ImportItems` 拡張と整合させる）。

## 調査した事項

現行 `emet`（`bd2498b`）のモジュール解決、パターン網羅性検査、スコープ解決、評価器環境構築、C ABI 設定解析、および型とエフェクトの検査を調査し、次の原因を特定した。

- **取り込んだ `data` の `case` 網羅性誤診（[src/typesys.rs](../../src/typesys.rs)、[src/pattern.rs](../../src/pattern.rs)）**：
  - `check_project_modules_with_provider_overlay_and_host`（[src/typesys.rs](../../src/typesys.rs) 6669 行）は `dep_env.export_public_into`（2128–2140 行）で型とコンストラクタを取り込み、`Expr::Case` 検査（4163–4165、4749–4751 行）で `case_scrutinee_types` を `PatternCheckContext`（6696–6700 行）へ渡す。
  - しかし `PatternCheckContext`（[src/pattern.rs](../../src/pattern.rs) 16–19 行）が外部 `data` 型のコンストラクタ定義を持たず、`PatternEnv::from_module`（41–95 行）が組込型と自モジュール内の `Decl::Data` のみ登録するため、`infer_column_domain`（361–379 行）が外部型と外部コンストラクタを `TypeDomain::Infinite` と誤判定している。
- **entry 経由呼出時の取り込み先名前解決失敗（[src/eval.rs](../../src/eval.rs)、[src/embed.rs](../../src/embed.rs)、[src/syntax.rs](../../src/syntax.rs)）**：
  - `Program::from_modules_and_host`（[src/eval.rs](../../src/eval.rs) 648–691 行）が各 `imp_mod` の `dep_parent_bindings`（`captured_env` の親環境、828–850、3174–3177 行）を構築する際、`ImportTarget::ModulePath(segs)` のみを処理して `ImportTarget::RelativePath`（[src/syntax.rs](../../src/syntax.rs) 56 行）を無視する。
  - また `src/syntax.rs` の `Decl::Import` が `ImportItems`（`::*`、`::{...}`、修飾のみ）を持たないため `import` 種別に関わらず `segs.last()` で無修飾注入し、さらに `qualified_host_functions` が `dep_parent_bindings` に入らず、`class` 既定（765 行）および `instance`（800 行）メソッドの `captured_env` が `None` になる。
- **glob 取り込みの先勝ちおよび後勝ち上書きと自定義との衝突（[src/module.rs](../../src/module.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/scope.rs](../../src/scope.rs)）**：
  - `check_cross_module_accesses`（[src/module.rs](../../src/module.rs) 1609–1649 行）は `ImportItems::All` および `Named` を診断なしで `imported_symbols.insert` により後勝ち上書きし、同一ターゲットのみを調べる `check_duplicate_and_conflicting_imports`（1245–1322 行）を素通りする。
  - [src/typesys.rs](../../src/typesys.rs)（2128–2160、6656–6694 行）も `export_public_into` で後勝ち上書きし、`load_std_module_imports`（1186 行）と `load_host_module`（1261 行）は `!contains_key` で無診断先勝ち無視を行う。ローカル定義（6764–6810 行）も自ファイル内重複のみ `E02104` を出し、import 名との衝突を診断しない。なお暗黙 `Prelude`（`build_base` 958–961 行）は既存テスト（`tests/adr0003.rs` の `fmap`/`eq`/`pure`/`bind` 再定義等）で意図的に上書きされる契約がある。
- **取り込み閉包外 `.emet` ファイルの一括検査（[src/module.rs](../../src/module.rs)、[src/typesys.rs](../../src/typesys.rs)）**：
  - `ProjectLoader::discover_package_modules`（[src/module.rs](../../src/module.rs) 957–1002 行）は `src_dir = entry_file.parent()` 配下の全 `.emet` ファイルを `collect_emet_files_with_provider`（1989–2009 行）で無条件ロードし、`resolve_all_imports`（1099–1118 行）の修飾アクセス検査は `package`、`self`、`super`、および `std` のみを辿り依存パッケージ名を辿らない。
- **`allowed_effects` のロード時検査欠落および C ABI 設定上書き（[src/embed.rs](../../src/embed.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/ffi.rs](../../src/ffi.rs)、[src/explain.rs](../../src/explain.rs)）**：
  - `EmbedEngine::load_project`（[src/embed.rs](../../src/embed.rs) 277–282 行）からプロジェクト検査へ `allowed_effects` が渡されず、`load_host_module`（[src/typesys.rs](../../src/typesys.rs) 1252–1274 行）は `HostFunctionSpec::required_effect` をエフェクト行へ載せていない。
  - さらに [src/ffi.rs](../../src/ffi.rs) の `parse_files_and_config`（731–734 行）は `EvalConfig::default()` を起点に構築するため、`emet_load_memory_project` へ設定片（例 `{"closure_only": true}`）だけを渡すと `engine` の `allowed_effects` が消える問題がある。
  - なお [src/explain.rs](../../src/explain.rs)（526 行）の `E04008` は `Ambiguous effect operation` として既に使われており、`E04010` 以降が未使用である。

## 実装すること

### 1. 取り込み `data` 網羅性と entry 経由モジュール解決の修正（`src/pattern.rs`, `src/typesys.rs`, `src/eval.rs`, `src/embed.rs`）

- **外部 `data` 定義の `PatternCheckContext` 供給（[src/pattern.rs](../../src/pattern.rs), [src/typesys.rs](../../src/typesys.rs)）**：
  - `PatternCheckContext` に外部（取り込みおよびホスト提供）の `data` 型定義（型名、型引数数、全コンストラクタ名と引数リスト）を追加し、`check_project_modules_with_provider_overlay_and_host` で `TypeEnv` から当該モジュールへ可視な全 `CtorDef` を構築して引き渡す。
  - `PatternEnv::from_module_with_context` で外部 `data` 型を有限ドメイン `TypeDomain::Data` として登録し、すべてのコンストラクタを網羅した `case` が不足誤診を出さず、逆にコンストラクタを 1 つ欠いた場合は従来どおり非網羅を報告するようにする。
- **別モジュール関数内の取り込み先名前解決（[src/eval.rs](../../src/eval.rs), [src/embed.rs](../../src/embed.rs)）**：
  - `Program::from_modules_and_host` が `ImportedEvalModule` ごとの `dep_parent_bindings` を構築する際、解決済み `ProjectResolution`（各モジュールの解決済み `ModuleImports` における `ModulePath` と `RelativePath` の双方、ならびに `ImportItems::{All, Named, Module, Empty}` の区分）に従って、公開関数、データコンストラクタ、`std::*` 関数、ホストモジュール定義（`qualified_host_functions` を含む）、および依存パッケージ由来定義を正確に束縛する。
  - 取り込んだモジュール上の `class` 既定実装、型クラスインスタンスメソッド、およびクロージャも、定義モジュールの `dep_parent_bindings`（親環境参照）を保持して評価できるようにし、entry から呼んだ別モジュール関数内部の名前解決が欠落しないようにする。

### 2. 明示 `import` 間の隠蔽や衝突およびローカル定義衝突の診断（`src/module.rs`, `src/typesys.rs`, `src/scope.rs`, `src/explain.rs`）

- **明示 `import` 同士の非修飾名衝突診断 `E03011`**：
  - 衝突判定対象は「非修飾名を現モジュール空間へ持ち込む明示取り込み（`ImportItems::All` すなわち `import M::*`、および `ImportItems::Named` すなわち `import M::{a, b}`）」のみとする。修飾専用取り込み（`import M`）および空の取り込み（`import M ()`）は非修飾名を空間へ入れないため対象外とする。
  - 値名前空間（関数、値、データコンストラクタ、クラスメソッド、エフェクト操作）および型レベル名前空間（`data` 型、`type` 別名、`class`、`effect`）のそれぞれについて、異なる元モジュールから 2 つ以上の非修飾明示取り込みによって同一非修飾名が導入される場合、無診断上書きや先勝ち無視をやめ、後出 `import` のスパンへ `E03011` を報告する。なお自動注入される暗黙 `Prelude` は明示 `import` に含めず、同じ元モジュールまたは明示重複との区別を厳密に保つ。
- **自ファイル定義と明示 `import` との名前衝突診断 `E03012`**：
  - ファイル内の最上位宣言（関数、値、`data`、`type`、`class`、`effect`、およびコンストラクタ；なおレコードフィールド名は所属コンストラクタ内に閉じており非修飾トップ空間へ入らないため対象外）が、同一ファイル内の明示的 `import M::*` または `import M::{x}` で導入された同名前空間の識別子と重なる場合、`E03012` を報告して無診断シャドーイングを禁止する。
  - 自動注入の暗黙 `Prelude`（`tests/adr0003.rs` 等のクラスメソッド再定義互換）、修飾専用 `import M`、および空の取り込み `import M ()` は `E03012` の対象外とする。
  - [src/explain.rs](../../src/explain.rs) へ `E03011`、`E03012`、および下記 `E04010` を登録する。

### 3. 取り込み閉包限定検査とロード時静的 `allowed_effects` 検査（`src/module.rs`, `src/embed.rs`, `src/ffi.rs`, `src/typesys.rs`）

- **entry 取り込み閉包限定ロード設定 `closure_only`（[src/module.rs](../../src/module.rs), [src/embed.rs](../../src/embed.rs), [src/ffi.rs](../../src/ffi.rs)）**：
  - `EvalConfig` に `closure_only: bool`（既定値 `false`、既存の `emet check` 全ファイル検査互換を維持）を追加し、`emet_load_memory_project` の `config` マップ内キー `"closure_only"` を読み取る。あわせて [src/ffi.rs](../../src/ffi.rs)（731–734 行）の `parse_files_and_config` が `EvalConfig::default()` ではなく `&eng.inner.eval_config` をベースに上書き構築するよう修正し、`"closure_only": true` のみ指定しても `EmetEngine` に事前設定した `allowed_effects` が失われないようにする。
  - `closure_only: true` のとき、`ProjectLoader::discover_package_modules`（[src/module.rs](../../src/module.rs) 955–1002 行）は現在パッケージの `entry_file` のみを初期集合とし、依存パッケージを含む全パッケージで `collect_emet_files_with_provider` による `src_dir` 配下全走査を行わない。
  - 依存パッケージモジュールおよび同パッケージ他モジュールは、`resolve_all_imports` の BFS（Breadth-First Search、幅優先探索）で到達した `import` 宣言および修飾パスアクセス（`package`、`self`、`super`、`std` に加え宣言済み `manifest.dependencies` の依存パッケージ名 `<dep>::...` を含む）だけオンデマンドに `ensure_module_loaded` でロードおよび型検査する。entry 同ディレクトリの未参照 `.emet` に構文または型エラーがあっても読み込みを失敗させない。
- **プロジェクト読み込み時の `allowed_effects` 静的検査（[src/embed.rs](../../src/embed.rs), [src/typesys.rs](../../src/typesys.rs)）**：
  - `EmbedEngine::load_project` から `self.eval_config.allowed_effects.as_ref()` を `check_project_modules_with_provider_overlay_and_host` へ渡す。
  - `load_host_module`（[src/typesys.rs](../../src/typesys.rs) 1252–1274 行）は `HostFunctionSpec::required_effect` を該当関数型スキームのエフェクト行へ登録し、標準エフェクト組込関数およびホスト関数呼出の静的効果伝播を漏れなく追跡する。
  - `allowed_effects` が `Some(allowed)` のときは、読み込んだモジュール閉包内の全関数宣言（entry の全公開宣言および補助関数、ならびに閉包内参照関数）の型スキームおよび全式ノード（定数条件で到達しない分岐 `False ? perform Time.now () : ()`、未到達 `case` 節、および高階効果多相関数 `String.map` 等への具体的な効果引数渡しを含む）を検査する。ローカル `handle ... with` で捕捉されない限り、`allowed` に含まれないあらゆる具体的エフェクト（組込保護エフェクト、`BuiltinTestEffects`、ユーザー定義 `effect`、および登録ホストエフェクト）の使用が検出された時点で診断コード `E04010` を発行し、ロード時点で拒否する。

## 実装しないこと

- 既存 `emet check` CLI における既定の全ファイル走査（`closure_only: false`）の廃止。
- 暗黙 `Prelude` 識別子に対するローカル関数名や型クラスメソッド名の上書き（`tests/adr0003.rs` 等）の禁止。
- Golem 専用の `golem::prelude` パスや診断プレフィックス `"emet/"` の `emet` 本体への実装。

## 不変条件

- I1: 別モジュールから `import` した `data` 型のすべてのコンストラクタを網羅する `case` 式は非網羅診断を出さず、1 つでも欠いた `case` 式は従来どおり非網羅診断を出す。
- I2: entry から他モジュールの公開関数を呼び出し、その関数本体が定義元の `import M`（相対パス、`std::*`、ホストモジュール、`::*`、および `::{...}` を含む）や型クラスメソッドを参照する場合、評価は未解決エラーにならず正しい値を返す。
- I3: 非修飾名を導入する 2 つの明示 `import`（`import A::*`、`import B::*`、`import A::{x}` 等）間の同一名前空間衝突（`E03011`）、およびファイル内宣言と明示 glob または名前指定取り込みとの同一名前空間衝突（`E03012`）は、修飾専用 `import M` や暗黙 `Prelude` と区別したうえで静的診断として報告される。
- I4: `closure_only: true` 設定時のプロジェクト読み込みは entry からの取り込み閉包外にある不正 `.emet` ファイルで失敗せず（かつ設定マージにより `EmetEngine` の `allowed_effects` を維持する）、閉包内の未到達枝を含む関数における `allowed_effects` 外エフェクト使用は呼び出し前（`load_project` / `emet_load_memory_project`）に `E04010` で拒否される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 別モジュール `Boxed = One Int \| Two Bool` を取り込んだ `main` の `case` 全網羅 | 非網羅診断が出ず正常評価される | I1 |
| `entry` がモジュール A を呼び、A 内部で A の `import B` と相対パス `./c.emet` を呼ぶ | 名前解決に失敗せず期待値を返す | I2 |
| `import A::*; import B::*`（同名 `f`）、および `import A::*; x = 1`（`A` が `x` 公開） | それぞれ `E03011` および `E03012` の診断エラーが返る | I3 |
| 同階層に構文エラー `unused.emet` を置き `closure_only: true` でロード | エラーにならず正常に読み込まれる | I4 |
| `allowed_effects: ["GolemEnv"]` で `f b = b ? perform Time.now () : ()`（未使用枝に `Time`）をロード | 呼び出し前に `load_project` 時点で `E04010` が返る | I4 |

## 受けいれ条件

- A1: [src/pattern.rs](../../src/pattern.rs)、[src/typesys.rs](../../src/typesys.rs)、および [src/eval.rs](../../src/eval.rs) が取り込み `data` の網羅性と別モジュール関数内の取り込み先名前解決を修正し、既存テストをすべて維持する（判定 P4 前半）。
- A2: [src/module.rs](../../src/module.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/scope.rs](../../src/scope.rs)、[src/embed.rs](../../src/embed.rs)、および [src/ffi.rs](../../src/ffi.rs) が `E03011` と `E03012` 衝突診断、`closure_only` 閉包設定、およびロード時 `E04010` `allowed_effects` 検査を実装し、[src/explain.rs](../../src/explain.rs) へ登録する（判定 P4 後半および P9）。
- A3: [docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) を更新し、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` 契約を通過する。

## テスト設計

- 統合テスト `tests/adr0035.rs` で次の識別子名テストを実装する。
  - `adr0035_i1_imported_data_case_exhaustiveness_no_false_positive`（外部 `data` の全網羅無診断および一部欠落時の診断拒否を検証）
  - `adr0035_i2_imported_function_runtime_resolves_its_own_imports`（entry -> モジュール A -> 相対パス/`std::`/ホスト/型クラスの呼び出し連鎖評価を検証）
  - `adr0035_i3_glob_import_shadowing_and_local_definition_collisions_diagnosed`（`E03011`/`E03012` の値および型名前空間衝突と、修飾専用 `import M`、`import ()`、および暗黙 `Prelude` の非衝突を検証）
  - `adr0035_i4_closure_only_discovery_and_load_time_allowed_effects_dead_branch`（`closure_only: true` での閉包外不正ファイル無視、`dep::fn` 閉包到達、および未使用枝と効果多相高階呼び出しを含む `allowed_effects` ロード時 `E04010` 拒否を検証）
  - `adr0035_a1_pattern_env_and_dep_parent_bindings_end_to_end`（複数層取り込みの `data` 網羅性と `dep_parent_bindings` 整合を検証）
  - `adr0035_a2_c_abi_closure_only_and_load_time_effect_enforcement`（C ABI `emet_load_memory_project` 経由で `engine` の `allowed_effects` を保持したまま `closure_only` とロード時効果制限が効くことを検証）
  - `adr0035_a3_docs_specs_readme_explain_and_musl_synced`（`explain` 登録、文書更新、および `musl` 契約を検証）

## トレードオフ

- **`closure_only` の明示オプション化と既定維持**：既定を `closure_only: true` に変えると既存の `emet check` 全プロジェクト検証期待と衝突するため、設定オプションとして追加し、既定動作を保ったまま Golem 側の要件を満たす。
- **暗黙 `Prelude` と明示 `import` の分離検査**：暗黙組み込みに対してローカル同名禁止を課すと既存テスト（`tests/adr0003.rs` 等）の後方互換が壊れるため、衝突診断は明示的な `::*` と `::{...}` の取り込みへ厳密に限定する。

## 参考文献

- [ADR 0002: プロジェクト構成とモジュール解決規則](0002-project-manifest-and-module-resolution.md)
- [ADR 0004: Koka 風 Algebraic Effect と開放行変数明示記法および未処理エフェクト検査](0004-algebraic-effects-and-open-row-syntax.md)
- `tett23/golem` `docs/adr/0659-embed-tett23-emet.md`（P4、P9）
