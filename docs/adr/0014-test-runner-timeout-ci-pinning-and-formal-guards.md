# ADR 0014: テストランナー実タイムアウトと状態機械照合強化、CI ツールチェーン固定、および並列形式仕様拡張

Status: accepted-pending

## 文脈

2026-12-08 の[セキュリティ監査記録](../audits/2026-12-08-security-audit.md)と[適合監査記録](../audits/2026-12-08-conformance-audit.md)は、[ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) の実装細部における `timeout_ms` の事後計測問題、`extract_doctests_from_source` 使用、空スイート時 JSON メタデータのハードコード、`check_state_machine_parallel` の出力未照合、および `.github/workflows/ci.yml` における Rust ツールチェーン版未固定を指摘した。
テストのハング防止と並列状態機械の線形化検証の信頼性を高めるため、実装修正と `formal/TestScheduler.tla` の形式仕様拡張を定める。

## 調査した事項

- `src/testing/runner.rs`（518〜521 行）はテスト関数が返った後に経過時間と `timeout_ms` を比較しているだけであり、無限ループやデッドロックでハングしたテストを制限時間内に強制終了できない。
- `src/testing/emet_bridge.rs`（84〜86 行、146 行）は `run_emet_tests` において [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) が定めた `extract_doctests_from_cst` ではなく `extract_doctests_from_source` を呼び出し、`files.is_empty()` かつ `--format json` のときに実際の設定値を無視して `seed: 1, jobs: 1` を固定出力している。
- `src/testing/state_machine.rs`（166〜176 行）の `check_state_machine_parallel` は各コマンドが `Ok` かのみ検査しており、コマンドの実際の戻り値 `O` が参照モデルの遷移が予測する期待出力と一致するか照合していない。
- `.github/workflows/ci.yml`（34〜41 行）には `rust-toolchain.toml` およびアクションによるバージョン固定が無く、ランナー環境更新による `clippy -D warnings` の非決定的な破壊リスクがある。

## 実装すること

1. **実期限監視によるテスト `timeout_ms` 強制終了**：
   - `runner.rs` のワーカー実行に期限監視機構（タイムアウト付きチャネル待機および中止フラグ通知）を導入し、応答しないテストを指定 `timeout_ms` 超過時に即座に `Timeout` 失敗として確定させ、終了したテストやハングによる `ema_duration_us` 歪み防止規則を適用する。
2. **`doctest` CST 抽出、JSON メタデータ整合、および並列状態機械出力照合**：
   - `run_emet_tests` を `extract_doctests_from_cst` 経路へ統一する。
   - `--format json` 出力時に空スイートであっても CLI や呼び出し元から渡された実 `seed` と実 `jobs` をそのまま記録する。
   - `check_state_machine_parallel` の全線形化探索において、各コマンドの成功成否だけでなく戻り値 `O` とモデル遷移が返す期待出力の完全一致を検証する。
3. **CI Rust ツールチェーン版の固定**：
   - リポジトリルートへ `rust-toolchain.toml` を追加し（`channel` を具体的な安定版番号へ固定し `components = ["rustfmt", "clippy"]` と `profile = "minimal"` を指定）、ローカル開発環境と `.github/workflows/ci.yml` のビルドと診断再現性を固定する。
4. **TLA+ による強制タイムアウトおよび状態機械整合性の拡張**：
   - `formal/TestScheduler.tla`（または独立モジュール `formal/TestTimeoutAndModel.tla`）を拡張して `Timeout(w, dur)` 遷移とモデル出力照合述語を追加し、タイムアウト発生時も `AllDone` へ必ず収束すること（`TimeoutTerminates`）、タイムアウトしたテストで `timings[tid]` の履歴 EMA が破壊されないこと（`TimingsSafeOnTimeout`）、および状態機械出力が参照モデル遷移と一致することを不変条件として定義する。

## 実装しないこと

- テストハング時にホストプロセスごと OS シグナル `SIGKILL` を行って兄弟テストの集計まで失わせる強制終了方式（スレッド協調キャンセルと隔離ハンドルで個別テストのみ `Timeout` 化し [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) の一括報告を守る）。
- Nightly の不安定な Rust ツールチェーン機能の採用。

## 不変条件

- I1: `timeout_ms` を超えて応答しないテストは、無限ループテストが含まれていてもスイート全体の待機時間を無限に延ばさず `Timeout` 失敗として報告され、後続テストと決定論的木順報告が維持される。
- I2: `check_state_machine_parallel` は、コマンドが `Ok` を返しても戻り値 `O` がモデル期待出力と食い違う場合に必ず反例として検出し失敗する。
- I3: `run_emet_tests` は CST 経路から `doctest` を抽出し、空スイート時の JSON 出力でも指定された実 `seed` と実 `jobs` を正確に返す。
- I4: `rust-toolchain.toml` により CI と手元の `rustc` / `clippy` / `rustfmt` 版が固定され、拡張 TLA+ 仕様のタイムアウト終端不変条件と仕様記述が実装と一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `timeout_ms = 50` で 5000 ms スリープするテストと正常テストの混在スイート | タイムアウト対象が概ね 50 ms 付近で失敗確定し全件報告が完了する | I1 |
| モデル状態と異なる戻り値 `O`（`Ok(wrong_val)`）を返す並列状態機械テスト | 偽陽性の成功にならず不一致反例を報告して失敗する | I2 |
| 空の `.emet` ファイル群に対する `--seed 77 -j 4 --format json` 実行と CST 抽出対象ファイル | JSON に `seed: 77, jobs: 4` が出力され CST のスパン情報が付く | I3 |
| `rust-toolchain.toml` 検証と拡張 `TestScheduler.tla` の対応検査 | 明示バージョン固定が確認され TLA+ 不変条件が検査と一致する | I4 |

## 受けいれ条件

- A1: `timeout_ms` 超過テストがハングせずに `Timeout` として記録され、`ema_duration_us` を歪めない結合テストが通過する。
- A2: `extract_doctests_from_cst` 経由実行、空スイート JSON メタデータ、`check_state_machine_parallel` の戻り値不一致検出の単体テストが通過する。
- A3: `rust-toolchain.toml` が有効で CI ビルドが通り、`docs/research/formal-verification-models.md` に拡張 TLA+ モデル対応が反映される。

## テスト設計

- 単体テスト、結合テスト、および構成検証を以下の命名で実装する。
  - `ADR 0014 I1: timeout_ms超過の停止テストが制限時間で失敗終了し他テスト報告を守る`
  - `ADR 0014 I2: 並列状態機械テストがコマンド戻り値Oとモデル期待値の不一致を検出する`
  - `ADR 0014 I3: CST経由doctest抽出と空スイートJSONの実seedと実jobs出力が一致する`
  - `ADR 0014 I4: rust_toolchain_toml固定とTLA仕様タイムアウト遷移整合を検証する`
  - `ADR 0014 A1: タイムアウト発生時にema_duration_usが歪まない履歴更新を確認する`
  - `ADR 0014 A2: CST経由doctestと空スイートJSON整合および並列状態機械出力照合が退行せず通る`
  - `ADR 0014 A3: rust_toolchain_tomlによる版固定と拡張TLA仕様の形式対応が検証される`

## トレードオフ

- `timeout_ms` 超過時に別スレッドで停止テストの返却を待たずに親ランナーが見限る方式は、不応答ワーカーの OS スレッド資源が一時残存し得る一方、協調テストコードの早期失敗報告とプロセス全体の決定論的継続性を保てる。
- `rust-toolchain.toml` で特定バージョンへ固定すると新 Rust リリースごとの手動更新が必要になるが、警告ゼロ検査 `-D warnings` の突然の破損を防げる。

## 参考文献

- [2026-12-08 セキュリティ監査記録](../audits/2026-12-08-security-audit.md)
- [2026-12-08 適合監査記録](../audits/2026-12-08-conformance-audit.md)
- [formal-verification-models.md](../research/formal-verification-models.md)
- [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)
