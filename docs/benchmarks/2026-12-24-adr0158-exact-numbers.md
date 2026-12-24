# [ADR 0158](../adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md): 正確な数の上限を無くす前と後の、時間と大きさ

- **日付**: `2026-12-24`
- **変更の前**: この ADR の実装の直前のコミット（mimoid は `a4491c5b`）
- **変更の後**: 変更の前に、この ADR の実装だけを足したもの（mimoid は同じ）
- **実行環境**: `macOS 27.0`、`Apple M1 Max`、論理 CPU `10`、`rustc 1.100.1`。ほかの作業が動いていて、計測の途中の負荷平均（1 分）は `28` だった
- **バイナリ**: `cargo build --release --locked --bin emet`

`emet test` の時間の差は、測るたびの揺れより小さい。
`Int` を使う実行形式は、大きくならないか、小さくなった。
LSP の応答時間は、どれも予算の `16` ms 以下である。

## 標準ライブラリの試験の時間（`A7`）

`emet test <対象> --seed 7 --no-history` を、変更の前と後で交互に 5 回ずつ動かした。
時間は、CPU 時間（`user` と `sys` の和）である。

標準ライブラリだけの試験はリポジトリに無いので、二つの対象を使った。
`examples/tests` は、リポジトリの三つのファイルの試験である。
`Std.emet` は、この計測のために書いた四つの性質の試験で、全文を「入力」に示す。

| 対象 | 版 | 各回（秒） | 中央値（秒） |
| --- | --- | --- | --- |
| `examples/tests` | 前 | `2.59`、`2.59`、`2.41`、`2.24`、`2.45` | `2.45` |
| `examples/tests` | 後 | `2.74`、`2.48`、`2.33`、`2.31`、`2.49` | `2.48` |
| `Std.emet` | 前 | `3.11`、`3.40`、`3.01`、`2.79`、`3.05` | `3.05` |
| `Std.emet` | 後 | `3.26`、`3.11`、`2.81`、`2.73`、`2.89` | `2.89` |

## 実行形式の大きさ（`A7`）

ネイティブは `emet build --emit exe --target aarch64-apple-darwin`、wasm は `emet build --emit wasm --target wasm32-wasip1` で作った。

| プログラム | 内容 | ネイティブ、前（バイト） | ネイティブ、後（バイト） | wasm、前（バイト） | wasm、後（バイト） |
| --- | --- | --- | --- | --- | --- |
| `one` | `1` | `66503` | `66503` | `22594` | `17435` |
| `fib` | `fib 20` | `83015` | `83015` | `30868` | `26593` |
| `fact` | `fact 30` | `99527` | `83015` | `36094` | `27429` |
| `show` | `show (div (2 ** 300) 7)` | `116039` | `83015` | `48667` | `29977` |

ネイティブの大きさは、`16512` バイトの単位で変わる。

## LSP の応答時間（`A8`）

`EMET_BIN=<emet> sh scripts/bench/lsp-budget.sh <操作>` を、変更の前と後で交互に 2 回ずつ動かした。
値は、スクリプトが出す中央値（ms）である。
負荷で大きく揺れるので、前と後の差には意味が無い。

| 操作 | 前 | 後 | 予算 |
| --- | --- | --- | --- |
| `didChange` | `14.217`、`5.462` | `9.997`、`12.977` | `16` |
| `semanticTokens` | `2.848`、`0.234` | `0.297`、`0.359` | `16` |
| `hover` | `1.262`、`0.032` | `0.196`、`0.054` | `16` |
| `completion` | `1.198`、`0.300` | `0.174`、`0.925` | `16` |

## 入力

### `Std.emet`

```emet
import std::List
import std::Map
import std::Test
import std::Test::Assert
import std::Test::Prop

total :: List Int -> Int
total [] = 0
total (x : xs) = x + total xs

power :: Int -> <Fail, Rand, Trace> Unit
power n = shouldBe (2 ** (200 + n) % (2 ** 100)) 0

sums :: List Int -> <Fail, Rand, Trace> Unit
sums items = shouldBe (total (List.reverse items)) (total items)

sizes :: List Int -> <Fail, Rand, Trace> Unit
sizes items = shouldBe (List.length (List.map (\x -> x * x) items)) (List.length items)

keys :: List Int -> <Fail, Rand, Trace> Unit
keys items = shouldBe (Map.size (Map.fromList (List.map (\x -> (x, x * x)) items)) <= List.length items) True

ints :: Gen (List Int)
ints = list (linear 0 60) (int (linear (-1000000) 1000000))

tests :: TestTree
tests = testGroup "std" [prop "power" (int (linear 0 100)) power, prop "sums" ints sums, prop "sizes" ints sizes, prop "keys" ints keys]
```

### `fib`

```emet
fib :: Int -> Int
fib n = n < 2 ? n : fib (n - 1) + fib (n - 2)

pub main :: Int
main = fib 20
```

### `fact`

```emet
fact :: Int -> Int
fact n = n == 0 ? 1 : n * fact (n - 1)

pub main :: Int
main = fact 30
```
