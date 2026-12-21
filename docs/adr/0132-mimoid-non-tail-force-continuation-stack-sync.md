# ADR 0132: mimoid（非末尾 `Force` を含む深いサンク連鎖の反復継続スタック）追従

Status: superseded [{"part":null,"by":["docs/adr/0133-mimoid-thunk-yield-strictlen-sync.md"],"kind":"replace"}]

## 文脈

[ADR 0128](0128-mimoid-deep-thunk-force-stack-sync.md) により、Emet（`145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`）の内蔵コンパイラは `tett23/mimoid` `c5ebc2cf3b55b995f41cc0879801c078f1d4a6db` に固定され、末尾返却型サンク連鎖および `Data.Text` 連結のスタック消費が削減された。
しかし、その検証で残った課題として、`tests/adr0128.rs:274-278` の `strictLen` のように `acc' = acc + 1` を `seq` で正格化しない場合、長さ `20,000` のリストで構築される `Add(Force(acc), 1)` 等の非末尾 `Force` 連鎖が、`wasmtime` 既定スタックでスタック枯渇（終了コード `134`）を起こす問題がある。

この問題の根本原因の修正は、上流提案 `tett23/mimoid ADR 0160`（提案中）で行う。
`tett23/mimoid ADR 0160` は、シングルスレッドの Wasm `build_rt_force_iter` とネイティブ `__mimoid_force`（`aarch64` および `x86_64`）へ `yield` 復帰プロトコルと 24 バイトフレームの固定長チャンク継続スタック（`ForceContChunk` `4096` バイト）を導入し、既存の末尾返却高速経路 `pending_head` を保ったまま非末尾 `Force` 連鎖を深さ `O(1)` コールスタックで評価する。
そこで本 ADR は、`tett23/mimoid ADR 0160` がマージされた `main` コミットへの固定 rev 追従と、非末尾 `Force` 連鎖を既定スタックで検証する回帰テストの追加を定める。

## 調査した事項

`tett23/emet`（`145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`）における固定 rev `c5ebc2cf3b55b995f41cc0879801c078f1d4a6db` の記録箇所を確認した結果は次のとおりである。

- `Cargo.toml:14-15`（`mimoid`、`mimoid-hs`）
- `Cargo.lock:16,26,35,40,48,56`
- `fuzz/Cargo.lock:91,101,110,115,123,131`
- `README.md:123`、`README.ja.md:128`、`docs/specifications.md:431`
- 既存の固定 rev 検証テスト 13 ファイル: `tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`、`tests/adr0127.rs:12`、`tests/adr0128.rs:9`

また、`tests/adr0128.rs:274-278` の `strictLen` は次のように `x` と `acc'` の両方を `seq` で明示的に正格化している。

```haskell
strictLen :: Int -> [Int] -> Int
strictLen acc [] = acc
strictLen acc (x:xs) =
  let acc' = acc + 1
  in x `seq` (acc' `seq` strictLen acc' xs)
```

さらに、`tett23/mimoid ADR 0160` は、シングルスレッドの `yield` 復帰プロトコルと `ForceContChunk`（`4096` バイト、24 バイトフレーム）による反復継続スタックを対象としており、マルチスレッド（`is_mt == true`）、対称な 2 重 `Force` の両側深連鎖、および `compute_strict_params` の結果 WHNF 正格性解析は範囲外である。
なお、`tett23/mimoid ADR 0160` は本 ADR 起案時点で未マージであるため、具体的な固定コミット SHA は本 ADR の採択および実装時に確定させる。

## 実装すること

### 1. `tett23/mimoid ADR 0160` マージ済みコミットへの固定 rev 追従

採択および実装時に、`tett23/mimoid ADR 0160` がマージされた `main` コミット SHA を `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定する。
同時に、`README.md`、`README.ja.md`、`docs/specifications.md`（431 行目の rev 表記および本 ADR へのリンク追記）、ならびに既存の固定 rev 検証テスト 13 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`、`tests/adr0126.rs`、`tests/adr0127.rs`、`tests/adr0128.rs`、および先行してマージ済みの追従テストがあればそれも）を更新する。

### 2. 非末尾 `Force` 連鎖の回帰テスト追加

`tests/adr0132.rs` を追加し、次の 2 点を検証する。

- 固定 rev が全箇所で `tett23/mimoid ADR 0160` マージ済み `main` コミットと一致すること。
- `acc + 1` を `seq` で正格化しない `strictLen`（深さ `0`、`1`、`20,000`、`Add(Force(acc), 1)`）および `foldr (+) 0`（`Add(1, Force(rest))` 等）の非末尾 `Force` 連鎖を含む `lang = "haskell"` モジュールが、ネイティブ既定スタックおよび `wasmtime` 既定スタック（`--wasm max-wasm-stack` 指定なし）の双方で終了コード `0` かつ期待値一致で通過すること。

## 実装しないこと

- `tett23/mimoid ADR 0160` の範囲外であるマルチスレッド（`is_mt == true`）経路、対称な 2 重 `Force` の両側深連鎖、および `compute_strict_params` の結果 WHNF 正格性解析は要求しない。
- Emet 側のテストやスクリプトで `max-wasm-stack` や `ulimit -s` を引き上げて回避することは行わない。
- `tett23/mimoid ADR 0159` に対応する `__mimoid_is_string` の複数アリーナ判定追従は、独立に採択および実装できるよう別 ADR で扱う。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md:431`、既存の固定 rev 検証テスト 13 ファイル、および `tests/adr0132.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid ADR 0160` がマージされた `main` rev）を指す。
- I2: `acc + 1` を `seq` で正格化しない `strictLen`（`Add(Force(acc), 1)`、`N = 0`、`1`、`20,000`）は、ネイティブ既定スタックと `wasmtime` 既定スタックの双方でスタックオーバーフローを起こさず期待値（`0`、`1`、`20000`）を返し、ネイティブと Wasm の結果が一致する。
- I3: 関連する非末尾 `Force` 連鎖（`Add(1, Force(rest))` 等、`N = 0`、`1`、`20,000`）は、ネイティブ既定スタックと `wasmtime` 既定スタックの双方で終了コード `0` かつ期待値一致で完了する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、文書 3 ファイル、既存テスト 13 ファイル、および `tests/adr0132.rs` の rev 比較 | すべて同一の `tett23/mimoid ADR 0160` マージ済み `main` コミット SHA と一致する | I1 |
| `seq` なしの `strictLen 0 (replicate n 1)`（`n = 0`、`1`、`20,000`） | ネイティブ既定スタックと `wasmtime` 既定スタックで終了コード `0` かつ `n` を返す | I2 |
| `Add(1, Force(rest))` 型の非末尾 `Force` 連鎖（`n = 0`、`1`、`20,000`） | ネイティブ既定スタックと `wasmtime` 既定スタックで終了コード `0` かつ期待値を返す | I3 |

## 受けいれ条件

- A1: `cargo test --locked --test adr0132` および更新済みの固定 rev 検証テスト群が通過する。
- A2: `acc + 1` を `seq` で正格化しない `strictLen`（`N = 20,000`）および関連する非末尾 `Force` 連鎖が、ネイティブ既定スタックと `wasmtime` 既定スタックの双方で通過する。
- A3: `docs/specifications.md`、`README.md`、および `README.ja.md` が更新後の固定 rev と本 ADR へのリンクを反映している。

## テスト設計

- `tests/adr0132.rs` を追加し、次のテストを実装する。
  - `adr0132_i1_a1_mimoid_rev_pinned`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および既存固定 rev 検証テスト 13 ファイルが `tett23/mimoid ADR 0160` マージ済み `main` rev で一致することを検証する。
  - `adr0132_i2_a2_unforced_strict_len_default_stack`: `acc + 1` を `seq` で正格化しない `strictLen`（`N = 0`、`1`、`20,000`）をネイティブ既定スタックおよび `wasmtime` 既定スタック（`--wasm max-wasm-stack` なし）で実行し、結果一致と終了コード `0` を検証する。
  - `adr0132_i3_a2_non_tail_force_right_operand_default_stack`: `Add(1, Force(rest))` 型の非末尾 `Force` 連鎖（`N = 0`、`1`、`20,000`）を同様にネイティブ既定スタックと `wasmtime` 既定スタックで検証する。
- 既存の固定 rev 検証テスト 13 ファイルの固定 rev 定数を更新する。

## トレードオフ

Emet 側で `max-wasm-stack` を引き上げる案や、全ユーザーコードへ手動の `seq` 挿入を求める案は、遅延計算の深いサンク連鎖で再びスタック枯渇を起こすため採らない。
`tett23/mimoid ADR 0160` の反復継続スタックに修正を集約し、Emet は固定 rev を追従して回帰テストで守る方式は、[ADR 0128](0128-mimoid-deep-thunk-force-stack-sync.md) までの方針と一貫し、Emet 本体の差分を最小に保てる。

## 参考文献

- [ADR 0128](0128-mimoid-deep-thunk-force-stack-sync.md)
- `tett23/mimoid ADR 0160`（非末尾 `Force` を含む深いサンク連鎖の反復継続スタック、`0160-iterative-non-tail-force-continuation-stack.md`、提案中、未マージ）
- `tett23/emet` `145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`: `Cargo.toml:14-15`、`Cargo.lock:16,26,35,40,48,56`、`fuzz/Cargo.lock:91,101,110,115,123,131`、`README.md:123`、`README.ja.md:128`、`docs/specifications.md:431`、`tests/adr0128.rs:9,274-278`、`tests/adr0027.rs:74`、`tests/adr0038.rs:20`、`tests/adr0113.rs:12`、`tests/adr0116.rs:10`、`tests/adr0117.rs:9`、`tests/adr0119.rs:9`、`tests/adr0120.rs:9`、`tests/adr0121.rs:10`、`tests/adr0123.rs:20`、`tests/adr0124.rs:9`、`tests/adr0126.rs:7`、`tests/adr0127.rs:12`
