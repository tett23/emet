# ADR 0026: `peg-hs` rc10 ライブラリ（`libpeghs`）の C ABI 統合とインプロセス解析

Status: accepted-pending

## 文脈

[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) では、`tett23/peg-hs` rc8 の外部コマンド `peg-hs parse --format cbor` を子プロセスとして起動し、標準出力へ書かれた CBOR 形式の `{ cst, ast, errors }` を [src/peg_json.rs](../../src/peg_json.rs) の `decode_peg_cbor` で復号する連携を実装した。
しかし、外部プロセス起動を伴う方式では、呼び出しのたびにプロセス生成と文法再解析の費用が生じる。
そのため、任意の `.hpeg` 文法と入力をインメモリで繰り返し解析する用途に適さない。

その後リリースされた `tett23/peg-hs` `v0.1.0-rc10`（`3be5544`、`tett23/peg-hs ADR 0113`）では、文法インタプリタを C ABI ライブラリとして提供する `libpeghs` が導入された。
本 ADR は、`tett23/peg-hs` 製の `libpeghs` を [src/peg_json.rs](../../src/peg_json.rs) へ組み込み、任意の `.hpeg` 文法のロードと CBOR 形式 `{ cst, ast, errors }` 解析をインプロセスで実行する方針を定める（採択時に [ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) への補足関係を記録する）。

## 調査した事項

`tett23/peg-hs` `v0.1.0-rc10`（`3be5544`）のソース、アーカイブ `libpeghs-0.1.0-rc10-aarch64-macos.tar.gz`、および現行の `emet`（`460e15b`）を調査し、次の一次事実を確かめた。

- **`libpeghs` の C ABI とスレッド安全性**：`packages/peg-clib/include/peghs.h` および `packages/peg-clib/cbits/peghs.c` は、`hs_init` や `hs_exit` を呼ばずに `pthread_once`（`--install-signal-handlers=no`）で GHC `-threaded` RTS を初回のみ自動起動する。公開関数は `peghs_grammar_load`、`peghs_grammar_free`、`peghs_parse`、`peghs_free`、`peghs_version` の 5 つであり、同一の `peghs_grammar` ハンドルを複数スレッドから同時に `peghs_parse` へ渡せる。
- **要求形式と終了コード契約**：`packages/peg-clib/src/Peg/CLib.hs` および `packages/peg-lsp/src/Peg/Lsp/Interpret.hs` により、`peghs_grammar_load` は UTF-8 JSON オブジェクト `{"grammar": <str>, "entry": <str|null>, "imports": {<path>: <str>}}` を受け取る。終了コードは `0`（成功と警告 JSON 配列）、`1`（文法エラー JSON 配列）、`2`（不正リクエスト `{"error": <reason>}`）、`-1`（不正引数）、`-2`（Haskell 例外）の 5 通りである。`peghs_parse` は出力形式 `PEGHS_JSON = 0` または `PEGHS_CBOR = 1` を受け取り、`0`（構文エラーなし）、`1`（構文エラーありの回復結果）、`2`（非 UTF-8 入力時の `{"error":"invalid UTF-8","offset":O,"line":L,"column":C}` を要求形式の JSON または CBOR で返却）、`-1`、`-2` を返す。
- **プラットフォーム制約と GHC ランタイム衝突**：`tett23/peg-hs`（`v0.1.0-rc10`）の `docs/specifications.md`（506–517 行）および実機 `otool -L` 確認により、`libpeghs` は `x86_64-linux`（`glibc`、`libgmp`、`libffi`、および静的リンク時の `-no-pie` が必須）と `aarch64-macos`（`libSystem` と `@rpath/libHS*.dylib`、静的リンク時は `iconv` と `ffi` が必須）のみを配布対象とする。`musl`、`wasm32`、および Windows 向けにはビルドされない。さらに 516 行目は、GHC 製プログラムや別 GHC ランタイムを含むプロセス内での `libpeghs` の使用そのものを、シンボル衝突のため不可と明記している。
- **現行 `emet` の構成**：[.github/workflows/ci.yml](../../.github/workflows/ci.yml)（44–55 行）は `x86_64-unknown-linux-musl`（`+crt-static`）での `libc`、`libssl`、`libcrypto`、および `libresolv` 非依存を検査している。[Cargo.toml](../../Cargo.toml) の `[dependencies]` は依存ゼロの `mimoid` のみを許可している。また、`emet` 本体の `.emet` パーサは [src/syntax.rs](../../src/syntax.rs) の純粋 Rust 実装であり、リポジトリ内に `.hpeg` 文法ファイルは存在せず、[src/peg_json.rs](../../src/peg_json.rs) が外部 `peg-hs` 連携（`PegHsConfig`、`parse_peg_hs_flag`、`resolve_peg_hs_bin`、`run_peg_hs_parse_cbor`、`decode_peg_cbor`）のみを担っている。

## 実装すること

### 1. ゼロ外部クレート C ABI バインディングと二経路ロード（[src/peg_json.rs](../../src/peg_json.rs)、[Cargo.toml](../../Cargo.toml)、`build.rs`）

- [Cargo.toml](../../Cargo.toml) の `[dependencies]` は引き続き `mimoid` のみとし、crates.io の FFI クレートや動的ロードクレート（`libloading`、`libc` など）は追加しない。
- `tett23/peg-hs` 製 `libpeghs` の 5 シンボル（`peghs_grammar_load`、`peghs_grammar_free`、`peghs_parse`、`peghs_free`、`peghs_version`）を呼ぶ共通 FFI 層を [src/peg_json.rs](../../src/peg_json.rs) に実装する。
- プラットフォーム制約、`tett23/golem` との共存、および `musl` 静的ビルド契約を守るため、次の二経路を定義する。
  - **既定の実行時動的ロード経路（`cfg(all(unix, not(target_env = "musl"), not(feature = "peghs")))`）**：`extern "C"` で OS の動的ローダ（`dlopen`、`dlsym`、`dlclose`、`dlerror`）を直接呼び、`libpeghs.dylib`（macOS）または `libpeghs.so`（glibc Linux）を `RTLD_LAZY | RTLD_LOCAL` でプロセス内へロードする。`libpeghs` 自体の `@loader_path` と `$ORIGIN` 解決により、`lib/shared/` 配下の `libHS*` 共有ライブラリも自動解決される。`tett23/golem` 向け既定ビルドでは `libpeghs` を事前リンクしないため、非呼び出し時に GHC ランタイムシンボルが衝突しない。
  - **ビルド時直接リンク経路（任意 feature `peghs` と `build.rs`、`default = []`）**：`--features peghs` 指定時（`not(target_env = "musl")` かつ `not(target_arch = "wasm32")` に限る）は、`build.rs` が環境変数 `PEGHS_LIB_DIR` を必須で参照する。環境変数 `PEGHS_STATIC=1` のときは `libpeghs.a` と OS システムライブラリ（macOS は `iconv` と `ffi`、Linux glibc は `gmp`、`ffi`、`m`、`rt`、`dl`、`pthread`、および `-no-pie`）を静的リンクし、それ以外は `libpeghs` 共有ライブラリへ直接リンクする。`musl` または `wasm32` で `feature = "peghs"` を有効化した場合は、`build.rs` が明確なエラーでビルドを停止する。
- `musl` および `wasm32` の既定ビルドでは、インプロセス `libpeghs` ロード入口（第 2 節の `LibPegHs::open`）を呼び出した時点で `E01014`（プラットフォーム非対応）を返す。これにより、既存の外部 `peg-hs` CLI 実行および静的リンク非依存契約を損なわない。

### 2. `LibPegHs` と `LoadedPegGrammar` の公開 API 整備（[src/peg_json.rs](../../src/peg_json.rs)）

- [src/peg_json.rs](../../src/peg_json.rs) に公開ハンドル型 `LibPegHs` と `LoadedPegGrammar`、および CLI フラグ `--libpeghs`（第 3 節で定義する `PegHsConfig::libpeghs_path` へ格納）と連携する解決入口を追加する。
  - `LibPegHs::open(explicit: Option<&Path>) -> Result<Self, DiagnosticBag>`：次の優先順位でバックエンドを解決する。
    1. `explicit`（`--libpeghs` 等の明示パス）が `Some(path)` のときは、`cfg(feature = "peghs")` の有無を問わずその共有ライブラリを `dlopen` する。該当パスが開けない場合や 5 シンボルの解決に失敗した場合は、他経路へフォールバックせず `E01014` で失敗する。
    2. `explicit` が `None` かつ `cfg(feature = "peghs")` が有効なときは、ビルド時に直接リンク済みの `libpeghs` バックエンドを返す。
    3. `explicit` が `None` かつ既定ビルドのときは、環境変数 `LIBPEGHS`（ライブラリファイルパス）を優先して確認し、未設定なら環境変数 `PEGHS_LIB_DIR`（ディレクトリ配下の `libpeghs.{dylib,so}` または `shared/libpeghs.{dylib,so}`）を確認する。これら環境変数が明示設定されながら見つからない場合やロードに失敗した場合は、`E01014` で失敗する。
    4. 環境変数も未設定のときは、既定候補ディレクトリ（実行ファイル親ディレクトリとその `shared/` サブディレクトリ、`$HOME/.local/lib`、macOS の `/opt/homebrew/lib`、および `/usr/local/lib`）の `libpeghs.{dylib,so}` と OS 動的ローダ標準検索（bare name の `libpeghs.dylib` または `libpeghs.so`）を順に探索し、すべて見つからない場合は `E01014` を返す。
  - `LibPegHs::version(&self) -> &str`：`peghs_version()` の C 文字列を返す。
  - `LibPegHs::load_grammar(&self, grammar: &str, entry: Option<&str>, imports: &BTreeMap<String, String>) -> Result<LoadedPegGrammar, DiagnosticBag>`：既存の `crate::json::render_json` で `{"grammar": ..., "entry": ..., "imports": ...}` を生成して `peghs_grammar_load` を呼び、`LoadedPegGrammar`（`warnings: Vec<String>` を保持）を返す。終了コード別の返却仕様は次のとおりとする。
    - `0` のときは生成された `peghs_grammar` と警告 JSON 配列から抽出した `warnings` を持つ `LoadedPegGrammar` を返す（警告配列バッファは `peghs_free` で解放）。
    - `1` のときは返却された JSON 配列の各診断要素（`severity`、`line`、`column`、`message`、および任意の `file`）ごとに 1 件の `E01014` `Diagnostic` へ変換して `Err(DiagnosticBag)` を返す（配列が空または解析不能な場合はフォールバックの `E01014` を 1 件積む）。
    - `2` のときは JSON オブジェクト `{"error": ...}` の `error` 文字列を含む 1 件の `E01014` `Diagnostic` を返す。
    - `-1`、`-2`、ヌル文法ハンドル、または未知の終了コードはパニックせず `E01014` を返す。
  - `LoadedPegGrammar::parse_cbor_bytes(&self, input: &[u8]) -> Result<PegParseOutput, DiagnosticBag>` および `LoadedPegGrammar::parse_bytes(&self, input: &[u8], format: PegPayloadFormat) -> Result<PegParseOutput, DiagnosticBag>`：`peghs_parse`（`PEGHS_CBOR = 1` または `PEGHS_JSON = 0`）を呼び出し、返却バッファをスライスへコピー（`len == 0` またはヌルポインタの安全ガード付き）した後に RAII ガードで確実に `peghs_free` を実行する。`peghs_parse` の終了コードが `0` または `1` のときは `decode_peg_cbor` または `decode_peg_json` で `PegParseOutput` へ変換する。終了コード `2`（非 UTF-8 入力）のときは、要求形式の CBOR または JSON から `error`、`offset`、`line`、および `column` を読み取って位置付きの `E01014` エラーを返す。`-1`、`-2`、ヌル出力、または未知の終了コードはすべてパニックせず `E01014` で返す。
  - `LoadedPegGrammar::parse_str_to_module(&self, file: &str, input: &str, bag: &mut DiagnosticBag) -> Option<Module>`：CBOR 解析と構文エラーの `Diagnostic` 化、および `peg_ast_to_module` による `Module` 変換を一括で提供する。
- `LoadedPegGrammar` は `Drop` 実装で必ず `peghs_grammar_free` を呼び、内部に `Arc<LibPegHs>` 参照を保持させることで `dlclose` が `LoadedPegGrammar` より先に走る解放済みメモリ参照（use-after-free）を防ぐ。また `peghs_grammar` は `tett23/peg-hs ADR 0113` により複数スレッドからの同時 `peghs_parse` が安全であるため `Send + Sync` を実装し、`Drop` による解放は単一所有で実行する。

### 3. `PegHsConfig`、CLI フラグ、および `run_peg_hs_parse_cbor` の統合（[src/peg_json.rs](../../src/peg_json.rs)、[src/explain.rs](../../src/explain.rs)、[tests/adr0018.rs](../../tests/adr0018.rs)）

- `PegHsConfig` に `pub libpeghs_path: Option<PathBuf>` を追加し、`parse_peg_hs_flag` が既存の `--peg-hs <PATH>` に加えて `--libpeghs <PATH>` および `--libpeghs=<PATH>` を受理するようにする（空パスは `E01014`）。なお、`PegHsConfig` を 4 フィールドの構造体リテラルで構築している [tests/adr0018.rs](../../tests/adr0018.rs)（613–618 行および 761–766 行）も `..PegHsConfig::default()` で更新する。
- `run_peg_hs_parse_cbor(grammar_path, input_path, config)` の解決順を次のとおり定める。
  1. `config.libpeghs_path` が指定されている場合は、`libpeghs` インプロセス実行のみを行い、失敗時に外部 CLI へフォールバックしない。
  2. `config.libpeghs_path` が未指定かつ `config.peg_hs_path` が指定されている場合は、既存の外部 CLI `peg-hs parse --format cbor` 経路を使う。
  3. 両方が未指定の場合は、まず `LibPegHs::open(None)` によるインプロセス実行を試みる。このとき、`LIBPEGHS` や `PEGHS_LIB_DIR` の環境変数が明示設定されていながらロードに失敗した場合は、外部 CLI へ静かにフォールバックせず直ちに `E01014` を返す。環境変数が未設定かつ既定探索でもライブラリが見つからない場合のみ、既存の `resolve_peg_hs_bin(None)` による外部 CLI 経路へフォールバックする。
- インプロセス実行時にファイルから `grammar_path` を読む際は、文法内の `%import <path>` ディレクティブを `tett23/peg-hs ADR 0092` のパス規則に従って検証する。具体的には、`/` 区切りの相対パスであり先頭 `/` がなく、パス要素として `.` と `..` を含まず、各要素が `[A-Za-z0-9_.-]+` かつ末尾が `.hpeg` であり、いずれの要素もシンボリックリンクではないルート文法ディレクトリ配下のファイルのみを読み込み、`imports` マップとして `peghs_grammar_load` へ渡す。
- [src/explain.rs](../../src/explain.rs) の `E01014` 説明文に `libpeghs` C ABI、`--libpeghs`、および `LIBPEGHS` 関連の原因と案内を追記する。

## 実装しないこと

- `emet` 本体の `.emet` 言語パーサ（[src/syntax.rs](../../src/syntax.rs)）の `.hpeg` 文法化および `libpeghs` への置換（引き続き純粋 Rust パーサを維持する）。
- `peg-hs ffi`（`tett23/peg-hs ADR 0111`）で文法別 GHC 静的ライブラリを生成して `emet` 本体へ常時リンクする構成（`musl` ビルドおよび `tett23/golem` の GHC ランタイムと衝突するため）。
- `crates.io` の FFI 支援クレートや C 依存クレートの [Cargo.toml](../../Cargo.toml) `[dependencies]` への追加。
- 既存の `decode_peg_json`、`decode_peg_cbor`、および外部 CLI フォールバック経路の削除。

## 不変条件

- I1: [Cargo.toml](../../Cargo.toml) の `[dependencies]` は引き続き依存ゼロの `mimoid` のみを維持し、既定構成の `x86_64-unknown-linux-musl`（`+crt-static`）ビルドは動的 `libc`、`libssl`、`libcrypto`、および `libresolv` を含まず通過する。
- I2: `LibPegHs::load_grammar` と `LoadedPegGrammar::parse_bytes` は、`peghs_grammar_load` の全終了コード（`0`、`1`、`2`、`-1`、`-2`）および `peghs_parse` の全終了コード（`0`、`1`、`2`、`-1`、`-2`）に対してメモリ解放（`peghs_free` と `peghs_grammar_free`）を漏れなく実行し、エラー時はパニックせず診断コード `E01014` を返す。
- I3: 同一の `.hpeg` 文法（`%import` と `entry` を含む）と UTF-8 入力（BOM 付き、回復可能構文エラーあり、正常入力）に対し、`libpeghs` のインプロセス `PEGHS_CBOR` 解析と外部 `peg-hs parse --interpret --ignore-predicates --format cbor` 経路は同一の `PegParseOutput` と `Module` を返し、`--libpeghs`、`LIBPEGHS`、または `PEGHS_LIB_DIR` の明示設定時の失敗は外部 CLI へフォールバックせず `E01014` となる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `[dependencies]` と静的 `musl` ビルド、ならびに `cargo test` | `mimoid` 以外の依存がなく動的 `libc` 等も検出されない | I1 |
| `peghs_grammar_load`（`0` / `1` / `2` / `-1` / `-2`）と `peghs_parse`（`0` / `1` / `2` / `-1` / `-2`、サイズ 0、`null`、非 UTF-8） | `0` と回復 `1` で `PegParseOutput` を返し、異常系と解放経路はリークやパニックなく `E01014` となる | I2 |
| 正常文法、回復エラー入力、`%import` 脱出パス、`--libpeghs`、`LIBPEGHS`、および `PEGHS_LIB_DIR` の明示不在設定 | 共有 `libpeghs` 経由で `PegParseOutput` と `Module` が一致し、脱出パスと明示設定エラーはフォールバックせず `E01014` で失敗する | I3 |

## 受けいれ条件

- A1: `LibPegHs`、`LoadedPegGrammar`、RAII メモリ管理、および `parse_peg_hs_flag` の `--libpeghs` 対応が [src/peg_json.rs](../../src/peg_json.rs) に実装され、`feature = "peghs"`（`build.rs`）と既定の動的ロードの双方で `cargo clippy --all-targets --locked -- -D warnings` が通る。
- A2: テスト専用の共有ライブラリモックによる全終了コード（`0` / `1` / `2` / `-1` / `-2`）、`%import` パス境界、マルチスレッド `peghs_parse`、`Drop` 解放カウント検査、ならびに実 `libpeghs` `v0.1.0-rc10`（`LIBPEGHS` フックおよび実機検証）の結合テストが通る。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [src/explain.rs](../../src/explain.rs) の `E01014` が更新され、静的 `musl` ビルドと全テストが通過する。

## テスト設計

- 単体テストおよび結合テストを以下の命名で `tests/adr0026.rs` に実装する。
  - `ADR 0026 I1: Cargo依存がmimoidのみでmusl静的ビルドがlibpeghs非依存のまま通る`
  - `ADR 0026 I2: libpeghsの全終了コードと非UTF8およびCメモリ解放境界がE01014と一致する`
  - `ADR 0026 I3: libpeghsインプロセスCBOR解析とimport境界および明示指定エラーが一致する`
  - `ADR 0026 A1: --libpeghsフラグ解析と複数スレッド同時parseが安全に完了する`
  - `ADR 0026 A2: 実libpeghs_rc10とpeg_ast_to_module変換および回復CSTの整合が通る`
  - `ADR 0026 A3: 仕様書とREADMEとE01014説明の整合を含む全契約が通る`

## トレードオフ

- 既定の実行時 `dlopen` ロードと任意 feature `peghs` の二経路を採ることで、実装コードに `dlopen` と `dlsym` の薄いプラットフォーム分岐が加わる。しかし、`x86_64-unknown-linux-musl` 静的実行ファイルおよび GHC ホスト（`tett23/golem`）との共存を維持したまま、外部ライブラリ導入環境ではビルド設定変更なしでインプロセス `libpeghs` を利用できる。
- `libpeghs` は文法インタプリタ経路（`--ignore-predicates` 固定、アクションと `%{ ... }%` 非実行）を用いる。したがって、Haskell アクションに依存する文法は従来の外部 `peg-hs` コンパイル経路（`--peg-hs` 指定、`interpret: false`）で扱う境界を維持する。

## 参考文献

- [ADR 0018: `peg-hs` rc8 の CBOR 形式 CST と AST の復号および外部パーサ連携](0018-peg-hs-rc8-cbor-cst-ast-decoding.md)
- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](0024-embeddable-library-api-vfs-and-golem-c-abi.md)
- [ADR 0025: `mimoid` クレートのライブラリ統合、`MCOR` v2 対応、および埋め込み AOT コンパイル API](0025-mimoid-library-backend-and-mcor-v2.md)
- `tett23/peg-hs` `docs/adr/0113-c-library-of-the-grammar-interpreter.md`（`v0.1.0-rc10`、`3be5544`）
- `tett23/peg-hs` `packages/peg-clib/include/peghs.h`、`cbits/peghs.c`、`src/Peg/CLib.hs`、`docs/specifications.md`
