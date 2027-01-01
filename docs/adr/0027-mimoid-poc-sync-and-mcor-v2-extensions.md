# ADR 0027: `mimoid` 最新 PoC（`ADR 0019`–`ADR 0023`）への追従と `MCOR` v2 拡張統合

Status: superseded [{"part":"実装すること","by":["docs/adr/0038-mimoid-head-sync-and-compile-options.md"],"kind":"supplement","note":"mimoid HEAD (840acc9) への rev 更新、fuzz/Cargo.lock 同期、および CompileOptions::default() 継承追従を追加"},{"part":"不変条件の I3 のうち、循環しない `where` の 0 引数束縛を `StrictCycleError` の `LetRec` にする決まり","by":["docs/adr/0189-evaluate-where-bindings-when-requested-in-compiled-code.md"],"kind":"replace"}]

## 文脈

[ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md) によって `emet` は `tett23/mimoid` を依存ゼロの Rust ライブラリとして組み込んだが、[Cargo.toml](../../Cargo.toml)（14 行）が固定しているリビジョンは `55a52b65ada9d6a71fe9c3d6fd1d3cb8d678d080`（`tett23/mimoid ADR 0018` 完了時点）に留まっている。
その後 `tett23/mimoid` では PoC として `tett23/mimoid ADR 0019` から `ADR 0023` までの拡張が進み、一般相互再帰（`LetRec`）、`Float64` と拡張プリミティブ、可変配列や同期例外、およびマルチモジュール静的リンクが実装された。

このまま古い `rev` に留まると、`tett23/mimoid` の最新バックエンド機能や `src/mssa.rs` の最適化バグ修正を享受できず、`MCOR` v2 バイナリ仕様も両リポジトリ間で乖離する。
本 ADR は、`tett23/mimoid` の最新 PoC 実装へ追従し、破壊的変更への対処、`MCOR` v2 拡張と形式検証の同期、相互再帰 `where` 束縛の `LetRec` 降下、およびマルチモジュール `.mcor` リンク統合を定める（採択時に [ADR 0016](0016-emit-binary-mcore-ir.md)、[ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md)、[ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md)、および [ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md) への補足関係を記録する）。

## 調査した事項

ローカルチェックアウト済みの `tett23/mimoid`（`HEAD` = `0c10582`、作業ツリーに未コミット差分あり）および現行の `emet`（`b420958`）を調査し、次の一次事実を確かめた。

- **`tett23/mimoid` の最新 PoC 範囲とリポジトリ状態**：ローカルの `tett23/mimoid` は `origin/main`（`55a52b6`）より 6 コミット先の `0c10582` にあり、`tett23/mimoid ADR 0019`（一般 `LetRec` と更新可能サンク `TAG_THUNK` ならびに `ERR_CYCLIC_THUNK = 3`）、`ADR 0020`（非ボックス化 `Float64`、`FloatLit`、および拡張 `PrimOp` タグ `14..=47`）、`ADR 0021`（可変データ構造と `While`、`Throw`、`TryCatch`、および `PrimOp` タグ `48..=58`）、`ADR 0022`（`link_frontend_modules`、`link_mcore_binaries`、`compile_mcore_binaries`、および未到達非公開関数除去）、ならびに `ADR 0023`（`languages/` 配下の独立ワークスペース群と `src/mssa.rs` の `cse_ssa` `Dup` 欠落修正）が実装されている。さらに作業ツリーには `src/native/aarch64.rs`（3798, 4260 行周辺）および `src/native/x86_64.rs`（3995, 4460 行周辺）での `Call` と `TailCall` 未定義関数検査を含む未コミット差分が存在し、`0c10582` 以降はまだ GitHub `origin/main` へプッシュされていない。
- **`Cargo.toml` と破壊的 API 変更**：`tett23/mimoid` のルート `Cargo.toml`（1–14 行）は `[dependencies]` が空かつ `default = ["emet-frontend"]` のままであり、`languages/` は独立ワークスペースとして分離されている。一方、`mimoid::ValType` に `Float64` バリアントが追加されたため、`emet` の [src/ffi.rs](../../src/ffi.rs)（1175–1183 行）の `mimoid_val_type_str` は `match` が非網羅となり `rev` 更新時にそのままではコンパイルできない。なお、`ResourceLimits`、`CompileOptions`、および `AbiManifest` 自体のフィールド構造は変わっていない。
- **`MCOR` v2 の拡張仕様**：`tett23/mimoid` の `src/frontend_ir.rs`（10–25、97–101、1002–1021、1270–1319、1984–2007、2306–2439、2731–2761、3274–3323、3389–3428 行）では、`MCORE_BIN_KNOWN_FLAGS_V2` が `0x0003` から `0x001F`（`0x0004` `LETREC`、`0x0008` `EXT_V2`、`0x0010` `MUT_EXC_V2` を追加）へ拡大した。値型には `Float64`（ワイヤタグ `5`）、式には `LetRec`（タグ `25`、`bindings.len(): uleb128`、各 `(name_id: uleb128, cycle_mode: u8, value: expr)`、`body: expr`、空名と重複名を拒否）、`FloatLit`（タグ `26`、リトルエンディアン 8 バイト）、`While`（タグ `27`）、`Throw`（タグ `28`）、および `TryCatch`（タグ `29`、`catch_var: name_id`）が追加され、`PrimOp` は `14..=58` まで拡張された。すべて `schema_version >= 2` 限定であり、これらを使わない従来モジュールは従来と同じヘッダとフラグで出力される。
- **現行 `emet` のモデルおよび形式検証とのギャップ**：[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)（20–81 行および 165–257 行）は `MCORE_BIN_KNOWN_FLAGS_V2 = 0x0003`、`FrontendValType` タグ `0..=4`、`FrontendPrimOp` タグ `0..=13`、`FrontendExpr` タグ `0..=24` のみを持つ。[formal/McoreIr.lean](../../formal/McoreIr.lean)（186–242、451–475 行）も `v2KnownFlagsMask := 3` と `decodeExprFuel` タグ `0..=24` のみを証明している。また、[src/compiler/mcore.rs](../../src/compiler/mcore.rs)（1469–1476 行）の 0 引数 `where` 束縛は常に入れ子の単一 `LetThunk` として降下されており、相互再帰 `LetRec` を出力していない。

## 実装すること

### 1. `Cargo.toml` の `mimoid` 追従と破壊的 API 更新（[Cargo.toml](../../Cargo.toml)、[src/ffi.rs](../../src/ffi.rs)）

- [Cargo.toml](../../Cargo.toml) の `mimoid` `rev` を、GitHub の `tett23/mimoid` `origin/main` へプッシュされた `ADR 0019`–`ADR 0023` 到達後かつ `src/native/{aarch64,x86_64}.rs` 未定義関数検査を含む確定コミット SHA へ更新し、`Cargo.lock` を再固定する。この更新でも `default-features = false`、`[dependencies]` が `mimoid` のみであること、および `x86_64-unknown-linux-musl`（`+crt-static`）での動的 C ライブラリ非依存契約は維持する。
- [src/ffi.rs](../../src/ffi.rs) の `mimoid_val_type_str` へ `MimoidValType::Float64 => "float64"` を追加し、`AbiManifest` CBOR シリアライザの網羅性を回復する。

### 2. `MCOR` v2 プロトコルの拡張統合（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、[src/compiler/mod.rs](../../src/compiler/mod.rs)、[src/compiler/mssa.rs](../../src/compiler/mssa.rs)）

- [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) にヘッダフラグ定数 `MCORE_BIN_FLAG_LETREC = 0x0004`、`MCORE_BIN_FLAG_EXT_V2 = 0x0008`、および `MCORE_BIN_FLAG_MUT_EXC_V2 = 0x0010` を追加し、`MCORE_BIN_KNOWN_FLAGS_V2` を `0x001F` へ拡大する。
- `FrontendValType::Float64`（ワイヤタグ `5`）、`FrontendRecBinding { name: String, cycle_mode: CycleMode, value: Box<FrontendExpr> }`、`FrontendExpr::LetRec { bindings: Vec<FrontendRecBinding>, body: Box<FrontendExpr> }`（タグ `25`）、`FrontendExpr::FloatLit(f64)`（タグ `26`、`to_bits()` 基準の等価判定）、`FrontendExpr::While { cond: Box<FrontendExpr>, body: Box<FrontendExpr> }`（タグ `27`）、`FrontendExpr::Throw(Box<FrontendExpr>)`（タグ `28`）、`FrontendExpr::TryCatch { body: Box<FrontendExpr>, catch_var: String, handler: Box<FrontendExpr> }`（タグ `29`）、および `FrontendPrimOp` タグ `14..=58` を反復エンコーダ、反復デコーダ（`MCORE_MAX_EXPR_DEPTH = 4096` 上限付き）、および構造検証へ追加する。
- `LetRec` で空の束縛名または同一 `LetRec` ブロック内の重複束縛名が与えられた場合は `E09008` で拒否し、タグ `5`（`Float64`）、式タグ `25..=29`、およびプリミティブタグ `14..=58` が `schema_version == 1` のストリームに現れた場合は `E09006` で拒否する。これら新規要素を含まないモジュールは、従来どおり `schema_version = 1`（`flags = 0`）または `0x0003` 以内の v2 ヘッダで直列化する。
- `compile_and_run_compiled`（[src/compiler/mod.rs](../../src/compiler/mod.rs) 368 行）および `lower_mcore_to_mssa`（[src/compiler/mssa.rs](../../src/compiler/mssa.rs) 227 行）の VM 経路で `LetRec` や拡張プリミティブ（`14..=58`）など VM 未対応要素に遭遇した場合は、黙って誤った値を返さず構造化エラーとして明示的に失敗させる（AOT コンパイル経路は `mimoid` がこれらを完全処理する）。

### 3. 相互再帰 `where` の `LetRec` 降下とマルチモジュールリンク統合（[src/compiler/mcore.rs](../../src/compiler/mcore.rs)、[src/compiler/mod.rs](../../src/compiler/mod.rs)、[src/embed.rs](../../src/embed.rs)）

- [src/compiler/mcore.rs](../../src/compiler/mcore.rs) へ `CoreExpr::LetRec` を追加し、関数内の 2 つ以上の 0 引数 `where` 束縛間に前方参照または相互参照を含む場合に限り、従来の 0 引数 `where` 束縛（[src/compiler/mcore.rs](../../src/compiler/mcore.rs) 1472 行）と同じ `CycleMode::StrictCycleError` を付与した単一の `CoreExpr::LetRec` として構築し `FrontendExpr::LetRec`（`MCORE_BIN_FLAG_LETREC = 0x0004`）へ降下する。これにより、`MakeCon` と `Closure` からなる相互再帰 `where` 束縛は `mimoid` の Tarjan SCC 骨格パッチ経由でコンパイル可能となる一方、計算式が循環する場合は従来どおり `LowerError`（`E09008`）として拒否される。循環や前方参照を含まない単一 `where` 束縛および単独の自己再帰 `where` 束縛は従来どおり単一 `LetThunk`（`CycleMode::StrictCycleError`）を維持する。
- [src/compiler/mod.rs](../../src/compiler/mod.rs) に `link_mcore_binaries_with_mimoid`（および CLI ビルド設定 `BuildConfig::link_mcors` と `emet build --link-mcor <PATH>` の反復指定）を追加し、`mimoid::link_mcore_binaries` と `mimoid::compile_mcore_binaries` によって複数の `.mcor` バイナリを静的結合してターゲット出力へコンパイルできるようにする（重複定義衝突などの `CompileErrorKind::Validation` は `E09008` へ写像する）。
- [src/embed.rs](../../src/embed.rs) に `EmbedEngine::link_and_compile_mcore_binaries(&self, binaries: &[&[u8]], opts: &EmbedCompileOptions) -> Result<CompiledProgramArtifact, DiagnosticBag>` を追加し、インメモリ `.mcor` 群の静的リンクと `AbiManifest` 付き AOT コンパイルを提供する。

### 4. Lean 4 形式検証モデルの拡張（[formal/McoreIr.lean](../../formal/McoreIr.lean)、[docs/research/formal-verification-models.md](../research/formal-verification-models.md)）

- [formal/McoreIr.lean](../../formal/McoreIr.lean) の `v2KnownFlagsMask` を `3` から `31`（`0x001F`）へ更新し、既存の `v2_flags_within_known_mask`（上限 `3` から `31` へ更新）および `invalid_v2_flags_rejected`（下限 `3 < flags` から `31 < flags` へ更新）を拡張済みマスクに合わせて証明する（既存テストが参照する `validHeaderFlags`、`validBigIntWords`、`mcoreIrV2_leaf_tags_depth_one`、および `handlerKind_*` の定理名は維持する）。
- `validValTypeTag`（`ver == 1` なら `tag ≤ 3`、`ver == 2` なら `tag ≤ 5`）と `validPrimOpTag`（`ver == 1` なら `tag ≤ 13`、`ver == 2` なら `tag ≤ 58`）を追加して検証定理を与える。
- `decodeExprFuel` をタグ `0..=29` へ拡張する。`FloatLit`（`26`）は葉ノード、`Throw`（`28`）は単項ノード、`While`（`27`）と `TryCatch`（`29`）は二項ノード、`LetRec`（`25`）は束縛数に応じた束縛式リスト走査と本体走査を持つ相互ノードとしてモデル化し、すべてのタグについて `decodeExprFuel_depth_le`（深さ `4096` 境界の停止性）を `sorry` と `admit` なしで証明する。合わせて [docs/research/formal-verification-models.md](../research/formal-verification-models.md)（132 行目の `flags <= 3` 記述を含む）の対応表を更新する。

## 実装しないこと

- GitHub `origin/main` へ未プッシュのローカル `mimoid` を `path = "../mimoid"` で [Cargo.toml](../../Cargo.toml) へ直参照すること（必ずプッシュ後の `git` + `rev` 固定のみを使う）。
- `tett23/mimoid` の `languages/` 配下の 6 言語コンパイラ群および `libpeghs` 専用リンクスクリプトの `emet` 本体への取り込み。
- `emet` 言語表面構文への `Float` リテラル、ミュータブル参照、命令型 `while`、または同期例外構文の追加（本 ADR は `MCOR` v2 とバックエンド表現の同期および既存 `where` 相互再帰の `LetRec` 化に留める）。

## 不変条件

- I1: [Cargo.toml](../../Cargo.toml) の `mimoid` 更新後も `[dependencies]` は `mimoid`（`default-features = false`）のみであり、CI の `x86_64-unknown-linux-musl`（`+crt-static`）ビルドは動的 `libc`、`libssl`、`libcrypto`、および `libresolv` を含まず通過する。
- I2: [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) は `MCORE_BIN_KNOWN_FLAGS_V2 = 0x001F`、`FrontendValType`（`0..=5`）、`FrontendPrimOp`（`0..=58`）、および `FrontendExpr`（`0..=29`）について、v2 専用要素を含む場合のみ `schema_version = 2` と対応フラグを付与して往復一致させ、`v1` ストリームへの混入（`E09006`）、未知フラグ（`0x0020` 以上、`E09004`）、`LetRec` の空名および重複束縛名（`E09008`）、ならびに深さ `4097` 以上（`E09007`）を拒否する。
- I3: 相互再帰または前方参照を持つ `where` 束縛群は `CycleMode::StrictCycleError` 付き `FrontendExpr::LetRec`（フラグ `0x0004`）へ降下されて `mimoid` でコンパイル可能になり、複数 `.mcor` バイナリの静的リンクは重複衝突を `E09008` で拒否しつつ有効モジュールを結合して実行可能成果物を生成する。
- I4: [formal/McoreIr.lean](../../formal/McoreIr.lean) は `sorry` と `admit` を一切含まず、`validHeaderFlags`（マスク `31`）、`validValTypeTag`、`validPrimOpTag`、およびタグ `0..=29` 対応 `decodeExprFuel_depth_le` が `lean formal/McoreIr.lean` で終了コード `0` を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 新 `mimoid` `rev` 固定下の `[dependencies]` と静的 `musl` ビルド | `mimoid` 以外の依存がなく動的 C ライブラリ依存も検出されない | I1 |
| `v1` 互換式、`Float64` / `FloatLit` / `LetRec` / `While` / `Throw` / `TryCatch` / `PrimOp` `14..=58`、不正フラグ `0x0020`、および空や重複の `LetRec` | 従来式は `v1`（または旧 v2）、新機能は `v2` 対応フラグで往復し、不正入力のみ `E09004` / `E09006` / `E09008` / `E09007` となる | I2 |
| 相互再帰 `where` 束縛、有効な複数 `.mcor` 連結、および同名別定義の `.mcor` 衝突 | 相互再帰 `where` が `LetRec` 経由でコンパイルでき、有効連結は成果物を生成し、衝突連結は `E09008` で拒否される | I3 |
| `formal/McoreIr.lean` の型検査および `sorry` と `admit` の検査 | マスク `31` とタグ `0..=29` の定理が終了コード `0` で通過する | I4 |

## 受けいれ条件

- A1: `tett23/mimoid` の確定 `rev` 更新後、全ターゲットで `cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルドが通過し、[src/ffi.rs](../../src/ffi.rs) が `Float64` を含む `AbiManifest` を出力できる。
- A2: `MCOR` v2（フラグ `0x001F`、`LetRec`、`FloatLit`、`Float64`、`While`、`Throw`、`TryCatch`、および `PrimOp` `14..=58`）の往復と拒否テスト、相互再帰 `where` 降下テスト、`--link-mcor` / `EmbedEngine::link_and_compile_mcore_binaries` 結合テスト、および `lean formal/McoreIr.lean` がすべて通過する。
- A3: [docs/specifications.md](../specifications.md)、[docs/research/formal-verification-models.md](../research/formal-verification-models.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が最新契約に同期される。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で `tests/adr0027.rs` に実装する。
  - `ADR 0027 I1: Cargoのmimoid最新rev固定と静的musl非libcビルドおよびFloat64_C_ABIが通る`
  - `ADR 0027 I2: MCOR_v2拡張フラグ0x001Fとタグ25_29およびPrimOp58の往復と境界拒否が一致する`
  - `ADR 0027 I3: 相互再帰whereのLetRec降下とマルチモジュールlink_mcor結合および衝突拒否が一致する`
  - `ADR 0027 I4: formal_McoreIr_v2拡張マスク31とタグ29停止性がsorryなしで通過する`
  - `ADR 0027 A1: mimoid最新PoC追従後のAbiManifestとclippyと全テストが通過する`
  - `ADR 0027 A2: Float64とLetRecとWhileとThrowとリンクのmimoidコンパイル結合が通過する`
  - `ADR 0027 A3: 仕様書と形式検証対応表とREADMEの整合を含む全契約が通る`

## トレードオフ

- `tett23/mimoid` の `0c10582` 以降が GitHub `origin/main` へ未プッシュであるため、`emet` 側で本 ADR を即時に `--locked` 実装へ移すには先に `tett23/mimoid` の対象コミットをプッシュする必要がある。ただし、ローカル依存（`path = ...`）を許さず `git` + `rev` 固定を維持することで、任意の検証環境および CI における再現可能性を保証できる。
- `MCOR` v2 の拡張型（`Float64`、`While`、`Throw`、`TryCatch`、および拡張 `PrimOp` `14..=58`）を `src/compiler/mcore_ir.rs` と `formal/McoreIr.lean` に先行統合することで、`emet` 側で将来これらを使う際にもバックエンド境界の再工事を不要にできる一方、`v2KnownFlagsMask` と式タグ数が増える分のデコーダおよび Lean モデルの保守コストが生じる。

## 参考文献

- [ADR 0016: バイナリ形式 `mcore-ir` の生成、`--emit mcore-ir`、および形式検証](0016-emit-binary-mcore-ir.md)
- [ADR 0017: フル言語機能対応の `mcore-ir` 降下、パッケージ単位解決、およびバックエンド連携](0017-full-language-mcore-ir-lowering-and-package-build.md)
- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- [ADR 0025: `mimoid` クレートのライブラリ統合、`MCOR` v2 対応、および埋め込み AOT コンパイル API](0025-mimoid-library-backend-and-mcor-v2.md)
- [ADR 0026: `peg-hs` rc10 ライブラリ（`libpeghs`）の C ABI 統合とインプロセス解析](0026-peg-hs-rc10-libpeghs-integration.md)
- `tett23/mimoid` `docs/adr/0019-general-letrec-and-updatable-thunks.md`〜`0023-peghs-libpeghs-language-frontends.md`（ローカル `0c10582`）
