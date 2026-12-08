# ADR 0022: REPL の対話支援完成と欠落ホストエフェクト実装

Status: accepted-pending

## 文脈

[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md)、[CLI 仕様提案](../research/cli-specification-proposal.md)、および [仕様書](../specifications.md#L141) は、`emet repl` が端末プロンプト、Tab 補完、`--import-root` によるモジュール取り込み、空行および EOF 確定の複数行最上位宣言、パイプ時の単一行値出力、ならびに許可範囲に基づくエフェクト制御を提供することを定めている。
また、[ADR 0007](0007-standard-library-and-independent-runtime.md) に基づく標準ライブラリカタログ（[src/stdlib.rs](../../src/stdlib.rs)）および組み込み効果定義（[src/effects.rs](../../src/effects.rs)）には、`Console.readLine` と `Exit.exitWith` が登録されている。
しかし、現行の [src/repl.rs](../../src/repl.rs) と [src/runtime/mod.rs](../../src/runtime/mod.rs) にはこれら複数の要素が未実装のまま残っているため、本 ADR で不足仕様と不変条件を確定する（採択時に [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) および [ADR 0007](0007-standard-library-and-independent-runtime.md) への補足関係を記録する）。

## 調査した事項

- [src/repl.rs](../../src/repl.rs#L25) および [src/repl.rs](../../src/repl.rs#L336-L364) は `--import-root <DIR>` オプションを解析して [ReplSession](../../src/repl.rs#L41-L45) の `import_root` フィールドへ格納するものの、`eval_input`（[src/repl.rs#L65-L144](../../src/repl.rs#L65-L144)）が `self.import_root` を一度も読み取らず、`import` 文が外部モジュールの型と定義を解決できない。
- [src/repl.rs](../../src/repl.rs#L222-L309) の `needs_continuation` は未閉じ括弧と末尾演算子だけを見るため、`f :: Int -> Int` の後に次行へ `f x = x` を入力する複数行の型シグネチャ付き宣言を 1 行目で確定して `E01005`（対応する等式がない）として失敗させる。
- [src/repl.rs](../../src/repl.rs#L368-L408) は端末接続時でも通常の `read_line` だけを行っており、Tab 補完機能および `:type` や `:help` や `:reset` や `:quit` などの対話メタコマンドを持たない。
- [src/repl.rs](../../src/repl.rs#L56-L62) は `eval_config` を純粋設定のまま固定しており、[CLI 仕様提案](../research/cli-specification-proposal.md#L87) が記述する「明示許可されたエフェクト範囲への制限」を指定する手段がない。
- [src/effects.rs](../../src/effects.rs#L207-L229) および [src/stdlib.rs](../../src/stdlib.rs#L1915-L1946) に定義された `Console.readLine` と `Exit.exitWith` は、[src/runtime/mod.rs](../../src/runtime/mod.rs#L580-L732) の `RuntimeHostHandler::perform` に一致分岐が存在せず、呼び出すと `"unsupported host effect"` で失敗する。

## 実装すること

1. **REPL の `--import-root` 解決と複数行最上位宣言入力（[src/repl.rs](../../src/repl.rs)）**：
   - `ReplSession` が `import_root`（未指定時はカレントディレクトリ配下の `emet.toml` ルートまたは作業ディレクトリ）から `import` 先モジュールを探索し、複数ファイル環境用の型環境と評価環境へ取り込んで `eval_input` を検査および評価できるようにする。
   - 型のシグネチャ行（`::` を含み、同一入力内に未対合のシグネチャが残る場合）や `data`、`class`、`effect`、`instance` 開始行を継続待ちと判定し、空行または EOF で宣言ブロックを確定させて型シグネチャと等式をまとめて登録できるようにする（完全な単一行式およびパイプ入力は従来どおり即座に評価する）。
2. **REPL の Tab 補完と対話コマンドおよび明示エフェクト許可（[src/repl.rs](../../src/repl.rs)）**：
   - 純粋関数 `complete_repl_input(session: &ReplSession, line_prefix: &str) -> Vec<String>` を実装し、セッション内で定義した変数と型、`import` で取り込んだ公開シンボル、`std::*` モジュール名と関数名、予約語、および `:type` 等のメタコマンドを決定論的な辞書順で返す。
   - 端末対話モード（`is_tty == true`）では、最小限の外部依存なし Termios 生入力または行入力抽象を介して Tab キーでの共通接頭辞補完および候補表示、`:type <expr>`、`:help`、`:reset`、および `:quit` を提供し、パイプ入力時の単一行出力契約を保つ。
   - `--allow-effect <EFFECT>` オプション（複数指定可）を追加し、既定では純粋のみを許可して未許可エフェクトを `E04001` で拒否しつつ、明示許可したエフェクトだけを対話セッションのハンドラで実行できるようにする。
3. **欠落ホストエフェクト `Console.readLine` および `Exit.exitWith` の実装（[src/runtime/mod.rs](../../src/runtime/mod.rs)）**：
   - `RuntimeHostHandler::perform` に `("Console", "readLine", [Value::Unit])` を追加し、注入可能な入力ストリームまたは標準入力から 1 行の UTF-8 文字列を読み取って末尾の改行（`\n` および `\r\n`）を除いて `Value::String` を返す（EOF 時は空文字列または規定の扱いとしてパニックさせない）。
   - `RuntimeHostHandler::perform` に `("Exit", "exitWith", [val])` を追加し、プロセス全体を即時終了させてテストランナーや REPL を破壊するのではなく、終了コード `i64` を保持した構造化終了シグナルとして評価器およびランナー境界へ伝播し、CLI エントリポイントやテストで決定論的に終了コードを検証できるようにする。

## 実装しないこと

- リモートレジストリからの REPL 内動的パッケージダウンロード。
- 外部行編集クレート（`rustyline` 等）の [Cargo.toml](../../Cargo.toml) への追加。
- 複数文字編集やシンタックスハイライト付きのフルスクリーン TUI（Terminal User Interface、端末画面インターフェース）。

## 不変条件

- I1: `--import-root` 配下に配置されたモジュールを `import` した REPL セッションは、そのモジュールの公開関数と型を検査および評価でき、ループ参照や不在モジュールには対応するモジュール解決診断を返す。
- I2: REPL で型シグネチャ行の後に続けて等式行を入力して空行または EOF で確定した関数はセッションへ正常登録され、単一行の純粋式はパイプ入力時に値だけを標準出力へ 1 行出力する。
- I3: `complete_repl_input` は入力接頭辞に一致するセッション定義、取り込みシンボル、標準ライブラリ名、およびメタコマンドを決定論的なソート順かつ重複なしで返し、無許可エフェクト呼出は `--allow-effect` 指定時を除き `E04001` を返してセッションを継続する。
- I4: `RuntimeHostHandler::perform` は `Console.readLine` で入力 1 行を、`Exit.exitWith` で指定終了コードの構造化終了結果をそれぞれ返し、未実装エラー `"unsupported host effect"` を返さない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `--import-root` 付き REPL で `import helper` 後に `helper.double 21` | `42` を返し、存在しないモジュールはエラー後セッション継続する | I1 |
| 1 行目 `f :: Int -> Int`、2 行目 `f x = x + 1`、空行、次に `f 9` | 1 行目で失敗せず登録され、`10` を返す | I2 |
| `decls` 登録後に `complete_repl_input` および未許可 `Console.print` と `--allow-effect Console` | 定義済みシンボル候補が昇順で返り、未許可時は `E04001`、許可時は出力される | I3 |
| 注入入力 `"hello\n"` への `Console.readLine ()` と `Exit.exitWith 42` | `"hello"` と終了コード `42` の構造化結果が返る | I4 |

## 受けいれ条件

- A1: `ReplSession` での `--import-root` 解決、シグネチャ付き複数行宣言確定、`:type` と `:reset` コマンド、および `--allow-effect` 境界の単体および結合テストが通過する。
- A2: `complete_repl_input` の決定論的補完テスト、端末プロンプトおよびパイプ出力分離テストが通過する。
- A3: `RuntimeHostHandler` での `Console.readLine` および `Exit.exitWith` テストと `cargo test --locked --all-targets` および `cargo clippy --all-targets -- -D warnings` が通過する。

## テスト設計

- 単体テストおよび結合テストを以下の命名で実装する。
  - `ADR 0022 I1: replのimport_root解決とモジュールエラー後のセッション継続が動作する`
  - `ADR 0022 I2: replのシグネチャ付き複数行宣言が空行確定できパイプ単一行出力も保つ`
  - `ADR 0022 I3: replのTab補完候補決定性とallow_effect境界およびE04001回復が動作する`
  - `ADR 0022 I4: RuntimeHostHandlerがConsole_readLineとExit_exitWithを構造化実行する`
  - `ADR 0022 A1: CLIのreplオプション解析とメタコマンド結合テストが通過する`
  - `ADR 0022 A2: TTY補完ループ抽象とSTDIO分離テストが通過する`
  - `ADR 0022 A3: 全標準ホストエフェクト網羅検査とclippyおよび全テストが通過する`

## トレードオフ

- `Exit.exitWith` をプロセスの `std::process::exit` 直呼びにせず構造化終了結果として伝播させる設計は、ランタイム側の戻り経路で 1 段階の特別扱いを要するが、`emet test` や `emet repl` 内で安全にテストおよびハンドリングできる。
- 補完ロジックを端末生キー処理から独立した純粋関数 `complete_repl_input` として切り出すことで、TTY 制御に依存せず自動テストで補完品質を完全に検証できる。

## 参考文献

- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [ADR 0007: Haskell 準拠の標準ライブラリと libc および OpenSSL 非依存のランタイム基盤](0007-standard-library-and-independent-runtime.md)
- [cli-specification-proposal.md](../research/cli-specification-proposal.md)
- [specifications.md](../specifications.md)
