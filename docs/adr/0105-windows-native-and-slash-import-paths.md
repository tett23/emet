# ADR 0105: Windows ネイティブ完全対応と import パス区切りの `/` 統一

Status: proposed

## 文脈

[ADR 0097](0097-support-windows-native-staticlib-and-ci.md) で Windows 向け静的ライブラリ（`x86_64-pc-windows-msvc` / `x86_64-pc-windows-gnu`）のビルドと `runtime::` ユニットテストが導入されたが、`.github/workflows/ci.yml` の `rust-windows` ジョブは全ユニットテスト（`cargo test --locked --lib`）やモジュール・LSP・結合テストを実行していない。また、Windows 環境ではファイルシステムパス区切り（`\`）、`canonicalize` による verbatim プレフィックス（`\\?\C:\...`）、および `file:///C:/...` URI との不整合が起きうる。

本 ADR は、`import` 文および `emet.toml` の相対パス区切りを `/` に統一した上で、Windows ネイティブ環境での全ユニットテストおよびモジュール・LSP・コンパイル動作を完全に保証する仕様を定める。

## 調査した事項

- [src/manifest.rs](../../src/manifest.rs#L1710-L1720) の `is_valid_relative_path` および [src/module.rs](../../src/module.rs#L1407-L1416) の `resolve_relative_import` はすでに `\` を含む相対パスを拒否している。
- 一方、Windows の `fs::canonicalize` が返す verbatim プレフィックス（`\\?\`）や、ドライブレター付きパス、LSP URI（`file:///C:/...`）、`ModuleId` / `Diagnostic` / `emet_bridge` 内のパス文字列化、`src/peg_json.rs` の動的ライブラリ・CLI 解決（`libpeghs.dll` / `peg-hs.exe`）について、Windows 実機（`windows-latest`）での全ユニットテスト通過が未検証である。
- [.github/workflows/ci.yml](../../.github/workflows/ci.yml#L266-L269) の `rust-windows` ジョブは `cargo test --locked --lib runtime::` のみを実行している。

## 実装すること

1. **パス区切りの `/` 統一と Windows パス正規化**:
   - すべての相対 `import` パスおよび `emet.toml`（`entry`, `dependencies.*.path`）のパス区切りを `/` のみに統一し、`\` を含む指定は診断エラーで拒否する仕様を明文化・維持する。
   - Windows のファイルシステムパス（`canonicalize` の `\\?\` プレフィックス除去を含む）から生成する `ModuleId`、診断ファイル名、LSP URI、および `FrontendCoreModule` / `haskell_import` 内部表現では、区切り文字を `/` に正規化する共通ヘルパーを適用する。
2. **Windows ネイティブのパーサ・LSP・テストランナー対応**:
   - `src/peg_json.rs` の `libpeghs.dll` / `peg-hs.exe` 探索、および `src/lsp.rs` の Windows URI（`file:///C:/...` ↔ `PathBuf`）変換を Windows ネイティブで動作させる。
   - Windows での `cargo test --locked --lib` 全件通過を阻む Unix 固有前提があれば解消する。
3. **CI 拡張（`.github/workflows/ci.yml`）**:
   - `rust-windows` ジョブで `cargo test --locked --lib` 全件および `tests/adr0105.rs` を実行する。

## 実装しないこと

- 相対 `import` 構文や `emet.toml` での `\` 区切りの許容（全プラットフォームで `/` のみを正規区切りとする）。

## 不変条件

- I1: Windows を含む全プラットフォームで、相対 `import` パスおよび `emet.toml` パスは `/` 区切りのみ受理され、`\` を含むパスはエラーとなる。
- I2: Windows の `\\?\C:\...` verbatim パスおよび `file:///C:/...` LSP URI の相互変換・モジュール解決が一貫して動作する。
- I3: Windows（`windows-latest`）上で `cargo test --locked --lib` 全テストおよび `tests/adr0105.rs` が通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `import "./sub/mod.emet"` | 全 OS で解決成功 | I1 |
| `import ".\\sub\\mod.emet"` / `entry = "src\\main.emet"` | 全 OS で診断エラー | I1 |
| `\\?\C:\work\pkg\src\Main.emet` と `file:///C:/work/pkg/src/Main.emet` | プレフィックス正規化・URI 往復が一致 | I2 |
| `windows-latest` での `cargo test --locked --lib` | 全件通過 | I3 |

## 受けいれ条件

- A1: `tests/adr0105.rs` が `I1`・`I2` を検証し、`windows-latest` 上の `rust-windows` ジョブで `cargo test --locked --lib` と `tests/adr0105.rs` が通過する。

## テスト設計

`tests/adr0105.rs` に `adr0105_i1_import_and_manifest_enforce_forward_slash` および `adr0105_i2_windows_verbatim_and_file_uri_normalization` を実装し、Windows 固有ロジックはクロスプラットフォーム単体テストおよび `windows-latest` CI の双方で検証する。

## トレードオフ

全プラットフォームで `/` のみを許すことで、Windows 上の `emet` プロジェクトをそのまま Linux / macOS / Wasm でも同一のソースでビルド・検査できる可搬性を優先している。

## 参考文献

- [ADR 0097: Windows ネイティブターゲット向け静的ライブラリ対応と CI 検証](0097-support-windows-native-staticlib-and-ci.md)
- [src/manifest.rs](../../src/manifest.rs#L1710-L1720)
- [src/module.rs](../../src/module.rs#L1407-L1435)
