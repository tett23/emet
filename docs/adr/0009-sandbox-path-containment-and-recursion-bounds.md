# ADR 0009: パス封じ込め強制、パーサ再帰深度上限、および境界形式検証

Status: accepted-pending

## 文脈

2026-12-08 の[セキュリティ監査記録](../audits/2026-12-08-security-audit.md)および[適合監査記録](../audits/2026-12-08-conformance-audit.md)により、サンドボックス配下のシンボリックリンク経由のホスト越境、`[package].entry` の相対パス検証欠如、純粋テスト区分での実ファイル読み書き、および構文とマニフェストパーサの無制限再帰によるスタックオーバーフローが判明した。
これらは [ADR 0001](0001-language-core-syntax-and-evaluation.md)、[ADR 0002](0002-project-manifest-and-module-resolution.md)、および [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) の境界保証を破るため、境界検査の是正と Lean 4 による停止性および封じ込め不変条件の形式証明を行う。

## 調査した事項

- `src/runtime/mod.rs`（60〜83 行、178〜248 行）は `is_absolute()` と `ParentDir` のみ拒否しており、`sandbox_root` 内部に配置されたシンボリックリンクがホスト側の任意ファイルを指す場合に読み書きおよび `remove_dir_all` を阻止できていない。
- `src/manifest.rs`（166〜169 行）の `EmetManifest::resolve_entry_file` は `..` と絶対パスを検証せずに結合するため、[ADR 0002](0002-project-manifest-and-module-resolution.md) の「任意のプロジェクト外パスへの無制限な相対パス探索」を実装しない規則に違反している。
- `src/testing/emet_bridge.rs`（582 行、603〜746 行）は `TestEffectClass::PureDeterministic` とマークされたテストや `TestTree` 構築中に `GoldenString`、`GoldenStringDiff`、および `DocFile` 経由で直接 `fs::read_to_string` 等を呼び、582 行の `tiers_owned.iter().take(depth + 1)` における `usize::MAX` 時のオーバーフロー防止も欠いている。
- `src/json.rs`（9 行）が `DEFAULT_MAX_JSON_DEPTH = 256` を持つ一方、`src/manifest.rs`（642〜741 行）の `TomlParser` と `src/syntax.rs`（2385〜2631 行、2958〜3379 行）の構文パーサには再帰深度上限が存在しない。

## 実装すること

1. **正規化ベースの実パス封じ込め検査**：
   - `RuntimeHostHandler::resolve_path` において `canonical_sandbox_root`（`fs::canonicalize` による `sandbox_root` の正規化パス）を保持し、既存祖先ディレクトリを含む `fs::canonicalize`（未作成リーフに対する親ディレクトリ基準の正規化と各要素リンク解決を含む）によって解決後パスが `canonical_sandbox_root` 自身またはその配下に留まることのみを許可する。
   - `EmetManifest::resolve_entry_file` で絶対パス、親ディレクトリ参照 `..`、およびパッケージルート外を指すシンボリックリンクをコンパイル時および構成解決エラーとして拒否する。
2. **純粋テスト区分での実ファイル操作禁止**：
   - `TestEffectClass::PureDeterministic` 配下の `GoldenString`、`GoldenStringDiff`、および `DocFile` からの直接ホストファイルシステム参照を廃止し、決定論的サンドボックスハンドラまたは型分離された `itHost` と `goldenVsFile` 境界へ移動する。
   - `src/testing/emet_bridge.rs`（582 行）の `depth + 1` を `depth.saturating_add(1)` に置き換える。
3. **パーサ再帰深度上限の統一導入**：
   - `TomlParser` に `MAX_TOML_DEPTH = 128`、Emet 構文パーサに `MAX_SYNTAX_DEPTH = 256` の明示的な再帰予算を導入し、超過時はパニックやスタックオーバーフローを起こさず診断エラーを返す。
4. **Lean 4 によるパス封じ込めおよびパーサ停止性の形式検証**：
   - `formal/PathContainment.lean` を追加し、正規化パス解決モデルに対して受理された正規化パスが必ず `sandbox_root` を接頭辞に持つ定理を証明する。
   - 同ファイルに深度ガス付きパーサモデルを定義し、再帰下降ごとに残余深度が狭義単調減少して有限ステップで必ず停止する定理を証明する。

## 実装しないこと

- 外部テストコーパス用のシンボリックリンクによるパッケージ外参照の例外許可。
- サンドボックス外のホスト環境に対する動的権限昇格フック。

## 不変条件

- I1: サンドボックス配下のあらゆるシンボリックリンク操作および未存在パス作成でも、正規化解決後のパスは常に `canonical_sandbox_root` 自身またはその配下に収まり、越境要求は必ずエラーになる。
- I2: `[package].entry` に絶対パス、親ディレクトリ参照 `..`、またはパッケージ外へのシンボリックリンクが指定された場合、ファイル読込を行わずエラーを返す。
- I3: `TestEffectClass::PureDeterministic` の下で実行される `GoldenString`、`GoldenStringDiff`、および `DocFile` がホストファイルシステムへ直接 `fs` アクセスを行う経路は存在しない。
- I4: `TomlParser` および Emet 構文パーサは、それぞれの最大深度を超える深いネスト入力に対してスタックオーバーフローせず終了コード 1 または 2 の構造化エラーで終了し、その有限停止性と封じ込め性質は `lean formal/PathContainment.lean` で検証される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| サンドボックス外を指す symlink 経由の読込、書込、削除、および未作成リーフ書込 | すべて正規化検査で越境を検出しエラーを返す | I1 |
| `[package].entry = "../../etc/passwd"` または `/etc/passwd` または外部向き symlink | マニフェスト解析段階でエラーとして拒否される | I2 |
| `PureDeterministic` 区分でホストの任意ファイルパスを指定した `GoldenString`、`GoldenStringDiff`、または `DocFile` | ホスト FS を読まずサンドボックスまたは型境界エラーで拒否される | I3 |
| 深さ 129 以上の TOML 配列表記および深さ 257 以上の Emet 括弧式 | クラッシュせず明示的な深度超過エラーを返し `formal/PathContainment.lean` が終了コード 0 で通る | I4 |

## 受けいれ条件

- A1: `RuntimeHostHandler`、`EmetManifest::resolve_entry_file`、および `emet_bridge.rs` が上記すべての越境経路を拒否する単体および結合テストが通過する。
- A2: 深度超過の悪意ある TOML 入力と Emet ソース入力でスタックオーバーフローせず診断を返して終了する。
- A3: `lean formal/PathContainment.lean` が `sorry` なしで型検査を通過し、実装対応が `docs/research/formal-verification-models.md` に記録される。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0009 I1: サンドボックス外を指すsymlink経由の読み書きと削除を拒否する`
  - `ADR 0009 I2: マニフェストのentryにおける親ディレクトリ遡上と絶対パスを拒否する`
  - `ADR 0009 I3: 純粋テスト区分からホストファイルシステムへの直接アクセスを遮断する`
  - `ADR 0009 I4: 深いネストのTOMLとEmet構文を深度上限エラーで安全に停止させる`
  - `ADR 0009 A1: パス封じ込めとテスト境界分離が既存パッケージ機能を壊さず動作する`
  - `ADR 0009 A2: 境界値直前のネスト入力が受理され超過入力が診断エラーとなる`
  - `ADR 0009 A3: Lean4のPathContainmentモデルがsorryなしで検証される`

## トレードオフ

- パス操作ごとに祖先要素を含む正規化を行うため軽微なシステムコール増加が生じるが、シンボリックリンクを用いた任意のファイル破壊および情報漏洩を構造的に防止できる。
- 再帰深度上限を固定値（TOML 128、Emet 構文 256）で設けることで極端に深い生成コードが拒否されるが、通常プログラムには十分な余裕を持ちつつ DoS 停止を確実に防げる。

## 参考文献

- [2026-12-08 セキュリティ監査記録](../audits/2026-12-08-security-audit.md)
- [2026-12-08 適合監査記録](../audits/2026-12-08-conformance-audit.md)
- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0002](0002-project-manifest-and-module-resolution.md)
- [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)
