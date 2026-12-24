# ADR 0099: where 節の複数等式網羅性検査の統合と Read Int インスタンス追加

Status: superseded [{"part":"I3 のうち `stdlib/Ratio.emet`","by":["docs/adr/0144-lower-int-and-nat-to-exact-integers.md"],"kind":"replace","note":"`Rat` の演算は `E09002` で拒むので、`stdlib/Ratio.emet` はコンパイルできない。残りのファイルは I3 のとおりコンパイルできる"}]

## 文脈

`tett23/mimoid` の調査文書（`docs/research/2026-12-18-emet-stdlib-build-coverage-and-measurement.md`）およびその再現実測により、`emet` 標準ライブラリ `86` ファイル中 `2` ファイル（`stdlib/List.emet`、`stdlib/Read.emet`）のみがコンパイルに失敗している（`total=86 passed=84 failed=2`）ことが確認された。

- [stdlib/List.emet](../../stdlib/List.emet#L27): `length` 内の局所 `where` 定義 `go n [] = n; go n (_ : rest) = go (n + 1) rest` に対し、[src/pattern.rs](../../src/pattern.rs#L778-L779) が各等式を 1 本ずつ個別に網羅性検査しているため、`E02103: non-exhaustive patterns in go: missing case _ (_ : _)` として誤拒否している。
- [stdlib/Read.emet](../../stdlib/Read.emet#L6): `readInt s = read s` に対し、標準環境内に `instance Read Int` が存在せず `E02114: no instance for Read Int` で失敗している。

本 ADR は、これら 2 件の欠陥を修正し、Emet 標準ライブラリ全 `86` ファイルのコンパイル網羅性を `86/86` とする仕様を定める。

## 調査した事項

- [src/pattern.rs](../../src/pattern.rs#L776-L785) の `check_fun_equations_with_context` は、`where_items` を走査する際に `WhereItem::Eq(weq)` を 1 件見つかるたびに単一要素スライス `&[(&weq.node, item.span)]` で再帰呼び出ししており、同名の複数等式をグループ化していない。
- [stdlib/Read.emet](../../stdlib/Read.emet#L1-L9) は `class Read a` と `pub readInt :: String -> Maybe Int` を定義しているが、`instance Read Int` の実装が [stdlib/Read.emet](../../stdlib/Read.emet) および [src/stdlib.rs](../../src/stdlib.rs) に存在しない。
- 一方、`stdlib/String.emet` には数値文字列変換プリミティブ（`toNat` 等）が存在し、`Int` 用の符号付き整数パース（先頭 `-` および `0..=9`）により `Read Int` を決定的に実装できる。

## 実装すること

### 1. `src/pattern.rs` での `where` 複数等式の名前別グループ化

- [src/pattern.rs](../../src/pattern.rs#L776-L785) の `where_items` 検査において、関数名ごとに `WhereItem::Eq`（および対応する `WhereItem::Sig` があればその型）をグループ化し、トップレベル関数と同じく複数等式をまとめて `check_fun_equations_with_context` へ渡す。
- 到達不能分岐（`E07100`）および未カバー分岐（`E02103`）の診断は、グループ全体に対して正確に報告する。

### 2. `instance Read Int` の追加

- [stdlib/Read.emet](../../stdlib/Read.emet) および [src/stdlib.rs](../../src/stdlib.rs)（`eval.rs` / `compiler` のプリミティブ登録含む）に `instance Read Int` を追加し、`readInt`（`"0"`, `"42"`, `"-42"`, 空文字列・非数値は `Nothing`）が型検査・評価・MCOR コンパイルのすべてを通るようにする。

## 実装しないこと

- `Read` 型クラスの他型インスタンス（`Float`、`Bool` 等）の一括追加（必要時に別 ADR で追加する）。

## 不変条件

- I1: `where` 節に同名の複数パターン等式を書いた関数（`List.length` の `go` 等）は、全分岐を覆っていれば `E02103` を出さず、不足があれば正確な欠落 witness を報告する。
- I2: `Read.readInt` および `Read.read :: String -> Maybe Int` が `"42"` -> `Just 42`、`"-7"` -> `Just (-7)`、非数値 -> `Nothing` を返し、型検査とコンパイルを通過する。
- I3: `stdlib/*.emet` 全 86 ファイルがエラーなしでコンパイル（MCOR 降下）を通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `where { go n [] = n; go n (_ : xs) = go (n + 1) xs }` | 網羅性検査を通過する | I1 |
| `where { f 0 = 1; f 0 = 2 }`（重複） | 2 本目が `E07100`（到達不能）となる | I1 |
| `Read.readInt "-42"` / `Read.readInt "abc"` | `Just (-42)` / `Nothing` | I2 |
| `stdlib/List.emet` と `stdlib/Read.emet` を含む全 86 ファイル | `86/86` 通過する | I3 |

## 受けいれ条件

- A1: `tests/adr0099.rs` および `cargo test --lib --locked` を含む全テストが通過し、`stdlib/*.emet` 全件のビルド・型検査が成功する。

## テスト設計

- `tests/adr0099.rs` に `adr0099_i1_where_multi_equation_exhaustiveness`、`adr0099_i2_read_int_instance_eval_and_compile`、および `adr0099_i3_all_stdlib_files_compile` を追加する。

## トレードオフ

- `where` 節の等式グループ化は既存のトップレベル関数グルーピングと同じ規則を適用するだけであるため、新しい構文や言語規則を増やさず `E02103` の誤報を根治できる。

## 参考文献

- `tett23/mimoid` `docs/research/2026-12-18-emet-stdlib-build-coverage-and-measurement.md`
- [stdlib/List.emet](../../stdlib/List.emet)
- [stdlib/Read.emet](../../stdlib/Read.emet)
