# ADR 0016: バイナリ形式 `mcore-ir` の生成、`--emit mcore-ir`、および形式検証

Status: superseded [{"part":"実装すること","by":["docs/adr/0017-full-language-mcore-ir-lowering-and-package-build.md","docs/adr/0025-mimoid-library-backend-and-mcor-v2.md","docs/adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md"],"kind":"supplement","note":"代数的エフェクト、型クラス、部分適用クロージャ、パッケージ統合、MCOR v2（HostOpaque・FrontendHostEffect・BigIntLit）、mimoid クレート直接統合、および MCOR v2 拡張フラグ 0x001F とタグ 25..=29 ならびに PrimOp 14..=58 を追加"}]

## 文脈

[ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) は、木構造評価器から段階的に `mCore`、`mSSA`、WebAssembly、および外部 `--emetc` コンパイル経路へ移行する方針を定めた。
一方、最適化コンパイラバックエンド側の `tett23/mimoid`（`tett23/mimoid ADR 0011` および `tett23/mimoid ADR 0016`）は、旧来の JSON 形式を廃止し、マジック `b"MCOR"`（`schema_version = 1`、`flags = 0`）で始まる決定論的バイナリ表現 `mcore-ir v1` を言語非依存の入力契約として採用している。
現行の [src/compiler/mod.rs](../../src/compiler/mod.rs) には `--dump-mcore` によるテキスト表示のみがあり、`mimoid compile --input-format mcore-ir` 等へ直接渡せる `mcore-ir` バイナリ生成経路が存在しない。
そのため、[Cargo.toml](../../Cargo.toml) の外部クレート依存ゼロの方針を保ったまま、純粋 Rust による `mcore-ir v1`（`MCOR`）生成、検証、CLI 出力、および Lean 4 による符号化形式検証を定める（採択時に [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) への補足関係を記録する）。

## 調査した事項

- [src/compiler/mod.rs](../../src/compiler/mod.rs)（24〜145 行、201〜420 行）には `--target <TRIPLE>` と `--dump-mcore` と `--emetc <PATH>` があるものの、出力中間表現を切り替える `--emit` オプションおよび `.mcore` バイナリ書き出し経路が存在しない。
- [src/compiler/mcore.rs](../../src/compiler/mcore.rs)（17〜365 行）の `CoreProgram` は `CoreExpr`（`Lit`、`MakeTuple`、`MakeList`、`FieldGet`、`MatchFail` を含む）と 15 種の `PrimOp`（`Pow`、`Concat`、`Cons` を含む）および `CtorMeta` で構成されている。
- これに対し `tett23/mimoid` の `src/frontend_ir.rs`（`tett23/mimoid ADR 0016`）が受理する `mcore-ir v1` は、`FrontendCoreModule` と 23 種の `FrontendExpr`（タグ `0..=22`）、14 種の `PrimOp`（タグ `0..=13`：`Append` と `StrEq` を含み、`Pow`、`Concat`、`Cons` は組み込みまたはコンストラクタ表現）、および 64 ビット符号付き整数 `IntLit`（ZigZag 変換後 unsigned LEB128）を採用している。
- `MCOR` v1 のワイヤー形式は 8 バイト固定ヘッダ（`b"MCOR"`、`version: u16` LE `1`、`flags: u16` LE `0`）、重複排除済み UTF-8 文字列テーブル、モジュール宣言、および式ネスト深度上限 `MCORE_MAX_EXPR_DEPTH = 4096` の下での反復前置走査符号化で構成されており、外部シリアライズクレートなしに再実装可能であることを確認した。

## 実装すること

1. **純粋 Rust `mcore-ir v1`（`MCOR`）モデルとエンコーダおよびデコーダ（`src/compiler/mcore_ir.rs`）**：
   - `MCORE_BIN_MAGIC = b"MCOR"`、`MCORE_IR_SCHEMA_VERSION = 1`、`MCORE_BIN_FLAGS = 0`、`MCORE_MAX_EXPR_DEPTH = 4096`、ならびに `FrontendValType`（`0..=3`）、`BuiltinKind`（`0..=1`）、`Purity`（`0..=3`）、`CycleMode`（`0..=1`）、`HandlerKind`（`0..=2`）、`FrontendPrimOp`（`0..=13`）、`ConstraintPred`（`0..=2`）、`FrontendCtor`、`FrontendBuiltin`、`FrontendFunc`、`FrontendAlt`、`FrontendHandler`、`FrontendExpr`（タグ `0..=22`）、および `FrontendCoreModule`（`source_lang: Some("emet")`）を定義する。
   - `FrontendCoreModule::to_binary_bytes`、`FrontendCoreModule::from_binary_bytes`、`FrontendCoreModule::validate`、および `validate_expr_depth` を外部クレートなしで実装し、文字列テーブル重複排除と反復エンコードおよび反復デコード（深さ `4096` 超過防止）を保証する。
   - 不正マジック、未対応バージョンやフラグ、不正 UTF-8、範囲外文字列索引、未知タグ、途中切れ EOF、余剰末尾バイト、または深度超過に対してパニックせず [src/explain.rs](../../src/explain.rs) 登録済みの診断コード付き構造化エラーを返す。
2. **`CoreProgram` から `FrontendCoreModule` への降下写像（`lower_core_to_mcore_ir`）**：
   - `CoreProgram` を `FrontendCoreModule` へ決定論的に変換し、`compile_source_to_mcore_ir` および `emit_mcore_ir_from_module` を公開する（`--no-opt` 指定有無の双方に対応）。
   - `MakeTuple` と `MakeList`（対応する `Tuple`、`ListNil`、`ListCons` パターンを含む）は正規コンストラクタ（`__TupleN`、`Nil`、`Cons`）の `FrontendCtor` 宣言と `MakeCon` および `Case` へ低下させ、`FieldGet` は対象レコードコンストラクタの `Case` 分解へ写像し、`MatchFail` は `BuiltinCall("__match_fail", [])` へ写像する。
   - `Concat` は `Str`/`List` 文脈に応じて `FrontendPrimOp::Append` 等へ、`Pow` と `Cons` は対応するコンストラクタまたは `BuiltinCall` へ写像し、`Assume` の単純比較述語は `ConstraintPred`（`GtZero`、`GeZero`、`NeZero`）または動的検証分岐へ写像する。
   - `i64::MIN..=i64::MAX` を超える `Int`/`Nat` リテラルおよび `Rat` リテラルなど `mcore-ir v1` 契約の表現外要素は、暗黙に丸めたり切り捨てたりせず [src/explain.rs](../../src/explain.rs) 登録の専用診断コードで明確に拒否する。
3. **`emet build` CLI の `--emit mcore-ir` 統合（[src/compiler/mod.rs](../../src/compiler/mod.rs)）**：
   - `BuildConfig` と CLI 引数に `--emit <auto|wasm|mcore-ir>`（既定 `auto`）を追加する。
   - `--emit mcore-ir` 指定時は入力 Emet ファイルを型検査と `mCore` 降下後に `MCOR` v1 バイナリへ変換し、`-o` 省略時は拡張子 `.mcore` のファイルへ書き出し、`-o -` 指定時は `MCOR` バイナリのみを標準出力へ直接出力する。
   - `--dump-mcore`、`--dump-mssa`、および `--stats` 指定時の標準エラー出力分離、ならびに終了コード規約（成功 `0`、降下や表現外を含むコンパイルおよび型エラー `1`、CLI 引数およびファイル解決エラー `2`）を [ADR 0005](0005-diagnostic-principles-and-explain.md) と [ADR 0006](0006-evaluator-to-compiler-transition-cli-and-verification.md) に従って維持する。
4. **Lean 4 によるワイヤー符号化と深度境界の形式検証（`formal/McoreIr.lean`）**：
   - `formal/McoreIr.lean`（Lean 4 v4.7.0、`sorry`/`admit` ゼロ）を追加し、ZigZag 符号化の往復単射定理（`zigzagDecode (zigzagEncode n) = n`）、unsigned LEB128 符号化および復号の有界往復定理、ならびに式深さ上限 `4096` 下のデコーダ有限停止性定理を証明する。

## 実装しないこと

- 廃止済みの旧 `mcore-ir` JSON テキスト形式の生成と読込。
- [Cargo.toml](../../Cargo.toml) への `mimoid`、`serde`、`bincode` 等外部依存クレートの追加。
- 多倍長有理数 `ExactRat` の独自ワイヤー拡張（将来の `schema_version >= 2` ADR で扱う）。

## 不変条件

- I1: 任意の妥当かつ表現範囲内の Emet モジュールに対し、`compile_source_to_mcore_ir` が生成するバイト列は先頭 8 バイト `[b'M', b'C', b'O', b'R', 1, 0, 0, 0]` で始まり、`from_binary_bytes` による往復復号が元の `FrontendCoreModule` と構造的に一致し、文字列テーブル内で同一文字列が重複しない。
- I2: `i64` 範囲外リテラルや `Rat` 等表現外入力、不正ヘッダ、途中切れ EOF、未消費末尾バイト、範囲外文字列索引、または式ネスト深度 `4097` 以上に対し、エンコーダと降下器とデコーダはパニックせず [src/explain.rs](../../src/explain.rs) 登録済みの診断コード付きエラーを返す。
- I3: `emet build <input.emet> --emit mcore-ir` は `-o` 省略時に `.mcore` ファイルを生成し、`-o -` 指定時に `MCOR` バイナリのみを標準出力へ出力して診断と `--stats` を標準エラー出力へ分離し、終了コード `0`、`1`、`2` を守る。
- I4: ZigZag 往復、有界 unsigned LEB128 往復、および式深さ `4096` 上限停止性の定理が `lean formal/McoreIr.lean` により `sorry` なしで証明され、`tett23/mimoid` バイナリが利用可能な環境では `--input-format mcore-ir` 入力の互換性まで検証可能である。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空関数集合、`Int`/`Bool`/`String`/`ADT`/`Tuple`/`List`/`where` サンクを含む Emet ソース | `MCOR` ヘッダで始まり、重複文字列なしのバイナリを生成し往復復号が一致する | I1 |
| `i64::MIN` と `i64::MAX` 境界リテラル、および `i64::MAX + 1` と `Rat` リテラル | 範囲内は往復一致し、範囲外と `Rat` は丸めず登録診断コードで失敗する | I1, I2 |
| 式深さちょうど `4096` の式木と深さ `4097` の式木 | `4096` は符号化と復号に成功し、`4097` は深度超過エラーを返す | I2, I4 |
| 不正マジック、`version = 2`、末尾 1 バイト欠損、余剰 1 バイト、範囲外 `str_id` | いずれもパニックせず構造化エラーを返す | I2 |
| `emet build a.emet --emit mcore-ir` および `-o - --stats`、不正 `--emit foo` | 前者は `a.mcore` と標準出力純バイナリを出し、後者は終了コード 2 を返す | I3 |
| `formal/McoreIr.lean` の型検査 | `lean formal/McoreIr.lean` が `sorry` なしで終了コード 0 で通る | I4 |

## 受けいれ条件

- A1: `src/compiler/mcore_ir.rs` の `MCOR` v1 エンコーダとデコーダ、および `CoreProgram` からの降下写像が実装され、全 23 種 `FrontendExpr` 往復と境界エラーと新規診断コードの `explain` 1 対 1 整合テストが通る。
- A2: `emet build --emit mcore-ir`（ファイル出力、`-o -` 標準出力出力、`--no-opt`、エラー時終了コード 1 と 2、出力先分離）の結合テストが通り、外部依存ゼロと既存全テストが維持される。
- A3: `lean formal/McoreIr.lean` が `sorry` なしで通り、[formal-verification-models.md](../research/formal-verification-models.md) に追跡表が記載され、かつ手元に `mimoid` がある環境向けの相互接続テスト契約も定義される。

## テスト設計

- 単体テスト、結合テスト、および形式検証チェックを以下の命名で実装する。
  - `ADR 0016 I1: 生成MCORバイナリと往復復号と文字列テーブル重複排除が一致する`
  - `ADR 0016 I2: 表現外リテラルと不正ヘッダと深度4097を登録診断コード付きエラーで拒否する`
  - `ADR 0016 I3: emet_buildのemit_mcore_irファイル出力と標準出力分離と終了コードを守る`
  - `ADR 0016 I4: Lean4のMcoreIrモデルでZigZagとLEB128と深度境界をsorryなしで検証する`
  - `ADR 0016 A1: 全23種FrontendExpr符号化とexplainコード1対1整合が通る`
  - `ADR 0016 A2: Emetソースのmcore_ir出力CLI結合と無依存検査が通る`
  - `ADR 0016 A3: 形式検証モデル対応表更新とmimoid互換ワイヤ検証が通る`

## トレードオフ

- `tett23/mimoid` を依存クレートとして取り込む代わりに `MCOR` v1 エンコーダおよびデコーダを再実装するためバイナリ形式の同期コストが生じるが、[Cargo.toml](../../Cargo.toml) の外部クレート依存ゼロ契約を維持したまま自己完結で `mcore-ir` を生成できる。
- `mcore-ir v1` が 64 ビット `IntLit` のみをサポートする段階では多倍長整数超過と `Rat` を明示エラーとする制約が残るが、無言の桁落ちを完全に防ぎつつ将来の v2 拡張へ明確に備えられる。

## 参考文献

- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](0005-diagnostic-principles-and-explain.md)
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](0006-evaluator-to-compiler-transition-cli-and-verification.md)
- [mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)
- [formal-verification-models.md](../research/formal-verification-models.md)
