# ADR 0023: 内蔵ビルド経路のパッケージ統合および WASI とネイティブターゲット境界の明確化

Status: superseded [{"part":"実装すること","by":["docs/adr/0025-mimoid-library-backend-and-mcor-v2.md"],"kind":"supplement","note":"組み込みコード生成を mimoid へ一本化し、内蔵 emet build で全 7 ターゲットおよびライブラリ出力に対応"}]

## 文脈

[ADR 0002](0002-project-manifest-and-module-resolution.md)、[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md)、および [ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md) によって、`emet build` の `--emit mcore-ir` および `--mimoid` 経路は `emet.toml` の複数モジュールプロジェクト全体を一つの成果物へ降下できるようになった。
しかし、既定の内蔵 `--emit wasm` 経路（`--emit auto` かつ外部バックエンド未指定時）および `--target` のターゲット三つ組（`TargetTriple`）処理には、未接続の単一ファイル限定パスと実体と食い違う出力挙動が残っている。
誤った拡張子 `.o` への Wasm 出力やマルチモジュールプロジェクトの失敗を防ぐため、本 ADR で内蔵ビルド経路の統合範囲とターゲット能力境界を確定する（採択時に [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) および [ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md) への補足関係を記録する）。

## 調査した事項

- [src/compiler/mod.rs](../../src/compiler/mod.rs#L442-L554) の `run_build_cli` は `cfg.emit == EmitKind::McoreIr || mimoid_driver.is_some()` の分岐（[src/compiler/mod.rs#L442-L454](../../src/compiler/mod.rs#L442-L454)）でだけ `project_root` に対する `build_package_mcore_ir` を呼び出し、内蔵の既定 Wasm 経路（[src/compiler/mod.rs#L500-L554](../../src/compiler/mod.rs#L500-L554)）は `project_root` がある場合でも単一ファイル `resolved_input` のみを読んで `compile_module_to_artifacts` へ渡す。
- そのため、複数モジュールで構成された `emet.toml` プロジェクトのルートで `emet build` を引数なしまたは既定のまま実行すると、他モジュールへの参照解決および結合が行われず失敗する。
- [src/compiler/wasm.rs](../../src/compiler/wasm.rs#L24-L38) の `emit_wasm` は引数 `_flavor: WasmFlavor` を受け取るだけで内部で一切分岐せず、`UnknownUnknown`、`WasiP1`、および `ComponentCore` のいずれもまったく同一の素の Wasm バイナリを出力する。
- さらに [src/compiler/mod.rs](../../src/compiler/mod.rs#L121-L137) は `Aarch64AppleDarwin`、`Aarch64UnknownLinuxGnu`、`X86_64UnknownLinuxGnu`、および `X86_64UnknownLinuxMusl` のネイティブターゲットに対して `wasm_flavor()` で `WasmFlavor::UnknownUnknown` を返しつつ `default_extension()` で `"o"` を返すため、`--mimoid` または `--emetc` を指定せずに `--target x86_64-unknown-linux-musl` 等を指定すると Wasm マジック番号 `\0asm` を持つバイナリが `.o` ファイルへ書き出される。

## 実装すること

1. **内蔵 `--emit wasm` 経路の `emet.toml` パッケージビルド統合（[src/compiler/mod.rs](../../src/compiler/mod.rs)）**：
   - `project_root` が存在する環境で内蔵 `--emit auto` または `--emit wasm` を実行した場合も、`build_package_mcore_ir` と同じプロジェクト解決（`resolve_project_from_dir`、`check_project_dir`、および `lower_modules_to_mcore`）を用いてパッケージ全体の純粋サブセットを単一の `CoreProgram`、`SsaProgram`、および WebAssembly モジュールへ降下する `build_package_wasm` 経路を追加する。
   - これにより、マルチモジュールプロジェクトでも `emet build` が `--dump-mcore`、`--dump-mssa`、`--stats`、`--no-opt`、および `--no-tail-call` を保ったまま有効な `.wasm` を生成する（未処理効果式が残る場合は従来どおり `E04001` を返す）。
2. **`WasmFlavor` とターゲット三つ組能力境界の厳格化（[src/compiler/mod.rs](../../src/compiler/mod.rs)、[src/compiler/wasm.rs](../../src/compiler/wasm.rs)）**：
   - 外部バックエンド（`--mimoid` または `--emetc`）が指定されていない内蔵コード生成経路では、`TargetTriple` ごとの対応可否を明示的に検査する。
   - ネイティブターゲット（`aarch64-apple-darwin`、`aarch64-unknown-linux-gnu`、`x86_64-unknown-linux-gnu`、`x86_64-unknown-linux-musl`）が内蔵 `--emit wasm` / `--emit auto` 経路へ直接渡された場合は、`.wasm` バイト列を `.o` として書き出す誤動作を廃止し、外部バックエンド（`--mimoid`、`--emetc`）または `--emit mcore-ir` の利用を案内する診断エラーで拒否する（終了コード 2）。
   - `wasm32-wasip1`（`WasmFlavor::WasiP1`）では、`memory` エクスポートに加えて WASI preview1 最小規定に沿う `_start`（エントリ関数がある場合）のエクスポートおよび `WasmFlavor` に応じた出力生成を `emit_wasm` へ実装する。
   - `wasm32-wasip2`（`WasmFlavor::ComponentCore`）はコンポーネントモデル変換未実装のまま無警告で素のモジュールを出すのではなく、明示的に未対応メッセージ（終了コード 2）で拒否するか将来のコンポーネント層導入まで予約境界として扱う。

## 実装しないこと

- 外部依存または内蔵アセンブラによる ELF、Mach-O、または PE オブジェクトファイルの直接生成（ネイティブコード生成は `mimoid` / `emetc` 連携の責務とする）。
- Component Model（Canonical ABI）エンコーダのフル実装。

## 不変条件

- I1: 複数モジュールから成る純粋な `emet.toml` プロジェクトに対し、内蔵 `emet build`（`--emit auto` / `--emit wasm`）は全モジュールを解決して有効な WebAssembly（`\0asm\x01\x00\x00\x00`）を出力し、同じ入力の `mSSA` VM および評価器出力と一致する。
- I2: `--mimoid` と `--emetc` を伴わない内蔵 `emet build --target <native-triple>` は、`.wasm` バイト列を `.o` ファイルへ書き出すことなく終了コード `2` で明示拒否し、壊れた出力ファイルを残さない。
- I3: `--emit mcore-ir` または `--mimoid` / `--emetc` 経路の既存動作（ネイティブターゲット含む）は完全に維持され、`wasm32-unknown-unknown` と `wasm32-wasip1` の出力差が `WasmFlavor` ごとに検証可能である。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 2 モジュール構成の `emet.toml` プロジェクトに対する既定 `emet build` | 単一ファイル扱いにならず統合された有効 `.wasm` を出力する | I1 |
| `--mimoid` なしでの `emet build --target aarch64-apple-darwin foo.emet` | `.wasm` を `.o` へ書かずエラーメッセージと終了コード `2` を返す | I2 |
| `--emit mcore-ir` および `--target wasm32-wasip1` でのビルド | `MCOR` バイナリおよび WASI 対応済み Wasm モジュールを正常生成する | I3 |

## 受けいれ条件

- A1: `emet.toml` 複数モジュール環境での内蔵 `emet build`（`--emit wasm` / `--emit auto`）結合テストが通過する。
- A2: 内蔵ネイティブターゲットおよび `wasm32-wasip2` の無出力拒否テスト、ならびに `wasm32-wasip1` 出力形式テストが通過する。
- A3: 既存の `--emit mcore-ir` / `--mimoid` / `emet.toml` テスト、および `cargo test --locked --all-targets` と `cargo clippy --all-targets -- -D warnings` が通過する。

## テスト設計

- 単体テストおよび結合テストを以下の命名で実装する。
  - `ADR 0023 I1: 内蔵emet_buildが複数モジュールemet_tomlから単一Wasmを生成する`
  - `ADR 0023 I2: 外部ドライバなしの内蔵ネイティブターゲット指定を出力なしで拒否する`
  - `ADR 0023 I3: wasm32_wasip1のflavor分岐とmcore_irおよびmimoid経路互換が保たれる`
  - `ADR 0023 A1: マルチモジュール内蔵Wasmビルドとdump_mcoreおよびstats結合テストが通過する`
  - `ADR 0023 A2: 非対応ターゲット拒否時の出力ファイル非生成テストが通過する`
  - `ADR 0023 A3: clippyと既存コンパイラ全テストが通過する`

## トレードオフ

- ネイティブターゲットをサイレントに `.wasm` 出力せずエラー拒否することで従来のダミー成功に依存する呼び出しは通らなくなるが、利用者が偽のネイティブオブジェクトファイル `.o` を得て混乱するバグを防げる。
- 内蔵の複数モジュール Wasm ビルドでも `lower_modules_to_mcore` を共有することで、`--emit mcore-ir` とのマングリングや可視性規則の乖離をなくせる。

## 参考文献

- [ADR 0002: Cargo 型プロジェクトマニフェスト `emet.toml` と 1 ファイル 1 モジュール解決規則](0002-project-manifest-and-module-resolution.md)
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0016: バイナリ形式 `mcore-ir` の生成、`--emit mcore-ir`、および形式検証](0016-emit-binary-mcore-ir.md)
- [ADR 0017: フル言語機能対応の `mcore-ir` 降下、パッケージ単位解決、およびバックエンド連携](0017-full-language-mcore-ir-lowering-and-package-build.md)
- [cli-specification-proposal.md](../research/cli-specification-proposal.md)
