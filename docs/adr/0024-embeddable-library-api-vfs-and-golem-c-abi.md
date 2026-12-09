# ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界

Status: superseded [{"part":"実装すること","by":["docs/adr/0025-mimoid-library-backend-and-mcor-v2.md","docs/adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md"],"kind":"supplement","note":"MCOR v2 出力、embed AOT コンパイル API（LoadedProgram::compile と compile_memory_project）、C ABI emet_compile_cbor、Float64 ABI 写像、および link_and_compile_mcore_binaries を追加"}]

## 文脈

`emet` はこれまで統一 CLI バイナリとして機能整備を進めてきたが、`tett23/golem` をはじめとするホストアプリケーション（Haskell の FFI 経由や Rust クレート経由）へインプロセスで組み込むためには、コマンドラインや実ファイルシステムや標準入出力へ結合しないライブラリ API と他言語接続境界が必要である。
`tett23/golem` 側の `Golem.Emet`（`modules/golem-emet/src/Golem/Emet.hs`）および `Golem.Plugin`（`modules/golem-plugin/src/Golem/Plugin.hs`）を調査すると、インメモリ仮想ファイルシステム上での複数モジュール読込、ホスト固有の型やエフェクトや不透明参照値の受け渡し、計算手数と非末尾深さに加えた返却値延べ大きさ（`withinSpread`）の上限強制、ならびにエディタ支援 API（整形、lint、ハイライト、アウトライン、ホバー、定義、補完、リネーム）が求められている。
そのため、外部クレート依存ゼロを維持したまま `emet` を埋め込み可能な Rust ライブラリおよび C ABI（Application Binary Interface）ライブラリとして構造化する方針を本 ADR で定める。

## 調査した事項

- [Cargo.toml](../../Cargo.toml#L1-L12) には `[lib]` の `crate-type` 指定がなく、`staticlib` や `cdylib` としてビルドして他言語（GHC Haskell の `Foreign.C` 等）からリンクするための公開 C ABI シンボルおよび C ヘッダが存在しない。
- [src/lib.rs](../../src/lib.rs#L1-L254) は内部モジュールを公開しているものの、ホスト組み込み向けの統一ファサードを持たず、`resolve_project_from_dir`（[src/module.rs#L837](../../src/module.rs#L837)）および `find_manifest_root`（[src/manifest.rs#L140](../../src/manifest.rs#L140)）が `std::fs` を直接呼び出すためオンメモリ仮想プロジェクトを読み込めない。
- [src/eval.rs](../../src/eval.rs#L869-L955) の `compile_and_eval_with_host` と `eval_function_with_host` は単一 `Module` を前提とした `Program::from_module` のみを扱い、複数モジュール構成のプログラムを一度検査およびロードして関数を繰り返し呼ぶ `LoadedProgram` 表現を持たない。
- [src/eval.rs](../../src/eval.rs#L43-L92) の `EvalConfig` は `step_limit` と `max_non_tail_depth` を持つ一方、`tett23/golem` が要求する返却値の共有展開上限（`withinSpread`、許容外時は診断コード発行）と許可ホストエフェクト集合の設定を持たず、`Value` 列挙型（[src/eval.rs#L74-L92](../../src/eval.rs#L74-L92)）にはホストが発行して回収する不透明参照値（`HostReference` 相当）を表す変種が無い。
- [src/effects.rs](../../src/effects.rs#L9-L11) の `PROTECTED_HOST_EFFECTS`、組み込みカタログ（[src/stdlib.rs](../../src/stdlib.rs)）、および [src/runtime/mod.rs#L727](../../src/runtime/mod.rs#L727) の `println!` は標準セットとホスト OS 直接呼出を固定しており、ホスト側が独自モジュール（Golem 組込ライブラリ相当）やカスタムエフェクト（`file` や `setting` 要求を含む）を差し込む登録窓口を持たない。
- [src/fmt.rs](../../src/fmt.rs)、[src/lint.rs](../../src/lint.rs)、および [src/lsp.rs](../../src/lsp.rs) のエディタ支援処理は CLI 引数や JSON-RPC ループへ寄っており、仮想ファイル集合から直接呼べる純粋 IDE クエリ群がライブラリ入口としてまとまっていない。

## 実装すること

1. **仮想ファイルシステム抽象とホスト拡張登録を備えた `emet::embed` ファサード（`src/embed.rs`）**：
   - `std::fs` に依存しないトレイト `SourceProvider`（正規化済み相対パスの読込、存在確認、ディレクトリ列挙、ルート外脱出拒否）とオンメモリ実装 `MemorySourceProvider` を導入し、[src/manifest.rs](../../src/manifest.rs) および [src/module.rs](../../src/module.rs) が指定プロバイダ経由で複数モジュールおよび `emet.toml` を解決できるようにする。
   - 組み込みエンジン `EmbedEngine` および `LoadedProgram` を提供し、複数モジュールのロードと一括型検査、ホスト定義モジュールと組み込み関数と不透明型（`HostModuleSpec`）の登録、エクスポート一覧取得、ならびに複数回の関数呼び出し（`call_function`）を CLI や標準入出力を一切経由せず実行できるようにする。
   - `Value::HostOpaque { type_tag: String, handle: u64 }` を追加し、パターン分解では中身を見せずそのまま通過させつつホスト関数とエフェクトハンドラ間で安全に受け渡しできるようにする。
2. **共有展開上限（`withinSpread`）および効果サンドボックス制御の統合（[src/eval.rs](../../src/eval.rs)、[src/explain.rs](../../src/explain.rs)）**：
   - `EvalConfig` に `max_return_spread: Option<u64>` および `allowed_effects: Option<BTreeSet<String>>` を追加し、関数が返却値 `Value` を構築または返す際に共有展開木のノードおよび文字列長の総和が上限を超える場合は、無限展開を防いで専用診断コード（[ADR 0005](0005-diagnostic-principles-and-explain.md) に従い [src/explain.rs](../../src/explain.rs) へ 1 対 1 登録する `E04107`）で停止する。
   - `HostEffectHandler` 実行前後に許可エフェクト検査と燃料（`step_limit`）引き継ぎを保証し、再入的なホスト呼び出しでも呼び出し元残余ステップを超えないようにする。
   - [ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md) の `mcore-ir v1` 出力も `EmbedEngine::emit_mcore_ir` からインメモリバイト列 `Vec<u8>` として直接取得でき、必要なら `mimoid` クレートへ外部プロセス起動なしで渡せるようにする。
3. **純粋 IDE 支援 API とゼロ依存 C ABI（`staticlib` / `cdylib` + `include/emet.h`）の提供**：
   - 仮想プロジェクトおよび編集バッファを入力とする純粋ライブラリ関数群（`format_text`、`lint_project`、`semantic_tokens`、`document_symbols`、`hover_at`、`definition_at`、`type_definition_at`、`references_at`、`completions_at`、`rename_at`、`code_actions_at`）を `emet::embed` から公開し、`LSP` の JSON-RPC 通信なしにホストエディタ（Golem `Aleph` / `golem-lsp` 等）が直接呼び出せるようにする。
   - [Cargo.toml](../../Cargo.toml) の `[lib]` に `crate-type = ["rlib", "staticlib", "cdylib"]`（または組み込みビルド用 C API モジュール `src/ffi.rs`）を設定し、外部クレート依存ゼロのまま C ヘッダ `include/emet.h` に対応する `extern "C"` エントリ群（`emet_engine_new`、`emet_engine_free`、`emet_load_memory_project`、`emet_program_free`、`emet_call_cbor`、`emet_ide_query_cbor`、`emet_buffer_free`）を提供する。
   - FFI 境界の引数と戻り値および診断の直列化には、[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) と同じ純粋 Rust の RFC 8949 CBOR コーデックまたは C バイトスライス構造体（`EmetBytes`）を用い、パニックを C ABI 境界へ漏洩させない（`catch_unwind` で構造化エラー変換）。

## 実装しないこと

- [Cargo.toml](../../Cargo.toml) の `[dependencies]` セクションへの外部クレート（`cbindgen`、`libc`、`serde`、`wasmer`、`wasmtime` 等）の追加。
- Golem 固有の組版仕様（`.gm` 文法、`BundledCommands`、PDF 描画オペレータ詳細）そのものの `emet` 本体へのハードコード（ホスト定義登録機構を通じて Golem 側から注入する）。
- C ABI 境界越しに Rust 内部の所有権や可変参照を直接公開する設計（すべて不透明ポインタまたはシリアライズ済みバイト列で受け渡す）。

## 不変条件

- I1: オンメモリ `MemorySourceProvider` のみで複数モジュール（相互 `import` とパッケージ可視性を含む）をロードして検査および評価した結果は、同一ファイル群を実ディスクからロードして検査および評価した結果と値と統計と診断で完全に一致する。
- I2: `max_return_spread` を設定した状態で共有リスト等により延べ大きさが上限を超える値を生成して返そうとした関数呼び出しは、指数的メモリ消費や OOM を起こさず有限時間で専用診断コード `E04107` により停止する。
- I3: `EmbedEngine` へ登録したホストモジュール関数と `Value::HostOpaque` 値およびカスタム `HostEffectHandler` は、標準入出力や環境変数や実ファイルシステムを触らず（`std::fs` 非使用）に呼び出し往復でき、パニックはすべて構造化診断へ変換される。
- I4: `cargo build --lib` による `rlib` / `staticlib` / `cdylib` ビルドおよび C ABI 結合テスト（C または Rust FFI テストハーネスからの生成、オンメモリ読込、関数呼出、`HostCallback` 実行、IDE クエリ、および解放）がメモリ破壊や二重解放なしに通過し、`[dependencies]` は空のまま保たれる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 実ディレクトリと同一内容の `MemorySourceProvider` 上の 3 モジュールプロジェクト | 両経路の出力値と診断コードおよび並び順が完全一致する | I1 |
| 共有参照を倍々連結して延べ大きさが `max_return_spread` を超えるリストを返す関数 | 共有をほどき切らずに走査上限で停止し `E04107` を返す | I2 |
| `Value::HostOpaque` 引数を受けて同じ不透明値を返す関数とホスト定義エフェクト | 中身を改変せずホストコールバックへ往復でき `std::fs` へ触れない | I3 |
| C ABI（`emet_engine_new` -> プロジェクト読込 -> 呼出 -> `emet_buffer_free` -> 解放） | `catch_unwind` 保護のもと正常値とエラーの双方が安全に返りリークしない | I4 |

## 受けいれ条件

- A1: `SourceProvider` / `MemorySourceProvider` と `EmbedEngine` / `LoadedProgram` が実装され、ディスク対オンメモリ同値性、複数モジュール呼出、および `Value::HostOpaque` 受け渡しテストが通過する。
- A2: `max_return_spread` 制限と `E04107` の [src/explain.rs](../../src/explain.rs) 1 対 1 登録、ホスト再入燃料制限、および純粋 IDE クエリ API テストが通過する。
- A3: `rlib` / `staticlib` / `cdylib` ビルド、`include/emet.h` と C ABI エントリポイント群の結合検証、および `cargo test --locked --all-targets` と `cargo clippy --all-targets -- -D warnings` が通過する。

## テスト設計

- 単体テスト、結合テスト、および C ABI 境界テストを以下の命名で実装する。
  - `ADR 0024 I1: MemorySourceProviderの複数モジュール評価結果がディスク読込と一致する`
  - `ADR 0024 I2: max_return_spread超過時に指数展開せずE04107で有限時間停止する`
  - `ADR 0024 I3: HostOpaque値とカスタムホストモジュール登録が純粋サンドボックス内で往復する`
  - `ADR 0024 I4: C_ABIの生成とCBOR呼出とIDEクエリとメモリ解放が安全に通過する`
  - `ADR 0024 A1: EmbedEngineとLoadedProgramの複数回呼出およびmcore_ir取得テストが通る`
  - `ADR 0024 A2: E04107のexplain整合と純粋IDEファサード全メソッド結合テストが通る`
  - `ADR 0024 A3: staticlibとcdylibとincludeヘッダの整合とclippyおよび全テストが通る`

## トレードオフ

- `C ABI` での値交換を CBOR バイト列（[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) のコーデック流用）と不透明ハンドルへ集約するため 1 呼び出しあたりわずかな直列化コストが生じるが、C 構造体の深い再帰解放に伴う UAF（Use-After-Free）や ABI 不一致を根本から排除できる。
- [src/module.rs](../../src/module.rs) と [src/manifest.rs](../../src/manifest.rs) の全ファイル読込へ `SourceProvider` 引数を通す改修は広く及ぶものの、既存 CLI を `OsSourceProvider` へ委譲するだけでディスク版とメモリ版の決定性一致を構造的に保証できる。

## 参考文献

- [ADR 0002: Cargo 型プロジェクトマニフェスト `emet.toml` と 1 ファイル 1 モジュール解決規則](0002-project-manifest-and-module-resolution.md)
- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](0005-diagnostic-principles-and-explain.md)
- [ADR 0009: パス封じ込め強制、パーサ再帰深度上限、および境界形式検証](0009-sandbox-path-containment-and-recursion-bounds.md)
- [ADR 0017: フル言語機能対応の `mcore-ir` 降下、パッケージ単位解決、およびバックエンド連携](0017-full-language-mcore-ir-lowering-and-package-build.md)
- [ADR 0018: `peg-hs` rc8 の CBOR 形式 CST と AST の復号および外部パーサ連携](0018-peg-hs-rc8-cbor-cst-ast-decoding.md)
- [ADR 0019: ロスレス CST フォーマッタの完全化と構造改行およびレイアウト整合](0019-lossless-cst-formatter-and-layout-completion.md)
- [ADR 0020: スコープ解決とパッケージ横断検査を備えたリンタの完全化](0020-scope-resolved-linter-and-package-analysis.md)
- [ADR 0021: LSP の全機能実装とワークスペース解決および UTF-16 位置整合](0021-lsp-full-features-workspace-and-utf16.md)
