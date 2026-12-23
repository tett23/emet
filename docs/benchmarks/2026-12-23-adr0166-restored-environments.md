# [ADR 0166](../adr/0166-keep-captured-environments-shared-when-freezing.md): 復元した環境の片づけの計測記録

- **日付**: `2026-12-23`
- **変更前のコミット**: `291759540418243912f3fc5975d8813fc701656a`（[ADR 0165](../adr/0165-share-fields-of-evaluator-values.md) の実装まで）
- **変更後のコミット**: `4840ec7c5996bd9577c7b2db4fc291d877146d9a`（変更前の上に、この ADR の実装だけを足したもの）
- **実行環境**: `Darwin 27.0.0 arm64`、`Apple M1 Max`、論理 CPU `10`、`rustc 1.100.0`
- **バイナリ**: `cargo build --release --locked --bin emet`

ADR の受けいれ条件 `A4` と `A5` は、どちらも満たした。

## 測り方

`/usr/bin/time -l emet test <ファイル>` で、「入力」の 2 本と、`deferred` の回数を 1 に変えたものを動かした。
変更前と変更後を交互に動かし、それぞれ 3 回計測した。
最大のメモリーは `maximum resident set size`、命令数は `instructions retired` で、どちらも標準ライブラリの読み込みと検査を含むプロセス全体の値である。
計測の間、同じ計算機でほかのビルドが動いていたので、時間は記録しない。

## 結果

| 条件 | 変更前 | 変更後 | 結果 |
| --- | --- | --- | --- |
| `A4`: 1000 回のメモリーが、1 回より 64 MB を超えて増えない | 中央値で `+816.0` MiB | 中央値で `-8.1` MiB | 満たす |
| `A5`: 循環した環境を返す `mapGen` のメモリーが、変更前の 1.1 倍以下 | 中央値 `1169.6` MiB | 中央値 `1173.1` MiB（`1.003` 倍） | 満たす |

同じ版の 1 回の実行でも `325.3` から `384.8` MiB まで揺れるので、`A4` は中央値で判断した。
1000 回の最大（`387.1` MiB）と 1 回の最小（`325.3` MiB）を比べると、差は `61.8` MiB（`64.8` MB）で、64 MB を少し超える。

| プログラム | 版 | 命令数（億） | 最大のメモリー（MiB） |
| --- | --- | --- | --- |
| deferred を 1 回 | 変更前 | `197.4`、`197.3`、`203.7` | `358.3`、`367.4`、`324.8` |
| deferred を 1 回 | 変更後 | `201.2`、`203.6`、`196.4` | `332.5`、`325.3`、`384.8` |
| deferred を 1000 回 | 変更前 | `303.0`、`304.3`、`306.3` | `1165.9`、`1175.2`、`1174.3` |
| deferred を 1000 回 | 変更後 | `315.8`、`323.8`、`323.3` | `387.1`、`324.4`、`318.5` |
| gen を 1000 回 | 変更前 | `398.9`、`406.5`、`404.3` | `1223.5`、`1169.6`、`1162.7` |
| gen を 1000 回 | 変更後 | `408.5`、`411.6`、`411.1` | `1221.2`、`1173.1`、`1170.0` |

## 入力

### `deferred`（A4）

```haskell
import std::Test::Spec
import std::Test::Assert
import std::Test::Prop

call :: ((Unit -> Int), Nat) -> Int
call (g, _) = g ()

snd2 :: ((Unit -> Int), Nat) -> Nat
snd2 (_, n) = n

len :: List Int -> Int
len xs = List.length xs

tests :: TestTree
tests = describe "g" [propN 1000 "deferred" (int (linear 0 9)) check]
  where {
    big :: List Int
    big = List.range 0 5000
    f :: Unit -> Int
    f () = len big
    pair :: ((Unit -> Int), Nat)
    pair = (f, 1)
    check :: Int -> <Fail, Rand, Trace> Unit
    check _ = assertEqual "k" 1 (call pair > 0 ? 1 : 0)
  }
```

### `gen`（A5）

```haskell
import std::Test::Spec
import std::Test::Assert
import std::Test::Prop

call :: ((Unit -> Int), Nat) -> Int
call (g, _) = g ()

snd2 :: ((Unit -> Int), Nat) -> Nat
snd2 (_, n) = n

len :: List Int -> Int
len xs = List.length xs

mk :: Int -> ((Unit -> Int), Nat)
mk _ = snd2 pair > 0 && len big > 0 ? pair : pair
  where {
    big :: List Int
    big = List.range 0 5000
    f :: Unit -> Int
    f () = len big
    pair :: ((Unit -> Int), Nat)
    pair = (f, 1)
  }

tests :: TestTree
tests = describe "g" [propN 1000 "gen" (mapGen mk (int (linear 0 9))) check]
  where {
    check :: ((Unit -> Int), Nat) -> <Fail, Rand, Trace> Unit
    check p = assertEqual "k" 1 (snd2 p)
  }
```
