# ADR 0095: エントリ閉包指定と純粋 Wasm コンパイル制約検査を C FFI に追加する

Status: accepted

## 文脈

`tett23/golem` の `root ADR 0557`（`docs/adr/0557-compile-emet-to-wasm-plugins.md`）は、Emet で書かれた公開関数を `golem emet compile FILE --output FILE.wasm` によって決定的な Wasm プラグインへコンパイルする計画を定めている。
同 ADR は、解析、型検査、評価、およびコード生成に `tett23/emet` を用い、Golem 固有のプラグイン ABI（`golem_abi_version`、`golem_alloc`、`golem_dealloc`、`golem_describe`、`golem_invoke`）は Golem 側の ABI 要件として接続する。

一方、[ADR 0001](0001-language-core-syntax-and-evaluation.md) により `emet` の言語核およびコンパイラには Golem 固有の型（`Inlines` 等）やプラグイン ABI 仕様を直接組み込まない。
そこで本 ADR は、Golem 固有の語彙を持ち込まずに `golem root ADR 0557` の要件を満たすため、`EmbedCompileOptions` および `emet_compile_cbor` へエントリ関数閉包の絞り込み、純粋・非再帰・非遅延・非ホストインポートの静的制約検査、ならびにインポート無し `wasm32-unknown-unknown` 出力の保証を追加する仕様を定める。

## 調査した事項

[include/emet.h](../../include/emet.h#L87-L94)、[src/ffi.rs](../../src/ffi.rs#L603-L669)、および [src/embed.rs](../../src/embed.rs#L178-L212) を調査し、現行の C FFI コンパイル経路の実装を確認した。

- `emet_compile_cbor`（[src/ffi.rs](../../src/ffi.rs#L603-L669)）は CBOR 要求を `parse_compile_options`（[src/ffi.rs](../../src/ffi.rs#L2084-L2160)）で `EmbedCompileOptions` へ変換し、`prog.inner.compile(&opts)`（[src/embed.rs](../../src/embed.rs#L871-L940)）を呼び出して成果物バイト列と `abi` マニフェストを返している。
- `TargetTriple::parse`（[src/compiler/mod.rs](../../src/compiler/mod.rs#L133-L144)）は `"wasm32-unknown-unknown"`（短縮 `"wasm32"`）を受理するが、`parse_compile_options` の `emit` 文字列解析（[src/ffi.rs](../../src/ffi.rs#L2089-L2098)）は `"auto"`、`"exe"`、`"obj"`、`"staticlib"`、`"sharedlib"` のみを受け付け、`"wasm"` を受理しない。
- `EmbedProgram::compile`（[src/embed.rs](../../src/embed.rs#L871-L940)）はプロジェクト内の全公開関数をそのまま `mCore` へ降下しており、特定の公開関数 1 件（または指定集合）から到達可能な定義だけを抽出する手段を持たない。
- また、到達可能閉包に対してエフェクト使用、ホストモジュール呼び出し、再帰（直接・相互）、および `lazy` 評価をコンパイル制約として拒否し、違反した宣言の `Span` 付き `Diagnostic` を返す仕組みは未実装である。

## 実装すること

### 1. エントリ関数閉包の抽出（`entry_exports`）

`EmbedCompileOptions`（[src/embed.rs](../../src/embed.rs#L202-L212)）に `pub entry_exports: Option<Vec<String>>` を追加し、`parse_compile_options`（[src/ffi.rs](../../src/ffi.rs#L2084-L2160)）で CBOR の `"entry_exports"`（文字列配列または `null`）および `"emit": "wasm"`（`EmbedEmitKind::Auto` 相当）を受理する。

`entry_exports` が `Some(names)` の場合は以下を行う。

- `names` が空配列のとき、または指定された公開関数名がエントリモジュールに存在しないときは、`Diagnostic`（コード `E09010`）を返して失敗する。
- `lower_parsed_modules_with_res` の後、`names` に含まれる公開関数群をルートとして `mCore` の呼び出しグラフをたどり、到達可能な関数とデータ型コンストラクタだけを保持して到達不能な定義を除去する。

### 2. 到達可能閉包に対する汎用静的制約検査（`compile_constraints`）

`EmbedCompileOptions` に汎用制約構造体 `CompileConstraints`（`forbid_effects: bool`、`forbid_host_imports: bool`、`forbid_recursion: bool`、`forbid_lazy: bool`）を追加し、`parse_compile_options` で `"constraints"` オブジェクトを受理する（既定値はすべて `false`）。

`entry_exports` で絞られた（または全公開関数の）到達可能閉包に対して有効化された制約を検査し、違反が見つかった場合は違反した宣言のソース位置（`Span`）を持つ `Diagnostic` を返してコンパイルを中断する。

- `forbid_host_imports`: ホストモジュール由来の外部関数・エフェクト操作への到達を拒否する（`E09011`）。
- `forbid_effects`: 純粋でないエフェクト操作（`perform` / `handle` および非純粋関数）への到達を拒否する（`E09012`）。
- `forbid_recursion`: 到達可能閉包内の直接再帰および相互再帰を拒否する（`E09013`）。
- `forbid_lazy`: 到達可能閉包内の `lazy` 式およびサンク生成を拒否する（`E09014`）。

新規コード `E09010` から `E09014` は [ADR 0093](0093-diagnostic-code-prefix-allocation.md) で割当済みの `09` 帯域へ採番し、`src/explain.rs` の `BUILTIN_ENTRIES` へ昇順登録する。

### 3. インポート無し純粋 Wasm 出力と決定的バイト列の保証

`target = "wasm32-unknown-unknown"` かつ `forbid_host_imports = true`、`forbid_effects = true` でコンパイルが成功したとき、生成された Wasm バイナリが以下を満たすことを保証する。

- Wasm モジュールの `import` セクションが存在しない（インポート数 `0`）こと。
- 公開関数および線形メモリ（`memory`）と確保・解放用エントリがエクスポートされ、`abi` マニフェストと一致すること。
- 同一の入力ソース集合と `EmbedCompileOptions` に対して `emet_compile_cbor` を 2 回呼び出した結果の `artifact` バイト列が完全に一致すること。

## 実装しないこと

- Golem プラグイン ABI 関数（`golem_abi_version`、`golem_alloc`、`golem_dealloc`、`golem_describe`、`golem_invoke`）および Golem 意味論 IR CDDL エンコーダの本リポジトリ内実装（Golem 側が `emet_ide_query_cbor` と `emet_compile_cbor` の成果物を接続して担う）。
- `Inlines` や `Block` など Golem 固有型の言語核への組み込み。
- ブロックコマンド、フィルタ、および WASI 取り込みを伴う Wasm プラグイン向けの制約緩和。

## 型とデータ構造

[src/embed.rs](../../src/embed.rs#L202-L212) の `EmbedCompileOptions` を次のように拡張する。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompileConstraints {
    pub forbid_effects: bool,
    pub forbid_host_imports: bool,
    pub forbid_recursion: bool,
    pub forbid_lazy: bool,
}

pub struct EmbedCompileOptions {
    // 既存フィールド ...
    pub entry_exports: Option<Vec<String>>,
    pub constraints: CompileConstraints,
}
```

## 不変条件

- I1: `target = "wasm32-unknown-unknown"` かつ `forbid_host_imports = true`、`forbid_effects = true` でコンパイルされた Wasm バイナリは `import` を 0 個含み、同一入力の 2 回のコンパイルでバイト列が一致する。
- I2: `entry_exports` に指定した公開関数から到達可能な範囲に禁止された制約（エフェクト、ホスト呼び出し、再帰、`lazy`）が含まれる場合、`emet_compile_cbor` は終了コード `1` と宣言位置付きの対応診断コード（`E09011`〜`E09014`）を返し、出力成果物を空（`len == 0`）のままにする。
- I3: `entry_exports` に指定した公開関数から到達不能な別宣言に未許可要素があっても、`entry_exports` に含まれない限り閉包抽出によりコンパイルを成功させる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 純粋・非再帰な `String -> String` 公開関数 1 件を `entry_exports` 指定で 2 回コンパイル | 0 imports の Wasm を返し、2 回のバイト列が一致する | I1 |
| 到達可能閉包内で `File` エフェクトやホスト関数を呼ぶ関数を `forbid_effects: true` でコンパイル | 終了コード `1` と宣言位置の `E09012` / `E09011` を返し、成果物は空 | I2 |
| 再帰関数または `lazy` 式を `forbid_recursion: true` / `forbid_lazy: true` でコンパイル | 終了コード `1` と `E09013` / `E09014` を返し、成果物は空 | I2 |
| エントリ関数は純粋だが、同ファイルの到達不能な別関数が再帰やエフェクトを使う | `entry_exports` 抽出により 0 imports の Wasm を生成して成功する | I3 |

## 受けいれ条件

- A1: `tests/adr0095.rs` および `src/explain.rs` を含む全単体・結合テストが通過し、`emet_compile_cbor` 経由で `0 imports`・決定的バイト列・制約診断が検証される。

## テスト設計

- `tests/adr0095.rs` に次の結合テストを追加する。
  - `adr0095_i1_pure_entry_produces_deterministic_zero_import_wasm`: 純粋・非再帰の文字列関数を `emet_compile_cbor`（`target = "wasm32-unknown-unknown"`, `emit = "wasm"`, `entry_exports`, `constraints` 全 `true`）で 2 回コンパイルし、バイト列一致と Wasm パースによる `import` 数 `0` を検証する。
  - `adr0095_i2_constraints_reject_effects_host_recursion_and_lazy`: エフェクト、ホスト呼び出し、直接・相互再帰、および `lazy` をそれぞれ含む入力が終了コード `1`・空成果物・`E09011`〜`E09014`（宣言位置付き）を返すことを検証する。
  - `adr0095_i3_unreachable_declarations_are_pruned_before_check`: 到達不能な補助関数が再帰やエフェクトを使っていても、`entry_exports` 対象の閉包が純粋・非再帰であればコンパイルが成功することを検証する。

## トレードオフ

- Golem プラグイン ABI ラッパ（`golem_abi_version` 等）まで `emet` に持たせれば Golem 側の結合コードはさらに減るが、[ADR 0001](0001-language-core-syntax-and-evaluation.md) の言語中立性を損なう。本 ADR のように閉包抽出と汎用制約検査だけを `emet` に置くことで、他用途の純粋 Wasm プラグイン基盤にもそのまま再利用できる。

## 参考文献

- [ADR 0001: 言語核の構文と評価](0001-language-core-syntax-and-evaluation.md)
- [ADR 0093: explain 診断コードの先頭 2 桁カテゴリ割当を確定する](0093-diagnostic-code-prefix-allocation.md)
- `tett23/golem` `docs/adr/0557-compile-emet-to-wasm-plugins.md`
- `tett23/golem` `docs/golem-plugin/adr/0001-wasm-host-and-abi.md`
