# ADR 0025: `mimoid` クレートのライブラリ統合、`MCOR` v2 対応、および埋め込み AOT コンパイル API

Status: superseded [{"part":"実装すること","by":["docs/adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md"],"kind":"supplement","note":"mimoid 最新 PoC への rev 更新、MCOR v2 拡張フラグ 0x001F とタグ 25..=29、LetRec 降下、およびマルチ .mcor 静的リンクを追加"},{"part":"実装すること、I3、不変条件の表、テスト設計","by":["docs/adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md"],"kind":"replace","note":"整数のリテラルを E09001 で拒む境を、65 語以上から 65537 語以上に変える"}]

## 文脈

[ADR 0016](0016-emit-binary-mcore-ir.md)、[ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md)、[ADR 0023](0023-builtin-package-wasm-build-and-target-boundaries.md)、および [ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md) の段階では、`tett23/mimoid` は外部 CLI バイナリとしてのみ提供されていた。
そのため `emet` は、`--mimoid` または `--emetc` が未指定のときにネイティブターゲットと `wasm32-wasip2` を `E09009` で拒否し、組み込み API の [EmbedEngine](../../src/embed.rs) と [LoadedProgram](../../src/embed.rs) は `MCOR`（`mcore-ir` のバイナリ形式）v1 の出力とインタプリタ評価だけを備えていた。

その後 `tett23/mimoid`（`55a52b6`、`tett23/mimoid ADR 0016`、および `tett23/mimoid ADR 0018`）が外部クレート依存ゼロの Rust ライブラリとして整備された。
これにより、`mimoid` は `MCOR` v2（`host_effects`、`HostOpaque`、`BigIntLit`）、決定論的燃料計量と深さ上限（`ResourceLimits`）、`AbiManifest`（カスタムセクション `mimoid.abi.v1`）、および第 1 級ターゲット 7 種（`wasm32-unknown-unknown`、`wasm32-wasip1`、`wasm32-wasip2`、`aarch64-apple-darwin`、`aarch64-unknown-linux-gnu`、`x86_64-unknown-linux-gnu`、および `x86_64-unknown-linux-musl`）向けのインメモリ生成を提供できるようになった。
本 ADR は、`mimoid` クレートを `emet` に直接組み込み、`emet build` のコード生成、`MCOR` v2 符号化と形式検証、および `emet::embed` と C ABI の AOT コンパイル機能を統合する方針を定める（採択時に [ADR 0007](0007-standard-library-and-independent-runtime.md)、[ADR 0010](0010-linux-syscall-vdso-and-macos-trust.md)、[ADR 0016](0016-emit-binary-mcore-ir.md)、[ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md)、[ADR 0023](0023-builtin-package-wasm-build-and-target-boundaries.md)、および [ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md) への補足または更新関係を記録する）。

## 調査した事項

`tett23/mimoid`（コミット `55a52b6`）および現行の `emet` `main`（`aee22ed`）を調査し、次の一次事実を確かめた。

- **`mimoid` の依存関係と静的 `musl` 互換**：`tett23/mimoid`（`55a52b6`）の `Cargo.toml`（1–14 行）は `[dependencies]` が空であり、`default = ["emet-frontend"]`、`emet-frontend = []`、`c-abi = []` を定義する。`cargo check --no-default-features --target x86_64-unknown-linux-musl` は終了コード `0` で通過し、ライブラリモジュール内には一時ファイル生成や `Command::new` のプロセス起動が存在しない。
- **公開 API と `OptimizationStats` の違い**：`mimoid`（`55a52b6`）の `src/lib.rs`（35–648 行）は `TargetTriple`、`EmitKind`（`Auto`、`Exe`、`Obj`、`StaticLib`、`SharedLib`）、`MeteringMode`、`TrapMode`、`HostDispatchMode`、`ResourceLimits`、`CompileOptions`（`for_embedding()` を含む）、`AbiManifest`、`CompileOutput`、`CompileErrorKind`、および `compile_mcore_binary` を公開する。ただし、`mimoid::mcore::OptimizationStats`（`55a52b6` `src/mcore.rs` 178–200 行の 21 フィールド）と `emet::compiler::mcore::OptimizationStats`（[src/compiler/mcore.rs](../../src/compiler/mcore.rs) の 5 フィールド）はフィールド構成が異なる。
- **`MCOR` v1 互換と `MCOR` v2 拡張**：[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)（19–22、1154–1200、2005–2416 行）が出力する `schema_version = 1` と `flags = 0`、`PrimOp` タグ `0..=13`、`FrontendExpr` タグ `0..=22`、`ValType` タグ `0..=3`、および `MCORE_MAX_EXPR_DEPTH = 4096` は `mimoid` の `parse_frontend_core_binary` と一致する。一方、`emet` は `i64` 超過整数を `E09001`、有理数リテラルを `E09002` で拒否し、`mimoid` v2 の `HostOpaque`（タグ `4`）、`FrontendHostEffect` 表、`HostOpaqueLit`（タグ `23`）、および最大 64 ワード（`MAX_EXACT_INT_WORDS = 64`、絶対値 `2^4096` 未満）を許容する `BigIntLit`（タグ `24`、`55a52b6` `src/frontend_ir.rs` 18、1790、2828 行）を未実装である。
- **`emet` のビルド境界とテスト契約**：[.github/workflows/ci.yml](../../.github/workflows/ci.yml)（41–58 行）は `cargo clippy --all-targets --locked`、`cargo build --locked --bin emet --target x86_64-unknown-linux-musl`（`+crt-static` と動的 `libc`/`libssl`/`libcrypto`/`libresolv` 検査）、および `cargo test --locked --all-targets` を実行する。現行の [src/compiler/mod.rs](../../src/compiler/mod.rs)（153–175、252–295、466–592 行）は外部 `--mimoid` 未指定時のネイティブ 4 ターゲット（`aarch64-apple-darwin`、`aarch64-unknown-linux-gnu`、`x86_64-unknown-linux-gnu`、`x86_64-unknown-linux-musl`）と `wasm32-wasip2` を `E09009` で拒否し、組み込み Wasm 出力には [src/compiler/wasm.rs](../../src/compiler/wasm.rs) を、差動テストの `compile_and_run_compiled`（279–295 行）には [src/compiler/mssa.rs](../../src/compiler/mssa.rs) の `exec_ssa_program` を用いる。さらに [tests/adr0007.rs](../../tests/adr0007.rs)（171–184 行）、[tests/adr0010.rs](../../tests/adr0010.rs)（204–219 行）、[tests/adr0016.rs](../../tests/adr0016.rs)（691–703 行）、および [tests/adr0024.rs](../../tests/adr0024.rs)（776–791 行）は [Cargo.toml](../../Cargo.toml) の `[dependencies]` が空であることを検査している。

## 実装すること

### 1. [Cargo.toml](../../Cargo.toml) への `mimoid` クレート導入とゼロ C 依存契約の更新

- [Cargo.toml](../../Cargo.toml) の `[dependencies]` に `mimoid = { git = "https://github.com/tett23/mimoid.git", rev = "55a52b65ada9d6a71fe9c3d6fd1d3cb8d678d080", default-features = false }` を追加し、`Cargo.lock` に固定する。
- `[dependencies]` に許可する外部リポジトリ由来クレートは自身が依存ゼロの `mimoid` のみとし、crates.io の第三者クレートおよび C ライブラリ（`libc`、`openssl`、`serde`、`wasmtime` 等）の禁止は維持する。
- `Cargo.toml` の `[dependencies]` を検査する既存テスト群（[tests/adr0007.rs](../../tests/adr0007.rs)、[tests/adr0010.rs](../../tests/adr0010.rs)、[tests/adr0016.rs](../../tests/adr0016.rs)、および [tests/adr0024.rs](../../tests/adr0024.rs)）は、`[dependencies]` のキー集合が `{"mimoid"}` の部分集合であり、`Cargo.lock` の `mimoid` パッケージが依存クレートを持たず、動的 C ライブラリ（`libc`、`libssl`、`libcrypto`、`libresolv`）が混入しないことを検証する契約へ更新する（テスト名に本 ADR の番号を反映する）。

### 2. `emet build` のコード生成バックエンドの `mimoid` 一本化（[src/compiler/mod.rs](../../src/compiler/mod.rs)）

- 外部ドライバ（`--mimoid`、`MIMOID`、および `--emetc`）未指定時の `emet build` は、`--emit mcore-ir` を除くすべての出力生成を内蔵 `mimoid::compile_mcore_binary` へ一本化する。
- `EmitKind`（`--emit <KIND>`）を `auto`、`wasm`、`mcore-ir`、`exe`、`obj`、`staticlib`、および `sharedlib` へ拡張する。
- 第 1 級ターゲット 7 種に対する受理規則を次のとおり改定する。

| ターゲット | `--emit auto` | `--emit wasm` | `--emit exe` | `--emit obj` / `staticlib` / `sharedlib` |
| --- | --- | --- | --- | --- |
| `wasm32-unknown-unknown`、`wasm32-wasip1` | `mimoid` で `.wasm` 生成 | `mimoid` で `.wasm` 生成 | `mimoid` で実行用 `.wasm` 生成 | `mimoid` でライブラリ `.wasm` 生成 |
| `wasm32-wasip2` | `mimoid` でコンポーネント `.wasm` 生成 | `mimoid` でコンポーネント `.wasm` 生成 | `mimoid` でコンポーネント `.wasm` 生成 | `obj` はコンポーネント `.wasm` を生成し、`staticlib` と `sharedlib` は `E09009`（終了コード `2`）で拒否 |
| ネイティブ 4 ターゲット | `mimoid` で実行形式バイナリ生成 | `E09009`（終了コード `2`）で拒否 | `mimoid` で実行形式バイナリ生成 | `mimoid` で `.o` / `.a` / `.dylib` または `.so` を生成 |

- `-o` 省略時の出力拡張子は、`--emit mcore-ir` が `mcore`、`wasm32-*` が `wasm`、ネイティブの `obj` が `o`、`staticlib` が `a`、`sharedlib` がターゲット OS に応じた `dylib`（Darwin）または `so`（Linux）、ネイティブの `auto` と `exe` が拡張子なし実行ファイル名（単一入力 `foo.emet` なら `foo`）とする。
- `--dump-mcore`、`--dump-mssa`、および `--stats` は、内蔵 `mimoid` 経路では `mimoid::CompileOptions { emit_ir_dumps: cfg.dump_mcore || cfg.dump_mssa, .. }` に対して `mimoid::compile_mcore_binary` が返す `mimoid::CompileOutput` の `mcore_ir`、`mssa_ir`、および `stats` を表示する。このときの `--stats` 出力は `; stats: dicts={} handlers_tail={} handlers_cont={} inlined={} loops={} tail_calls={} rc_drops={}` の固定 1 行書式を用いる。
- [src/compiler/mssa.rs](../../src/compiler/mssa.rs) の `exec_ssa_program` と `compile_and_run_compiled` は、`mCore` から `mSSA` への VM 実行経路および差動テスト用に維持する。従来の手書き Wasm 生成実装（[src/compiler/wasm.rs](../../src/compiler/wasm.rs)）は除去し（コミット済み [ADR 0023](0023-builtin-package-wasm-build-and-target-boundaries.md) のリンク保持用の案内コメントのみ残す）、二重実装を解消して `compile_core_to_artifacts` の出力も内蔵 `mimoid` 経由で生成する（[tests/adr0023.rs](../../tests/adr0023.rs) の `emit_wasm` 直接呼び出しと旧 `E09009` 検査は本 ADR の契約に合わせて更新する）。
- 外部 `--mimoid <PATH>`、`MIMOID` 環境変数、および `--emetc <PATH>` の明示オーバーライド経路は互換性のため維持する。

### 3. `MCOR` v2 の実装と形式検証拡張（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、[formal/McoreIr.lean](../../formal/McoreIr.lean)）

- [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) に `MCOR` v2（`MCORE_IR_SCHEMA_VERSION_V2 = 2`、`MCORE_BIN_FLAG_HOST_EFFECTS = 0x0001`、`MCORE_BIN_FLAG_BIGINT_LITS = 0x0002`、`MCORE_BIN_KNOWN_FLAGS_V2 = 0x0003`、`MAX_EXACT_INT_WORDS = 64`）を実装する。
- `FrontendValType::HostOpaque`（ワイヤタグ `4`）、`FrontendHostEffect` 宣言構造体（`eff`、`op`、`params`、`ret`、`purity`、`import_module`、`import_name`、`metered`）と `FrontendCoreModule.host_effects` 表、`FrontendExpr::HostOpaqueLit { type_tag, handle }`（タグ `23`）、および `FrontendExpr::BigIntLit { neg, words }`（タグ `24`、リトルエンディアン 64 ビットワード長 `0..=64`）を追加し、エンコード、デコード、および深さ `4096` 上限検証を `mimoid` と一致させる。
- 直列化では、`host_effects` が空であり `HostOpaque`、`HostOpaqueLit`、および `BigIntLit` のいずれも含まないモジュールを `schema_version = 1` かつ `flags = 0` で書き出し、いずれかを含むモジュールだけを `schema_version = 2` と対応フラグで書き出す（`tett23/mimoid ADR 0018` I1 に準拠）。
- 整数リテラル lowering は、符号付き 64 ビット整数範囲 `[i64::MIN..=i64::MAX]` に収まる値を従来どおり `FrontendExpr::IntLit` にし、その範囲を超えて絶対値が `2^4096` 未満（`words.len() <= 64`、すなわち 64 ビット非負 `2^63..2^64` および 65–4096 ビット絶対値と負値）に収まる値を `FrontendExpr::BigIntLit` に降下させ、65 ワード以上（絶対値 `2^4096` 以上）のみ `E09001` で拒否する。有理数リテラル `CoreLit::Rat` は `mimoid` 側の契約に従い `E09002` を維持する。
- パッケージ内およびモジュール内で捕捉されない `Perform` のうち、[HostModuleSpec](../../src/embed.rs) の `HostEffectSpec` で宣言された効果操作を `FrontendHostEffect` として `host_effects` 表へ出力する変換を追加する。この変換では、`purity` を `Purity::MutOrHostEffect`、`import_module` を `None`、`import_name` を `Some(format!("{}_{}_{}", mod_spec.module_name, eff_spec.name, op_spec.op))`、`metered` を `true` に設定し、引数型および戻り値型は宣言された不透明型名なら `HostOpaque`、`Int`/`Nat`/`Bool`/`Char`/`Unit` なら `Scalar`、`String` や関数または複合型なら `HeapPtr`、それ以外は `Unknown` へ写像する（`MCOR` v2 デコード検証では `TotalPure` と `PartialPure` のホスト効果を拒否する）。
- [formal/McoreIr.lean](../../formal/McoreIr.lean) に `MCOR` v2 ヘッダフラグのマスク妥当性定理、`MAX_EXACT_INT_WORDS = 64` のワード長上限定理、および `HostOpaqueLit` と `BigIntLit` を含む拡張 `FrontendExpr`（タグ `0..=24`）の深さ `4096` 停止性定理を追加し、`sorry` と `admit` なしで証明する。

### 4. `emet::embed` と C ABI への AOT コンパイル API 統合（[src/embed.rs](../../src/embed.rs)、[src/ffi.rs](../../src/ffi.rs)、[include/emet.h](../../include/emet.h)）

- [src/embed.rs](../../src/embed.rs) に公開型と公開メソッドを次の仕様で追加する。
  - `EmbedEmitKind`: `Auto`, `Exe`, `Obj`, `StaticLib`, `SharedLib`（`mimoid::EmitKind` に対応）。
  - `EmbedCompileOptions`: `target: TargetTriple`, `emit: EmbedEmitKind`, `optimize: bool`, `tail_call: bool`, `limits: mimoid::ResourceLimits`, `host_import_module: String`, `host_dispatch: mimoid::HostDispatchMode`, `symbol_prefix: Option<String>`（`Default` は `Wasm32UnknownUnknown`、`Auto`、`optimize = true`、`tail_call = true`、`host_import_module = "golem_host"`、`host_dispatch = ContextTable`）。
  - `CompiledProgramArtifact`: `target: TargetTriple`, `artifact: Vec<u8>`, `wasm: Vec<u8>`, `mcore_ir: Vec<u8>`, `abi: mimoid::AbiManifest`。
  - `LoadedProgram::emit_mcore_ir_v2(&self, optimize: bool) -> Result<Vec<u8>, DiagnosticBag>` および `LoadedProgram::compile(&self, opts: &EmbedCompileOptions) -> Result<CompiledProgramArtifact, DiagnosticBag>`。
  - `EmbedEngine::compile_project(&self, root_dir: &Path, provider: &dyn SourceProvider, opts: &EmbedCompileOptions) -> Result<CompiledProgramArtifact, DiagnosticBag>` および `EmbedEngine::compile_memory_project(&self, files: &BTreeMap<String, String>, opts: &EmbedCompileOptions) -> Result<CompiledProgramArtifact, DiagnosticBag>`。
- これら `compile` 系メソッドは、`CompileOptions::for_embedding()` を基調に `HostModuleSpec`（`opaque_types` と `effects`）を反映した `MCOR`（v1 または v2）を生成し、`mimoid::compile_mcore_binary` によってディスク書き出しなしでインメモリコンパイルして `CompiledProgramArtifact` を返す。
- [src/ffi.rs](../../src/ffi.rs) と [include/emet.h](../../include/emet.h) に `int32_t emet_compile_cbor(const EmetProgram *program, const uint8_t *req_cbor_ptr, size_t req_cbor_len, EmetBytes *out_artifact, EmetBytes *out_resp_cbor)` を追加する。
  - CBOR 要求マップは省略可能キー `target`（文字列）、`emit`（`auto`|`exe`|`obj`|`staticlib`|`sharedlib`）、`optimize`（真偽値）、`tail_call`（真偽値）、`host_import_module`（文字列）、`host_dispatch`（`context_table`|`direct_extern`）、`symbol_prefix`（文字列または `null`）、`metering`（`disabled`|`aggregated`|`exact`）、`step_limit`（整数）、`depth_limit`（整数）、`heap_limit_bytes`（整数または `null`）、および `trap_mode`（`wasm_trap`|`structured_error`）を受け取る。
  - 成功時は終了コード `0` で `out_artifact` へ生バイナリバイト列を、`out_resp_cbor` へ `{ "ok": true, "target": ..., "abi": { "exports": [...], "ctors": [...], "host_effects": [...], "host_opaque_types": [...] } }`（RFC 8949 サブセット CBOR）を返す。エラー時は `out_artifact` を空のまま診断情報を含む CBOR を `out_resp_cbor` へ返し、両バッファは既存の `emet_buffer_free` で解放する。

## 実装しないこと

- 外部 `peg-hs`（`v0.1.0-rc9`）の `peg-hs ffi`（GHC RTS 静的ライブラリ）の組み込み（`ghc-9.10.3` と C 動的ライブラリが必須であり静的 `musl` ビルドおよび Golem の GHC RTS と衝突するため）。
- `tett23/mimoid` 以外の crates.io 外部クレートまたは C 言語製外部ライブラリへの依存追加。
- 任意精度有理数 `Rat`（`ExactRat`）のネイティブおよび Wasm コード生成（`E09002` とホスト CEK 評価器フォールバック境界を維持する）。
- マルチショット継続（1 つのハンドラ本体で複数回 `resume` を呼ぶ処理）および `HostOpaque` 以外のクロージャ値の C ABI 直渡し。

## 不変条件

- I1: [Cargo.toml](../../Cargo.toml) の `[dependencies]` に含まれるクレートは自身の `[dependencies]` が空の `mimoid` のみであり、`cargo build --locked --bin emet --target x86_64-unknown-linux-musl`（`RUSTFLAGS="-C target-feature=+crt-static"`）は `libc`、`libssl`、`libcrypto`、および `libresolv` の動的依存を含まない。
- I2: 外部ドライバ未指定の `emet build` は、`wasm32-unknown-unknown`、`wasm32-wasip1`、`wasm32-wasip2`（`staticlib` と `sharedlib` を除く）、およびネイティブ 4 ターゲットに対してそれぞれの正しい形式のバイナリ（Wasm マジック `\0asm`、ELF `\x7fELF`、Mach-O マジック、または Unix `ar` ヘッダ `!<arch>\n`）を出力し、`--emit wasm` とネイティブターゲットの組み合わせおよび `wasm32-wasip2` の `staticlib` または `sharedlib` 出力は成果物を書かずに `E09009`（終了コード `2`）で拒否する。
- I3: `MCOR` v2 のエンコードとデコードは、ホスト効果、`HostOpaque`、および `BigIntLit` を含まないモジュールを `schema_version = 1` かつ `flags = 0` で直列化し、それらを含むモジュールだけを `schema_version = 2` と対応フラグで直列化し、`i64` を超えて `MAX_EXACT_INT_WORDS = 64` ワード以内に収まる整数リテラルを `BigIntLit` として往復一致させ、65 ワード以上の整数を `E09001`、未知フラグまたはサイズ違反入力をエラーとして拒否する。
- I4: `EmbedEngine::compile_memory_project`、`LoadedProgram::compile`、および `emet_compile_cbor` は、オンメモリ複数モジュールプロジェクトとカスタム `HostModuleSpec`（`opaque_types` と `effects`）および `ResourceLimits` から `AbiManifest`（Wasm 出力時はカスタムセクション `mimoid.abi.v1` を内包）付きのコンパイル成果物を決定論的に同一バイト列で生成し、ファイルシステムへ一切書き出さない。
- I5: 拡張後の [formal/McoreIr.lean](../../formal/McoreIr.lean) は `sorry` と `admit` を含まず、`lean formal/McoreIr.lean` が終了コード `0` で通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `[dependencies]` と `Cargo.lock` の検査および静的 `musl` ビルド | `mimoid` 以外の依存がなく動的 `libc` 等も検出されない | I1 |
| `emet build` に対する全 7 ターゲットおよび不整合 `--emit` 指定 | 正当な組み合わせでは各ターゲットのバイナリが出力され、不整合時のみ `E09009`（終了コード `2`）で出力なしとなる | I2 |
| `i64` 範囲内、`2^63` から `2^4096 - 1`（および負側 `-(2^4096 - 1)`）、および `2^4096`（65 ワード）以上の整数リテラル | `i64` 範囲内は v1、`64` ワード以内の超過整数は v2 `BigIntLit` として往復し、65 ワード以上は `E09001` となる | I3 |
| `HostModuleSpec` と `MemorySourceProvider` を持つプロジェクトの `LoadedProgram::compile` および `emet_compile_cbor` | ファイルシステム書き込みなしで決定論的に `mimoid.abi.v1` 内包 Wasm バイト列と `AbiManifest` CBOR 応答が返る | I4 |
| `formal/McoreIr.lean` の型検査と `sorry`/`admit` 検査 | 終了コード `0` で通過し未完了証明がない | I5 |

## 受けいれ条件

- A1: `emet build` が外部 `--mimoid` なしで第 1 級ターゲット 7 種（Wasm、Component、およびネイティブ Exe/Obj/StaticLib/SharedLib）と代数エフェクト（`TailResumptive`、`Abortive`、`GeneralCont`）を直接ビルドでき、既存の `--mimoid` と `--emetc` オーバーライドおよび `compile_and_run_compiled` VM テストも通過する。
- A2: [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) の `MCOR` v2 往復、64 ワード（`2^4096` 未満）整数境界、ホスト効果表、および [formal/McoreIr.lean](../../formal/McoreIr.lean) の型検査（`sorry` なし）が通過する。
- A3: `EmbedEngine`、`LoadedProgram`、および `emet_compile_cbor` の結合テスト（オンメモリ複数モジュール、`HostOpaque`、`HostEffectSpec`、`ResourceLimits`、`AbiManifest`）、[docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および `cargo clippy --all-targets --locked -- -D warnings` と `cargo test --locked --all-targets` がすべて通過する。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0025 I1: Cargo依存がmimoidのみで静的muslビルドに動的C依存がない`
  - `ADR 0025 I2: emet_buildが全7ターゲットを直接生成し不整合emitのみE09009で拒否する`
  - `ADR 0025 I3: MCOR_v2のバージョン選択とBigIntLit境界および不正フラグ拒否が一致する`
  - `ADR 0025 I4: embedコンパイルAPIとemet_compile_cborがHostModuleとAbiManifestを返す`
  - `ADR 0025 I5: formal_McoreIr_v2拡張定理がsorryなしで型検査を通過する`
  - `ADR 0025 A1: 代数エフェクトとライブラリ出力を含む全ターゲットbuildおよびVM非退行が通る`
  - `ADR 0025 A2: MCOR_v2ホスト効果と4096ビット境界およびLean4検証が通る`
  - `ADR 0025 A3: clippyと静的muslビルドおよび仕様書とREADME整合を含む全テストが通る`

## トレードオフ

- `Cargo.toml` の `[dependencies]` に `git` + `rev` 固定で `mimoid` を加えることで、従来の「`[dependencies]` が完全に空」という形式条件からは外れるが、`mimoid` 自身が外部依存ゼロかつ `x86_64-unknown-linux-musl` 静的ビルドを通るため、サプライチェーンリスクと静的実行ファイル契約を損なわずにコンパイラバックエンドの二重実装を解消できる。
- 従来の最小 Wasm バックエンド（[src/compiler/wasm.rs](../../src/compiler/wasm.rs)）を `mimoid` へ一本化することで、素の最小バイナリに対してサイズや構造が `mimoid` 側の参照カウント管理（Perceus）やランタイムヘルパを含む出力へ移行する一方、フル言語機能（`GeneralCont`、クロージャ、最適化、ネイティブ、Component、`ExactInt`）を単一の保守対象に統合できる。

## 参考文献

- [ADR 0007: 標準ライブラリと独自ランタイム](0007-standard-library-and-independent-runtime.md)
- [ADR 0010: Linux 完全 libc 非依存システムコール境界、インメモリ vDSO 解決、および macOS 信頼検証統合](0010-linux-syscall-vdso-and-macos-trust.md)
- [ADR 0016: バイナリ形式 `mcore-ir` の生成、`--emit mcore-ir`、および形式検証](0016-emit-binary-mcore-ir.md)
- [ADR 0017: フル言語機能対応の `mcore-ir` 降下、パッケージ単位解決、およびバックエンド連携](0017-full-language-mcore-ir-lowering-and-package-build.md)
- [ADR 0023: 内蔵ビルド経路のパッケージ統合および WASI とネイティブターゲット境界の明確化](0023-builtin-package-wasm-build-and-target-boundaries.md)
- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- `tett23/mimoid` `docs/adr/0016-binary-mcore-ir-and-crate-api.md`
- `tett23/mimoid` `docs/adr/0018-host-effects-metering-and-embed-abi.md`
