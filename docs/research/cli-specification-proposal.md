# `emet` CLI 仕様の提案

本資料は、Rust で実装するコマンドラインツール `emet` の CLI 仕様案である。
現段階で少なくとも備えるサブコマンドは `build`（`tett23/mimoid` が生成した `emetc` によるビルド）、`test`（マルチスレッドおよび過去ログ最適化付きテスト実行）、`repl`、`lint`、`fmt`、`lsp`、`explain`（診断コード解説）、および `help` であり、操作体系は Rust のツールチェーン（`cargo`、`rustc`、`rustfmt`、`clippy`）の雰囲気にならいつつ、`tett23/golem` および `tett23/mimoid` の既存仕様を踏まえて設計している。
本資料は `docs/research/` に置く仕様案であり、実装に向けた決定は今後の ADR（`docs/adr/`）および `docs/specifications.md` で確定する。

## 基本方針と全体構成

`emet` の操作は、Rust ツールチェーンの `cargo` と同様に単一のバイナリ `emet` とそのサブコマンドで統一する。
人間が端末で読む出力（エラー位置のスパン表示、進捗、要約）と、エディタや CI スクリプトが機械的に読む出力（JSON 形式や標準入出力プロトコル）を明確に分離する。
また、ソースコードからの CST（具象構文木）と AST（抽象構文木）の取得には `peg-hs` を用いる方針とする。
`peg-hs` は現在 rc7 のリリース準備中であり、リリース後は CST、AST、および構文エラーを JSON として取得できるようになるため、`lint`、`fmt`、および `lsp` はこの JSON 出力を直接の入力として利用し、`build` における静的検査や `emetc` 内部のパーサ連携との統合方法についても ADR で整理する見込みである。

```text
emet [GLOBAL OPTIONS] <SUBCOMMAND> [OPTIONS] [ARGS]
```

グローバルオプションは、次の最小セットから始める。

- `-h`, `--help`: コマンドまたは指定したサブコマンドのヘルプを表示し、終了コード 0 で終了する。
- `-V`, `--version`: `emet <version>` の形式でバージョンを 1 行表示し、終了コード 0 で終了する。
- `-q`, `--quiet`: 通常メッセージを抑止し、エラー診断のみを出力する。
- `-v`, `--verbose`: 使用した `emetc` のパスや処理詳細などの補足情報を表示する。

終了コードは、`tett23/golem` および `tett23/mimoid` の慣習に合わせて次の三値に統一する。

| 終了コード | 意味 |
| --- | --- |
| `0` | 成功（`fmt --check` で差分なし、または `test` 全件合格を含む） |
| `1` | コンパイルエラー、型エラー、lint 違反、テスト失敗、`fmt --check` での未整形検出、評価または実行時エラー |
| `2` | CLI 引数やオプションの指定誤り、`explain` の未知または不正なコード指定、必須ファイルや外部ドライバ `emetc` の解決失敗 |

## サブコマンド一覧

現段階で少なくとも実装対象とするサブコマンドは、次の八つである。

| サブコマンド | 役割 | 主な根拠と参考元 |
| --- | --- | --- |
| `emet build` | `emetc` を用いて Emet ソースをターゲット成果物（WebAssembly 等）へビルドする | `tett23/mimoid` `scripts/build-compiler.sh`, `src/main.rs` |
| `emet test` | 標準テストライブラリ、ゴールデンテスト、および `-- >>>` ドキュメントテストを並列実行する | [標準テストライブラリの仕様調査](testing-library-specification.md) |
| `emet repl` | 対話的に Emet の式と宣言を評価する | `tett23/golem` `docs/specifications.md:11531-11566` (`golem repl emet`) |
| `emet lint` | 静的解析を行い、問題のある記述や警告を報告する | `tett23/golem` `docs/specifications.md:12936` (`golem lint`), `Golem.Emet.Lint` |
| `emet fmt` | Emet ソースを損失なく整形し、`--check` で差分検査する | `tett23/golem` `docs/golem-emet/specifications.md:423-444` (`golem fmt`) |
| `emet lsp` | Language Server Protocol サーバーを起動する | `tett23/golem` `docs/golem-emet/specifications.md:446-495` (`golem lsp`) |
| `emet explain` | 診断およびエラーコード一覧または個別コードの詳細解説を表示する | `tett23/golem` `docs/specifications.md:13236-13249`, `tett23/golem ADR 0009` |
| `emet help` | 全体または個別サブコマンドのヘルプを表示する | Rust CLI 規約 |

将来的に Rust ツールチェーンへさらに寄せる場合は、`emet check`（成果物を出さず構文、型、および網羅性検査のみ）、`emet run`（ビルドまたは評価して直接実行）、および `emet new <DIR>`（雛形作成）を追加候補とする。

## 各サブコマンドの仕様案

### `emet build`

`emet build` は、`tett23/mimoid` の未コミット作業ツリー（`scripts/build-compiler.sh`）で生成が試みられているコンパイラドライバ `emetc` を呼び出して Emet ソースをコンパイルする。

```text
emet build <INPUT.emet> [-o <OUTPUT>] [--target <TRIPLE>] [--release | --no-opt] [--no-tail-call] [--wasm-compiler] [--emetc <PATH>] [--dump-mcore] [--dump-mssa] [--stats] [--format human|json]
```

- **入力と出力**: プロジェクト設定ファイル `emet.toml` を導入する方針とし、引数省略時は `emet.toml` からエントリポイントを解決し、単一ファイル指定時は `<INPUT.emet>` を直接入力とする。`-o <OUTPUT>` を省略した場合の既定出力先は、入力ファイルと同じ場所の `<入力ベース名>.<拡張子>`（Wasm ターゲットでは `.wasm`、ネイティブオブジェクトでは `.o`）とするか、`Cargo` にならい `target/<triple>/` 配下に集約するかを ADR で確定する。
- **`emetc` の解決順**: `--emetc <PATH>` オプション、環境変数 `EMETC`、`PATH` 上の `emetc` の順に探索し、見つからない場合は必要な導入手順を示して終了コード `2` で停止する。
- **`emetc` への引き渡し**: `tett23/mimoid` の `emetc` 仕様（`emetc <input.emet> -o <output> [--wasm-compiler] [mimoid flags...]`、PoC スクリプト上は `.wasm` を想定し、`mimoid compile` 自体は `--target` に応じた `.wasm` または `.o` を生成する）に従い、引数を転送する。
  - `--target <TRIPLE>`: `mimoid` が扱う 7 つの第 1 級ターゲット（`wasm32-unknown-unknown`, `wasm32-wasip1`, `wasm32-wasip2`, `aarch64-apple-darwin`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`）を指定する。
  - `--no-opt`: `emetc` に `--no-opt` を渡して最適化を無効化する。`--release` は将来のデバッグビルド分離に備えた予約フラグとし、現段階では最適化有効（既定）を示す。
  - `--no-tail-call`: Wasm 出力時に `return_call` を使わないモードへ切り替える。
  - `--wasm-compiler`: `emetc` 内部のバックエンドとしてネイティブ `mimoid` バイナリの代わりに WASI 版コンパイラバイナリ `mimoid.wasm` を使う。
  - `--dump-mcore`、`--dump-mssa`、`--stats`: 中間表現のダンプおよび最適化統計を標準エラー出力へ出す。

将来的に `mimoid` を Rust のライブラリ依存または内蔵バックエンドとして直接統合する場合は、`emet build` のインターフェースを変えずに内部呼び出しへ切り替えられる設計とする。

### `emet repl`

`emet repl` は、Golem の `golem repl emet`（`tett23/golem` `docs/specifications.md:11531-11566`）を基盤とした対話的評価環境である。

```text
emet repl [--import-root <DIR>]
```

- **端末とパイプの振る舞い**: 標準入力と標準エラー出力がともに端末（TTY）のときのみ対話モードとして振る舞う。
  - 端末モードでは、新しい入力を待つとき `emet> `、複数行の続きを待つとき `....> ` を標準エラー出力に表示し、評価結果の前に `=> ` を付けて出力する。Tab による識別子およびパスの補完（候補一覧も標準エラー出力）と Ctrl-C による入力取消を受け付ける。
  - パイプモード（非端末）ではプロンプトと補完候補を出さず、標準出力に評価結果の値のみを 1 行ずつ書く。
- **複数行判定**: 入力末尾で閉じ括弧や次のトークンを求めている構文未完のときだけ次の行を待ち、式途中の構文エラー、型エラー、および評価エラーは即座に報告して次の入力へ進む。
- **宣言と式**: 式だけでなく最上位宣言（`data`, `type`, シグネチャと等式、`import`）を空行または EOF で確定し、既存の型検査を通過した場合のみセッション環境へ登録する。
- **決定論的制限**: REPL での式評価には既定のステップ上限および非末尾深さ上限を適用し、無限再帰でハングしないようにする。エフェクト要求は対話セッションで許可された範囲（既定は純粋または明示許可されたもの）に制限する。

### `emet lint`

`emet lint` は、`cargo clippy` や `golem lint` に相当する静的解析コマンドである。

```text
emet lint [<PATH>...] [--deny warnings] [--no-notices] [--format human|json]
```

- **検査対象**: 引数を省略した場合はカレントディレクトリ配下の `.emet` ファイルを探索対象とし、ファイルまたはディレクトリを指定した場合は対象を再帰的または直接検査する。
- **検査内容**: `tett23/golem` の lint モジュール `Golem.Emet.Lint`（`E07100` から `E07102`）や未使用の `where` 束縛（`E02109`）、到達不能分岐、未使用インポート等の静的規則を検査する。
- **重大度制御**: 警告と notice は既定では報告のみで終了コード `0` を返し得るが、エラーがある場合は終了コード `1` とする。`--deny warnings`（`cargo clippy -- -D warnings` に相当）を指定した場合は警告でも終了コード `1` とする。

### `emet fmt`

`emet fmt` は、`rustfmt` / `cargo fmt` および `golem fmt` に相当するコードフォーマッタである。

```text
emet fmt [--check] [<PATH>...]
```

- **整形規則**: `tett23/golem` の `docs/golem-emet/specifications.md:423-444` に従い、ロスレス構文木の上でコメントと作者の意図した改行を保持しながら、`SepNl`（項目の区切り）と `Nl`（継続行）の区別に基づいて 2 スペース字下げを行う。エフェクト行内の要求順の整列と行末空白の除去、CRLF から LF への正規化、および BOM の除去を行う。
- **入出力と `--check`**:
  - `<PATH>` に `-` を渡した場合は標準入力を読み、整形結果を標準出力へ書く。
  - ファイルまたはディレクトリを引数に与えた場合（省略時はプロジェクト内の `.emet` 対象）、既定ではファイルを上書き整形する。
  - `--check` を付けた場合はファイルを書き換えず、整形前後で差異があるファイル一覧を報告して差異があれば終了コード `1` で終了する（CI 向け）。
  - 対象ファイルが存在しない、あるいは構文エラーで整形できない場合は、対象ファイルを壊さずに診断を標準エラー出力へ書いて終了コード `1` とする。

### `emet lsp`

`emet lsp` は、`rust-analyzer` や `golem lsp` に相当する Language Server Protocol サーバーを起動する。

```text
emet lsp [--stdio]
```

- **通信方式**: 既定（および `--stdio`）で標準入出力を介した JSON-RPC 2.0 通信を行う。将来ソケット通信等が必要になった場合のみ別フラグを足す。
- **提供機能**: `tett23/golem` のエディタ支援モジュール（`Golem.Emet.Ide`、`Highlight`、`Outline`、`Rename`）で設計されている以下の機能を段階的に提供する。
  - リアルタイム診断（構文、型、網羅性、エフェクト、lint）
  - 構文エラーを含む編集中ファイルに対する `parsedPrefix` 方式（誤りの前の宣言単位までを行頭文字で区切り直して部分解析する復旧手法）
  - セマンティックハイライト、ドキュメントアウトライン、定義ジャンプ（型定義を含む）、参照検索、シンボルリネーム
  - 関数シグネチャ、局所変数、および `where` 束縛の型ホバー
  - 未使用変数削除などのコードアクション

### `emet test`

`emet test` は、標準テストライブラリ（単体テスト、BDD 仕様記述、網羅的および乱数ベースのプロパティテスト、ゴールデン比較テスト）と `-- >>>` 形式のドキュメントテストをマルチスレッドで実行する。
詳細な設計方針は [標準テストライブラリの仕様調査](testing-library-specification.md) にまとめる。

```text
emet test [<PATH>...] [-p|--pattern <PATTERN>] [-j|--jobs <N>] [--seed <SEED>] [--timings-file <PATH>] [--no-history] [--accept] [--no-create] [--list] [--format human|json]
```

- **過去ログによる自動分割と並列実行**：起動時に前回の所要時間ログ（既定案は `.emet/test-timings.json`）を読み込み、推定所要時間の長い単位からワーカースレッド（`-j`、既定は利用可能コア数）へ割り当てる LPT（Longest Processing Time First、最長処理時間優先）方式とワークスティーリングで分割を最適化する。
実行順に関わらず、結果報告はテストツリー定義順で決定論的に出力し、完了時には新しい所要時間ログを更新保存する（`--no-history` で無効化可能）。
- **プロパティとゴールデンの制御**：`--seed` で全プロパティテストのルート乱数シードを固定でき、各テストのシードはルートシードとテスト識別子から導出されるため、スレッド数や分割が変わっても入力生成は不変である。
ゴールデンテストに対しては期待出力を更新する `--accept` と期待ファイル未作成をエラーにする `--no-create` を備える。
- **対象限定と終了コード**：`--list` で実行せず対象テスト一覧を表示し、`-p`（パターン式）で実行対象を絞り込む。
全件合格時は終了コード 0、テスト失敗または未処理エフェクトエラー等の実行時検証失敗は 1、オプションやパターン構文の誤りは 2 で終了する。

### `emet explain`

`emet explain` は、コンパイラ、型検査器、エフェクト検査器、および `lint` が報告する診断コードとエラーコードの解説を出力する。
基本仕様は `tett23/golem` の `explain`（`docs/specifications.md:13236-13249` および `tett23/golem ADR 0009`）を踏襲する。

```text
emet explain [<CODE>...]
```

- **一覧表示**：引数を指定しない場合、登録されているすべての診断コードとタイトルを 1 行につき 1 件ずつ標準出力へ一覧表示し、終了コード 0 で終了する。
- **複数コードの整形と重複排除**：1 つ以上のコードを指定した場合、CLI 引数の指定順で各解説セクションを空行 1 行区切りで標準出力へ出力する。
プレフィックス（`E` 等）の大文字小文字は正規化して比較し、重複した指定は先頭の 1 回だけを残す。
- **未知コードと不正コードの扱い**：存在しないコードや形式不正なコードが含まれる場合、有効なコードの解説をすべて標準出力へ出した後に、未知または不正なコードを 1 行につき 1 件ずつ標準エラー出力へ出力する。
このとき使用法（usage）は表示せず、終了コード 2 で終了する。

### `emet help`

`emet help` は、全体の概要または各サブコマンドの使い方とオプション一覧を標準出力へ表示する。

```text
emet help [<SUBCOMMAND>]
```

`emet` を引数なしで起動した場合（または `emet --help`）も全体ヘルプを表示し、`emet help <subcommand>` は `emet <subcommand> --help` と同一の出力を返す。

## 診断メッセージの書式と出力方針

Rust ツールチェーン（`rustc` と `cargo`）の親しみやすさと、`tett23/golem` の機械可読性および決定性の両立を図る。

- **人間向け出力（`--format human`、標準エラー出力）**: 診断コード（例：`error[E02101]`）、要約メッセージ、ファイルパスと行番号および列番号、該当ソース行のスパン下線、および修正のヒントを表示する。TTY でない場合や `NO_COLOR` 環境変数が設定されている場合は ANSI カラー制御文字を出さない。
- **JSON 出力（`--format json`、標準エラー出力）**: 1 行 1 JSON オブジェクト（JSON Lines）で、コード、重大度、メッセージ、ファイルパス、UTF-8 バイト範囲 `[start, end)`、および補助スパンを出力する。標準出力はサブコマンド本来の生成結果（`fmt` の整形済みコードや `repl` の評価値、`help` 本文）専用とし、診断メッセージは常に標準エラー出力へ分離する。

## 今後 ADR で確定すべき論点

CLI を実装へ移す前に、次の点を ADR で決定する必要がある。

1. **CLI 引数パーサと外部依存方針**: 手書きの軽量引数パーサを採るか（外部クレート依存ゼロの `mimoid` 方針に合わせる）、`lexopt` / `clap` 等を採用するか。
2. **`emet.toml` のスキーマ設計**: 導入が決まったプロジェクト設定ファイル `emet.toml` の必須キー（パッケージ名、バージョン、エントリポイント、ターゲット既定値など）をどう定義するか。
3. **木構造評価器から `emetc` 連携への段階接続**: 初期の木構造評価器先行段階における CLI 実行経路（`repl`, `lint`, `fmt`, `lsp` と `peg-hs` rc7 の AST JSON 入力）から、`emetc` 連携および将来の Rust 内蔵バックエンドへ統合する際の契約をどう定めるか。
4. **診断の JSON スキーマ**: `golem` の診断 JSON スキーマと揃えるか、`rustc --message-format=json` に近い形式にするか。
5. **`emet test` のタイミングログ配置と診断コード体系**: `.emet/test-timings.json` の既定管理方法と、`emet explain` で扱う診断コード（型エラー、エフェクト未処理エラー、`lint` 警告）の番号体系をどう割り当てるか。
