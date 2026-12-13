# ADR 0046: 標準ライブラリの使い方を Emet のテストで示す

Status: accepted-pending

## 文脈

利用者が関数の例をコピーし、期待値を一つ変えて失敗の理由まで確かめられるようにする。

## 調査した事項

[ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) のランナーは `tests :: TestTree` を実行する。
[統合テスト](../../tests/adr0008.rs) は Rust の文字列に Emet のテストを埋めて一時ファイルに書く。

## 実装すること

Emet 自体の回帰テストを `examples/tests/` に独立した .emet ファイルとして置く。
数値の単体テスト、リストの反転を二度行うプロパティテスト、空文字列を含む文字列連結のドキュメントテストを用意する。
各ファイルの先頭に目的、実行方法、失敗させる変更をコメントで書く。
Golem の出版用関数は Golem root ADR 0669 の目録から参照する。

最初の単体テストは次の二件とする。

```emet
import std::Test::Spec
import std::Test::Assert

double :: Nat -> Nat
double n = n + n

checkZero :: Unit -> <Fail> Unit
checkZero () = assertEqual "zero" 0 (double 0)

checkPair :: Unit -> <Fail> Unit
checkPair () = assertEqual "pair" 4 (double 2)

tests :: TestTree
tests = describe "double" [it "zero" checkZero, it "pair" checkPair]
```

CI は `emet test examples/tests/Double.emet --seed 7 --no-history --format json` と同じ条件で各ファイルを実行する。
期待する ID の一覧をファイルごとに固定し、未検出、重複、スキップと失敗を検出する。
見本と一覧はテストの入力に分類する。

## 実装しないこと

ホスト側のタイムアウトやファイル操作を調べる Rust の統合テストは残す。
テスト専用の構文を増やさない。

## 不変条件

- I1: 正常な各例の実行結果は期待した各 ID の成功を一件ずつ含み、余分な結果を含まない。
- I2: 失敗する例を試しても配布元のファイルは変化しない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 検出ゼロ | CI が拒否 | I1 |
| Double.emet | double/zero と double/pair が成功 | I1 |
| 複製の期待値を 4 から 5 に変更 | double/pair だけ失敗し原本を保持 | I2 |

## 受けいれ条件

- A1: 新しい作業先で三種類の見本を実行し、変更した期待値を元に戻すと全件が成功する。

## テスト設計

`adr0046_i1_inventory` は並列度 1 と 4 で一覧と結果を照合し、欠落、重複とスキップを注入する。
`adr0046_i2_copy` は複製での失敗前後に原本のバイト列を比較する。
`adr0046_a1_restore` は一時ディレクトリで三例の成功、変更による失敗、復旧を順に確認する。

## トレードオフ

テストを直接読んで試せる一方、テスト名を変えるたびに一覧も更新する。

## 参考文献

なし
