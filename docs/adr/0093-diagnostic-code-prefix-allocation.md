# ADR 0093: explain 診断コードの先頭 2 桁カテゴリ割当を確定する

Status: accepted-pending

## 文脈

`emet` の診断コード体系は [ADR 0005](0005-diagnostic-principles-and-explain.md) によって `E` と 5 桁の数字（`^E[0-9]{5}$`）の書式が定められ、`emet explain` が実装された。
しかし、先頭 2 桁のカテゴリ番号割当は言語と検査系の仕様が固まった段階で決定する方針として [docs/roadmap.md](../roadmap.md#L42) の未決事項に残されていた。
現在では構文解析、型検査、モジュール解決、エフェクト、評価器、リンタ、テストランナー、および `mcore-ir` の診断コード群が [src/explain.rs](../../src/explain.rs#L202-L819) に出揃っているため、正式な先頭 2 桁カテゴリ表と検証規則を確定し、今後の無秩序な発番と衝突を防ぐ必要がある。

## 調査した事項

[src/diagnostic.rs](../../src/diagnostic.rs#L38-L98) と [src/explain.rs](../../src/explain.rs#L202-L819) を調査し、現行コードベースで定義および登録されている診断コードをすべて確認した。
[src/diagnostic.rs](../../src/diagnostic.rs#L75-L76) の `DiagnosticCode::as_str` には内部フォールバック値 `"E00000"` が存在するが、実際の診断送出には使われていない。

[src/explain.rs](../../src/explain.rs#L202-L819) の `BUILTIN_ENTRIES` には、次の 7 つの先頭 2 桁帯域に合計 88 件の診断コードが登録されている。

- `01`（`E01001` から `E01015` の 15 件）：ソース文字コードおよび改行規則、字句およびリテラル、構文、CST、パーサバックエンド（`peg-hs` JSON と CBOR）、ならびにプラグマ禁止。
- `02`（`E02101` から `E02123` の 23 件）：型不一致、未束縛識別子、パターン網羅性、定義重複、カインド、精製型、型クラス、`forall` 検査、および `Row` カインド。
- `03`（`E03001` から `E03012` の 12 件）：循環インポート、可視性違反、`emet.toml` マニフェスト、モジュール解決、および `import` 衝突。
- `04`（`E04001` から `E04010` の 10 件と `E04100` から `E04108` の 9 件）：Algebraic Effect の静的検査、ホストエフェクト保護、`allowed_effects` 方針、ならびに評価器と実行時の上限および失敗。
- `07`（`E07100` から `E07103` の 4 件）：到達不能パターン分岐、未使用 `import`、未使用パターン変数、および未使用プライベート宣言のリンタ診断。
- `08`（`E08001` から `E08006` の 6 件）：テスト失敗、依存グラフ循環、ゴールデン比較、`doctest`、`test-timings.bin` 破損、およびテストランナー引数誤り。
- `09`（`E09001` から `E09009` の 9 件）：`mcore-ir` 降下、バイナリヘッダとペイロード検証、深さおよび構造検証、ならびに `--target` と `--emit` の整合。

一方で、`05` と `06` は `tett23/golem` で能力要求（`requires`）および `.gm` 宣言に使われていた帯域であり、現行の `emet` では一切使用されていない。
また、`10` 以降の先頭 2 桁帯域も未登録である。
さらに、[src/explain.rs](../../src/explain.rs#L54-L91) の `DiagnosticRegistry::from_entries` はコード重複、原因重複、空フィールドを検査しているが、先頭 2 桁が有効な割当カテゴリに属するかは検査していない。

## 実装すること

### 1. 先頭 2 桁カテゴリ割当表の確定

`E` と 5 桁の数字からなる診断コード `E<CC><NNN>` について、先頭 2 桁 `<CC>` の割当を次の表のとおり確定する。

| 先頭 2 桁 | 状態 | 対象領域 | 現行コード例 |
| --- | --- | --- | --- |
| `00` | 予約（登録禁止） | 内部フォールバック用プレースホルダ専用（`BUILTIN_ENTRIES` 登録不可） | `E00000` |
| `01` | 割当済み | 字句、構文、CST、パーサバックエンド、プラグマ禁止 | `E01001` から `E01015` |
| `02` | 割当済み | スコープ、型検査、パターン、カインド、精製型、QTT、型クラス | `E02101` から `E02123` |
| `03` | 割当済み | モジュール依存、`emet.toml`、可視性、`import` 解決 | `E03001` から `E03012` |
| `04` | 割当済み | Algebraic Effect、評価器、実行時制限、ホストエフェクト方針 | `E04001` から `E04108` |
| `05` | 予約（未使用） | 歴史的 Golem 能力要求帯域として欠番予約 | なし |
| `06` | 予約（未使用） | 歴史的 Golem `.gm` 宣言帯域として欠番予約 | なし |
| `07` | 割当済み | 静的解析およびリンタ診断 | `E07100` から `E07103` |
| `08` | 割当済み | 統合テストライブラリおよび `emet test` ランナー | `E08001` から `E08006` |
| `09` | 割当済み | `mcore-ir`、ターゲットと `--emit` 整合、リンカ、将来 FFI | `E09001` から `E09009` |
| `10` から `99` | 予約（将来拡張） | 将来独立カテゴリ追加用の予約帯域 | なし |

新規診断コードを `BUILTIN_ENTRIES` へ追加するときは、上表の割当済みカテゴリのいずれかから重複しない番号を採番する。
`05`、`06`、または `10` から `99` の帯域を使う場合は、本 ADR を更新または置換する新しい ADR でカテゴリを定義する。

### 2. `src/explain.rs` でのプレフィックス検証とテスト強化

[src/explain.rs](../../src/explain.rs) に先頭 2 桁の割当検査ヘルパー（例：`is_allocated_category_prefix`）を追加し、`DiagnosticRegistry::from_entries` が未割当および予約帯域（`00`、`05`、`06`、`10` から `99`）のコードを含む入力を `Err(RegistryError)` で拒否するようにする。
あわせて、`src/explain.rs` 内の単体テスト（および必要に応じた結合テスト）で、`DiagnosticRegistry::builtin()` の全エントリが割当済みプレフィックスのみを含み、コードと原因が一意でコード順に整列していること、ならびに予約帯域と重複コードが `from_entries` で拒否されることを検証する。

### 3. ロードマップと仕様書の更新

実装時に [docs/roadmap.md](../roadmap.md#L42) の未決事項から「`explain` 診断コードの先頭 2 桁割当」を削除し、確定したカテゴリ表を [docs/specifications.md](../specifications.md) へ反映する。

## 実装しないこと

- 既存の診断コード番号（`E01001` から `E09009`）の付け直し（互換性と既存ドキュメント参照を保つため番号を維持する）。
- `05` と `06` 帯域への新規コード割り当て。
- `src/typesys.rs` における既存のトップレベル QTT 診断コード重複（`E02117` と `E02118` の衝突、[src/typesys.rs](../../src/typesys.rs#L14759), [L15077-L15103](../../src/typesys.rs#L15077-L15103)）の解消そのもの（[ADR 0092](0092-higher-order-qtt-function-multiplicities.md) でも既存箇所の移行は対象外とし、別のクリーンアップ対応で扱う）。

## 不変条件

- I1: `DiagnosticRegistry::builtin()` に含まれるすべての診断コードは割当済みプレフィックス（`01`, `02`, `03`, `04`, `07`, `08`, `09`）のいずれかに属し、予約帯域（`00`, `05`, `06`, `10`..`99`）のコードを含むカタログは `DiagnosticRegistry::from_entries` で拒否される。
- I2: `DiagnosticRegistry::builtin()` に含まれるすべてのエントリは診断コードおよび原因文字列が互いに重複せず、昇順のコード順で格納される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `DiagnosticRegistry::builtin()` の全エントリ（提出時点 88 件） | すべて `01`, `02`, `03`, `04`, `07`, `08`, `09` に属しコードと原因の重複がない | I1, I2 |
| `E00001`、`E05001`、`E06001`、`E10001` を含む `from_entries` 呼び出し | 未割当プレフィックスとして `Err(RegistryError)` を返す | I1 |
| `E01001` と `E09009` の境界帯域コードを含む `from_entries` 呼び出し | プレフィックス検査を通過しコード順で返される | I1, I2 |
| 同一コードまたは同一原因を持つ 2 エントリの `from_entries` 呼び出し | 重複エラーとして `Err(RegistryError)` を返す | I2 |

## 受けいれ条件

- A1: [src/explain.rs](../../src/explain.rs) のプレフィックス検証と単体テストが追加され、`DiagnosticRegistry::builtin()` を含む全テストが通過し、[docs/roadmap.md](../roadmap.md) と [docs/specifications.md](../specifications.md) が更新される。

## テスト設計

- [src/explain.rs](../../src/explain.rs) の `#[cfg(test)] mod tests`（および必要に応じて `tests/adr0093.rs`）に次のテストを追加する。
  - `adr0093_i1_builtin_and_from_entries_enforce_allocated_prefixes`: `DiagnosticRegistry::builtin()` の全コードが `01|02|03|04|07|08|09` に属すること、および `00`、`05`、`06`、`10`、`99` プレフィックスが `from_entries` で拒否されることを検証する。
  - `adr0093_i2_builtin_entries_unique_and_sorted`: `BUILTIN_ENTRIES` のコード一意性、原因一意性、および昇順整列を検証する。
  - `adr0093_a1_roadmap_and_spec_updated`: 仕様書と一致するプレフィックス一覧および `explain` 出力の回帰を検証する。

## トレードオフ

- `05` と `06` を Golem 互換の欠番予約帯域として残すことで利用可能な 2 桁帯域は 2 つ減るが、Golem の過去資料や既存 ADR を読む開発者が `E05xxx` や `E06xxx` を別機能と混同する誤解を防げる。
- `DiagnosticRegistry::from_entries` の段階で予約帯域を弾く仕様にすると、将来の新帯域追加時にコード側の許可リスト更新も併せて必要になる一方、無届けのカテゴリ新設をコンパイル後テストで即座に検出できる。

## 参考文献

- [ADR 0005](0005-diagnostic-principles-and-explain.md)
- [emet CLI 仕様の提案](../research/cli-specification-proposal.md)
- [emet のロードマップ](../roadmap.md#L42)
- [src/explain.rs](../../src/explain.rs#L202-L819)
- [src/diagnostic.rs](../../src/diagnostic.rs#L38-L98)
