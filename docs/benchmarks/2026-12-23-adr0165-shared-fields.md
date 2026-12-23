# [ADR 0165](../adr/0165-share-fields-of-evaluator-values.md): 評価器の値の要素の共有の計測記録

- **日付**: `2026-12-23`
- **変更前のコミット**: `96f336fa0ca0e81ddec596b5d47a83bd2329ae77`
- **変更後のコミット**: `291759540418243912f3fc5975d8813fc701656a`（変更前の上に、この ADR の実装だけを足したもの）
- **実行環境**: `Darwin 27.0.0 arm64`、`Apple M1 Max`、論理 CPU `10`、`rustc 1.100.0`
- **バイナリ**: `cargo build --release --locked --bin emet`

ADR の受けいれ条件 `A2`、`A3`、`A4` は、どれも満たした。

## 測り方

`/usr/bin/time -l emet test <ファイル>` で、「入力」の 4 本と、`(x, x)` を 1 回だけ重ねるプログラムを動かした。
変更前と変更後を交互に動かし、それぞれ 3 回計測した。
変更前の `(x, x)` の 60 回は、値が `2^60` 個になり終わらないので、動かしていない。

命令数は `instructions retired`、最大のメモリーは `maximum resident set size` である。
どちらも、標準ライブラリの読み込みと検査を含むプロセス全体の値である。
正味の命令数は、中央値から、同じ版で `(x, x)` を 1 回重ねるプログラムの中央値を引いた値である。
計測の間、同じ計算機でほかのビルドが動いていたので、時間は記録するだけとし、判断には命令数とメモリーを使った。

## 結果

### 条件ごとの判断

| 条件 | 変更前 | 変更後 | 結果 |
| --- | --- | --- | --- |
| `A2`: 60 回重ねたときの最大のメモリーの増え方が 64 MB 以下 | 終わらない | 最悪の組でも `+54.4` MiB（60 回の最大 `387.9` MiB、1 回の最小 `333.5` MiB）。中央値どうしでは減った | 満たす |
| `A3`: 二分探索木の命令数が 10 分の 1 以下 | `3707.9` 億 | `216.0` 億（`17.2` 分の 1） | 満たす |
| `A4`: タプルの正味の命令数の増加が 5% 以下 | `51.6` 億 | `47.6` 億（`-7.8%`） | 満たす |
| `A4`: 部分適用と組み込みの関数の参照の正味の命令数の増加が 5% 以下 | `107.9` 億 | `102.5` 億（`-5.0%`） | 満たす |

### 各回の値

| プログラム | 版 | 命令数（億） | 最大のメモリー（MiB） | 時間の最小（秒） |
| --- | --- | --- | --- | --- |
| `(x, x)` を 1 回 | 変更前 | `197.5`、`196.5`、`202.9` | `385.4`、`389.2`、`344.9` | `2.60` |
| `(x, x)` を 1 回 | 変更後 | `196.4`、`196.3`、`202.8` | `388.8`、`385.5`、`333.5` | `2.01` |
| `(x, x)` を 60 回 | 変更後 | `196.9`、`196.5`、`199.7` | `349.7`、`387.9`、`361.9` | `1.89` |
| 二分探索木に 3000 個 | 変更前 | `3701.2`、`3707.9`、`3715.8` | `364.0`、`369.8`、`344.9` | `40.09` |
| 二分探索木に 3000 個 | 変更後 | `212.3`、`218.3`、`216.0` | `337.8`、`336.3`、`348.8` | `2.61` |
| タプルを 20 万回 | 変更前 | `249.1`、`249.6`、`249.1` | `421.5`、`421.5`、`395.0` | `2.39` |
| タプルを 20 万回 | 変更後 | `243.6`、`244.0`、`250.9` | `419.3`、`420.0`、`386.3` | `2.39` |
| 部分適用と組み込みを 10 万回ずつ | 変更前 | `298.7`、`305.4`、`306.3` | `368.3`、`371.5`、`340.9` | `2.93` |
| 部分適用と組み込みを 10 万回ずつ | 変更後 | `298.4`、`298.9`、`306.7` | `372.3`、`375.7`、`346.0` | `2.65` |

### 一度だけ終わらなかった実行

この計測の前に、変更後の同じバイナリで二分探索木のプログラムを動かしたとき、1 回だけ、600 秒で終わらず止めた。
その実行は、結果を何も出さず、`23054` 億命令を使い、最大のメモリーは `206` MB だった。
この値は、終わった実行（`280` MB から `312` MB）より小さい。
どこで止まっていたかは、記録していない。

その後、同じバイナリでこのプログラムを 150 回と、`(x, x)` を 1 回重ねるプログラムを 12 回、変更前のバイナリで後者を 125 回動かした。
1 回 90 秒を上限にしたが、全て終わった。
原因は分かっていない。

## 入力

### (x, x) を重ねる（60 回）

```haskell
import std::Test::Spec
import std::Test::Assert

grow :: Int -> a -> Int
grow n x = n <= 0 ? 1 : grow (n - 1) (x, x)

n :: Int
n = 60

c :: Unit -> <Fail> Unit
c () = assertEqual "one" (toInt 1) (grow n 0)

toInt :: Int -> Int
toInt x = x

tests :: TestTree
tests = describe "g" [it "a" c]
```

### 二分探索木

```haskell
import std::Test::Spec
import std::Test::Assert

data Tree = Leaf | Node Tree Int Tree

insert :: Int -> Tree -> Tree
insert x t = case t of {
  Leaf -> Node Leaf x Leaf;
  Node l y r -> x < y ? Node (insert x l) y r : Node l y (insert x r)
}

build :: Int -> Int -> Tree -> Tree
build n s t = n <= 0 ? t : build (n - 1) ((s * 7919 + 13) % 100003) (insert s t)

total :: Tree -> Int
total t = case t of {
  Leaf -> 0;
  Node l _ r -> total l + 1 + total r
}

toInt :: Int -> Int
toInt x = x

c :: Unit -> <Fail> Unit
c () = assertEqual "one" (toInt 3000) (total (build 3000 1 Leaf))

tests :: TestTree
tests = describe "g" [it "a" c]
```

### タプルを作って分解する

```haskell
import std::Test::Spec
import std::Test::Assert

loop :: Int -> (Int, Int) -> Int
loop n p = case p of {
  (a, b) -> n <= 0 ? a : loop (n - 1) (b, a + 1)
}

toInt :: Int -> Int
toInt x = x

c :: Unit -> <Fail> Unit
c () = assertEqual "one" (toInt 100000) (loop 200000 (0, 0))

tests :: TestTree
tests = describe "g" [it "a" c]
```

### 部分適用と組み込みの関数の参照

```haskell
import std::Test::Spec
import std::Test::Assert

add3 :: Int -> Int -> Int -> Int
add3 a b c = a + b + c

apply :: (Int -> Int) -> Int -> Int
apply f x = f x

pick :: Int -> (Int -> Int -> Int)
pick n = n % 2 == 0 ? min : max

loop :: Int -> Int -> Int
loop n acc = n <= 0 ? acc : loop (n - 1) (apply (add3 n 1) (apply ((pick n) 0) (apply (max (toInt 1)) acc)) % 1000)

toInt :: Int -> Int
toInt x = x

c :: Unit -> <Fail> Unit
c () = assertEqual "one" (toInt 1) (min (toInt 1) (loop 100000 0 + 1))

tests :: TestTree
tests = describe "g" [it "a" c]
```
