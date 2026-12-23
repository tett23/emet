# ADR 0133: mimoid（サンク本体の先頭の `Force` の反復継続スタック）追従と `strictLen` の回帰テスト

Status: accepted

## 文脈

[ADR 0132](0132-mimoid-non-tail-force-continuation-stack-sync.md) は、[`tett23/mimoid` ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) がマージされた `main` コミットへ固定 rev を追従し、`seq` なしの `strictLen`（I2）と、`Add(1, Force(rest))` 型の非末尾 `Force` 連鎖（I3）の深さ `20,000` を、ネイティブと `wasmtime` の既定スタックで通すことを求めた。
`tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) は、mSSA 上でサンク本体の先頭に `Force` を持つ連鎖を継続スタックで評価する。
しかし、[ADR 0132](0132-mimoid-non-tail-force-continuation-stack-sync.md) が I3 のテストとして求めた Haskell の `foldr (+) 0` のような右再帰では、深さがサンク本体の外、つまり `Foldable` 辞書のクロージャを経由する関数呼び出しの入れ子で生じる。
`tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) は、この種の再帰をサンクの分割では浅くできないとして範囲外とし、関数呼び出しを含む再帰のスタック消費を後続の ADR に回した。
したがって、[ADR 0132](0132-mimoid-non-tail-force-continuation-stack-sync.md) の I3 と、A2 のうち I3 に当たる部分は、`tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) の追従では満たせない。

そこで本 ADR は、[ADR 0132](0132-mimoid-non-tail-force-continuation-stack-sync.md) を置き換え、固定 rev の追従と、`seq` なしの `strictLen` の回帰テストだけを定める。
[ADR 0132](0132-mimoid-non-tail-force-continuation-stack-sync.md) は実装せず、全体を本 ADR で置き換えるため、ステータスを `superseded [{"part":null,"by":["docs/adr/0133-mimoid-thunk-yield-strictlen-sync.md"],"kind":"replace"}]` にする。
`foldr (+) 0` と `foldl (+) 0` の深さ `20,000` は、mimoid の後続 ADR が入ったときの追従 ADR で求める。

## 調査した事項

`tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) の実装（`tett23/mimoid` `main` `d05d60e` の上に載せたもの）を、mimoid の Haskell テストのハーネス（Wasm は Node.js、ネイティブは `aarch64-apple-darwin`）で動かして確かめた結果は次のとおりである。
`wasmtime` での結果は、本 ADR のテストで初めて確かめる。

- `seq` なしの `strictLen 0 (map (+1) (replicate 20000 1))` は、`main` `d05d60e` では Node.js の既定スタックで `RangeError: Maximum call stack size exceeded` になり、実装の後は Node.js とネイティブの双方で `20000` を出力する。
- `foldl (+) 0 (replicate 20000 1)` は、実装の後も Node.js で同じ `RangeError` になる（ネイティブは通る）。
- `foldr (+) 0 (replicate 20000 1)` は、`main` `d05d60e` で Node.js とネイティブの双方でスタック枯渇で落ちる（ネイティブは深さ `10,000` で通る）。

`tett23/emet` `main` `36e0147`（`ea7e026` でも同じ） で固定 rev `d05d60e8f9ce9194eab6a6629bc072913d4d154d` を記録する箇所は、`Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md:431`、および固定 rev 検証テスト 14 ファイル（`tests/adr0027.rs`、`tests/adr0038.rs`、`tests/adr0113.rs`、`tests/adr0116.rs`、`tests/adr0117.rs`、`tests/adr0119.rs`、`tests/adr0120.rs`、`tests/adr0121.rs`、`tests/adr0123.rs`、`tests/adr0124.rs`、`tests/adr0126.rs`、`tests/adr0127.rs`、`tests/adr0128.rs`、`tests/adr0131.rs`）である。

## 実装すること

### 1. `tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) マージ済みコミットへの固定 rev 追従

`tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) がマージされた `main` コミット SHA を `Cargo.toml`、`Cargo.lock`、および `fuzz/Cargo.lock` に固定し、`README.md`、`README.ja.md`、`docs/specifications.md`、および固定 rev 検証テスト 14 ファイルを更新する。

### 2. `strictLen` の回帰テスト

`tests/adr0133.rs` を追加し、次の 2 点を検証する。

- 固定 rev が全箇所で `tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) マージ済み `main` コミットと一致すること。
- `acc + 1` を `seq` で正格化しない `strictLen 0 (map (+ 1) (replicate n 1))`（`n = 0`、`1`、`20,000`）を含む `lang = "haskell"` モジュールが、ネイティブと `wasmtime` の既定スタックの双方で終了コード `0` かつ期待値一致で通過すること。
  Wasm は、`tests/adr0128.rs` と同じく `wasmtime` の既定スタック（`--wasm max-wasm-stack` の指定なし）で実行し、`wasmtime` が見つからないときは Wasm の実行を飛ばす。

## 実装しないこと

- `foldr (+) 0` と `foldl (+) 0` のように、関数呼び出しを経て深くなる再帰の回帰テストは、本 ADR では求めない。
  mimoid の後続 ADR が入ったときに、別の追従 ADR で求める。
- Emet 側のテストやスクリプトで `max-wasm-stack` や `ulimit -s` を引き上げて回避することは行わない。

## 不変条件

- I1: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、固定 rev 検証テスト 14 ファイル、および `tests/adr0133.rs` がすべて同一の `tett23/mimoid` コミット（`tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) がマージされた `main` rev）を指す。
- I2: `acc + 1` を `seq` で正格化しない `strictLen 0 (map (+ 1) (replicate n 1))`（`n = 0`、`1`、`20,000`）は、ネイティブと `wasmtime` の既定スタックの双方でスタック枯渇を起こさず期待値（`n`）を返し、ネイティブと Wasm の結果が一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 固定 rev を記録する全ファイルの rev 比較 | すべて同一の `tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) マージ済み `main` コミット SHA と一致する | I1 |
| `seq` なしの `strictLen 0 (map (+ 1) (replicate n 1))`（`n = 0`、`1`、`20,000`） | ネイティブと `wasmtime` の既定スタックで終了コード `0` かつ `n` を返す | I2 |

## 受けいれ条件

- A1: `cargo test --locked --test adr0133` および更新済みの固定 rev 検証テスト群が通過する。
- A2: `seq` なしの `strictLen`（`n = 20,000`）が、ネイティブと `wasmtime` の既定スタックの双方で通過する。
- A3: `docs/specifications.md`、`README.md`、および `README.ja.md` が更新後の固定 rev と本 ADR へのリンクを反映している。

## テスト設計

- `tests/adr0133.rs` を追加する。
  - `adr0133_i1_a1_mimoid_rev_pinned`: 固定 rev を記録する全ファイルが同じ rev で一致することを検証する。
  - `adr0133_i2_a2_unforced_strict_len_default_stack`: `seq` なしの `strictLen 0 (map (+ 1) (replicate n 1))`（`n = 0`、`1`、`20,000`）をネイティブと `wasmtime` の既定スタックで実行し、結果一致と終了コード `0` を検証する。
- 固定 rev 検証テスト 14 ファイルの固定 rev 定数を更新する。

## トレードオフ

[ADR 0132](0132-mimoid-non-tail-force-continuation-stack-sync.md) をそのまま残し、mimoid で関数呼び出しの再帰を先に直す案は採らない。
関数呼び出しを含む再帰を浅くする設計は `tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) の範囲外で、まだ決まっておらず、それを待つと `strictLen` の修正の追従まで止まるためである。
本 ADR は、`tett23/mimoid` [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) で直る範囲だけを追従して回帰テストで守り、`foldr` と `foldl` は後続の追従に回す。

## 参考文献

- [ADR 0128](0128-mimoid-deep-thunk-force-stack-sync.md)
- [ADR 0132](0132-mimoid-non-tail-force-continuation-stack-sync.md)
- [`tett23/mimoid` ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md)
