# ADR 0131: mimoid（ネイティブ `__mimoid_is_string` の複数アリーナ所属判定）追従

Status: accepted-pending

## 文脈

[ADR 0128](0128-mimoid-deep-thunk-force-stack-sync.md) により、Emet（`145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`）の内蔵コンパイラは `tett23/mimoid` `c5ebc2cf3b55b995f41cc0879801c078f1d4a6db` に固定されている。
しかし、`tests/adr0128.rs:302-315` では、`x86_64-unknown-linux-gnu` 上のネイティブ実行形式で `main :: String` を返すと、ヒープ確保された文字列が 10 進の整数ポインタとして出力される不具合を回避するため、`checkCase` と `reportCode :: Int`（期待値 `"313131"`）によるビットマスク返却を使っている。

この不具合の根本原因は、上流 `tett23/mimoid` の `as_exe == true` 経路において、`__mimoid_is_string` が単一の `[heap_base, heap_cur)` 範囲しか検査しない点にある。
Linux の `mmap` が 2 個目のアリーナを 1 個目のアリーナより低位アドレスへ確保すると、`heap_cur < heap_base` となり検査区間が空になるため、ヒープ上の全文字列が整数として誤判定される。
逆に、2 個目のアリーナが高位アドレスへ確保された場合も、未割当の隙間アドレスが検査区間へ含まれるため、`SIGSEGV` の危険がある。

この根本原因の修正は、上流提案 `tett23/mimoid ADR 0159`（提案中）で行う。
`tett23/mimoid ADR 0159` は、`as_exe == true` 経路の全アリーナを 32 バイトヘッダ `[prev_arena, arena_bytes, used_end, 0]` で `DATA_OFF_ARENA_HEAD`（オフセット `120`）へ連結し、`__mimoid_is_string` が各 `[arena + 32, end)` を符号なし比較で走査するように変更する（あわせて `__mimoid_reset_heap` も複数アリーナ対応へ整合化する）。
そこで本 ADR は、`tett23/mimoid ADR 0159` がマージされた `main` コミットへの固定 rev 追従と、`tests/adr0128.rs` の回避コード撤去を定める。

## 調査した事項

`tett23/emet`（`145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`）における固定 rev `c5ebc2cf3b55b995f41cc0879801c078f1d4a6db` の記録箇所を確認した結果は次のとおりである。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56`
- `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:123`、`README.ja.md:128`、`docs/specifications.md:431`
- 既存の固定 rev 検証テスト 13 ファイル: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`、`tests/adr0127.rs:12`、`tests/adr0128.rs:9`

あわせて、`tests/adr0128.rs` の回避コードを確認した結果は次のとおりである。

- `tests/adr0128.rs:291-292`: `report :: T.Text` が `T.intercalate "\n" [caseLine 0, caseLine 1, caseLine 20000]` を構築している。
- `tests/adr0128.rs:294-314`: `checkCase` および `reportCode :: Int` を定義し、302 から 305 行目のコメントに `mimoid x86_64.rs:1450-1461` の `__mimoid_is_string` 単一 `[heap_base, heap_cur)` 判定による誤分類回避を明記している。
- `tests/adr0128.rs:315`: `let main_src = "import deep\npub main :: Int\nmain = deep::reportCode\n";` としている。
- `tests/adr0128.rs:325`: `let expected = "313131";` としている（本来の文字列期待値は 308 行目の `"0,0,0,0,0,0\n1,5,4,2,1,1\n20000,100000,80000,59999,20000,20000"`）。

なお、過去の [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) 記録にあった末尾改行の差異（`1770 B` 対 `1769 B`）は、現行 `tett23/mimoid` のネイティブ（`aarch64.rs:4356-4368`、`x86_64.rs:4613-4628,4729-4753`）と Wasm（`entry.rs:132-198`）の双方が単一の `\n` を出力して一致しているため、本 ADR の対象には含めない。
また、`tett23/mimoid ADR 0159` は本 ADR 起案時点で未マージであるため、具体的な固定コミット SHA は本 ADR の採択および実装時に確定させる。

## 実装すること

### 1. `tett23/mimoid ADR 0159` マージ済みコミットへの固定 rev 追従

採択および実装時に、`tett23/mimoid ADR 0159` がマージされた `main` コミット SHA を `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に、`README.md`、`README.ja.md`、`docs/specifications.md`（431 行目の rev 表記および本 ADR へのリンク追記）、ならびに既存の固定 rev 検証テスト 13 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`、`tests/adr0126.rs`、`tests/adr0127.rs`、`tests/adr0128.rs`、および先行してマージ済みの追従テストがあればそれも）を更新する。

### 2. `tests/adr0128.rs` の回避コード撤去と回帰テスト追加

`tests/adr0128.rs:294-314` の `checkCase`、`reportCode :: Int`、および回避コメントを撤去し、`tests/adr0128.rs:315` の `main` を `import std::Data::Text\nimport deep\npub main :: String\nmain = Text.unpack deep::report\n`（または同等の `main :: String` 経路）へ戻し、期待値を `"0,0,0,0,0,0\n1,5,4,2,1,1\n20000,100000,80000,59999,20000,20000"` とする。
あわせて、`tests/adr0131.rs` を追加し、固定 rev の全箇所一致と、`main :: String` を返すネイティブ実行形式が複数アリーナ確保後も文字列を整数ポインタへ誤分類せず Wasm 出力と一致することを検証する。

## 実装しないこと

- `tett23/mimoid ADR 0159` の実装そのもの（`__mimoid_is_string` および `__mimoid_reset_heap` の変更）は上流 `tett23/mimoid` 側で行い、Emet 側にバイナリ書き換えや回避ラッパーは置かない。
- `tests/adr0128.rs` における `main :: Int` ビットマスク回避の存続は行わない。
- `tett23/mimoid ADR 0160` に対応する非末尾 `Force` 連鎖の反復継続スタック追従は、独立に採択および実装できるよう別 ADR で扱う。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md:431`、既存の固定 rev 検証テスト 13 ファイル、および `tests/adr0131.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0159` がマージされた `main` rev）を指す。
- I2: `tests/adr0128.rs` の `adr0128_i2_a2_deep_list_and_text_default_stack` は `checkCase` と `reportCode :: Int` を使わず、`main :: String` で `deep::report` を返したときの出力がネイティブ（`x86_64-unknown-linux-gnu` を含む）と `wasmtime` 既定スタックの双方で `"0,0,0,0,0,0\n1,5,4,2,1,1\n20000,100000,80000,59999,20000,20000"` に一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、文書 3 ファイル、既存テスト 13 ファイル、および `tests/adr0131.rs` の rev 比較 | すべて同一の `tett23/mimoid ADR 0159` マージ済み `main` コミット SHA と一致する | I1 |
| `tests/adr0128.rs` の `main :: String` 出力（`N = 0`、`1`、`20,000` の `deep::report`） | ネイティブ実行形式（複数アリーナ確保時を含む）および `wasmtime` 既定スタックの双方で期待文字列と一致し、10 進ポインタ値にならない | I2 |

## 受けいれ条件

- A1: `cargo test --locked --test adr0128 --test adr0131` および更新済みの固定 rev 検証テスト群が通過する。
- A2: `x86_64-unknown-linux-gnu` を含む CI のネイティブ実行テストで、`tests/adr0128.rs` の `main :: String` 経路が 10 進ポインタ誤分類を起こさずに通過する。
- A3: `tests/adr0128.rs` から `checkCase`、`reportCode`、および `313131` の回避コードが除去されている。
- A4: `docs/specifications.md`、`README.md`、および `README.ja.md` が更新後の固定 rev と本 ADR へのリンクを反映している。

## テスト設計

- `tests/adr0131.rs` を追加し、次のテストを実装する。
  - `adr0131_i1_a1_mimoid_rev_pinned`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存固定 rev 検証テスト 13 ファイルが `tett23/mimoid ADR 0159` マージ済み `main` rev で一致することを検証する。
  - `adr0131_i2_a2_native_main_string_multi_arena`: 複数アリーナ確保を伴う `lang = "haskell"` モジュールから `main :: String` を返すネイティブ実行形式と `wasmtime` 出力が一致することを検証する。
- `tests/adr0128.rs` の `adr0128_i2_a2_deep_list_and_text_default_stack` から `checkCase` と `reportCode` を撤去し、`main :: String`（`deep::report`）で `"0,0,0,0,0,0\n1,5,4,2,1,1\n20000,100000,80000,59999,20000,20000"` を検証する（`A2`、`A3`）。
- 既存の固定 rev 検証テスト 13 ファイルの固定 rev 定数を更新する。

## トレードオフ

`tests/adr0128.rs` に `Int` ビットマスク回避を残す案は、実際の利用者コードが `x86_64-unknown-linux-gnu` 上で `main :: String` を返した際の誤出力や `SIGSEGV` を回帰検出できないため採らない。
`tett23/mimoid ADR 0159` へ修正を集約し、Emet は固定 rev を追従して回避コードを削除する方式は、[ADR 0128](0128-mimoid-deep-thunk-force-stack-sync.md) までの追従方針と一貫し、Emet 本体の差分を最小に保てる。

## 参考文献

- [ADR 0128](0128-mimoid-deep-thunk-force-stack-sync.md)
- `tett23/mimoid ADR 0159`（ネイティブ `__mimoid_is_string` の複数アリーナ所属判定、`0159-native-is-string-multi-arena-membership.md`、提案中、未マージ）
- `tett23/emet` `145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`: `Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:123`、`README.ja.md:128`、`docs/specifications.md:431`、`tests/adr0128.rs:9,291-325`、`tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`、`tests/adr0127.rs:12`
