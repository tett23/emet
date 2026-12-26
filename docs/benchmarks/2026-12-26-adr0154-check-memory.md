# [ADR 0154](../adr/0154-pass-dictionaries-for-growing-types.md): `emet check` のメモリーの計測記録

- **日付**: `2026-12-26`
- **コミット**: `081c3da713a4da8f308556bf0c739936fd446e7d`（[ADR 0154](../adr/0154-pass-dictionaries-for-growing-types.md) の段 2 まで）
- **実行環境**: `Darwin 27.0.0 arm64`、`Apple M1 Max`、論理 CPU `10`
- **バイナリ**: `target/debug/emet`（`optimized + debuginfo`）
- **解析の手段**: 外部の `peg-hs` は `0.1.0.0`、`libpeghs` は peg-hs のコミット `b4d5179` のもの

ADR の受けいれ条件 `A3` は、「`(x, x)` を 60 回重ねるプログラムと、1600 段つないだプログラムの `emet check` が、スタック 8 MB、常駐メモリ 1 GB 以内で終わる」である。
60 回のプログラムは、どちらの解析の手段でも満たした。
1600 段のプログラムは、外部の `peg-hs` で解析すると満たし、`libpeghs` で解析すると 1 GB を超えた。
同じ 1600 段の条件は、[ADR 0155](../adr/0155-select-class-instances-by-type.md) の `A5` にもある。

## 測り方

`ulimit -s 8176` の下で、`/usr/bin/time -l emet check <ファイル>` を動かした。
最大のメモリーは `maximum resident set size` で、`emet` と、`emet` が動かした子プロセスのうち、最も大きいプロセスの値である。
外部の `peg-hs` を使う行は、環境変数 `LIBPEGHS` を設定せずに動かした。
`peg-hs` は別のプロセスなので、`emet` のメモリーには足されない。
`libpeghs` は `emet` のプロセスの中で動くので、解析のメモリーも `emet` の値に入る。
計測の間、同じ計算機でほかのビルドが動いていて、負荷平均は 300 を超えていた。
そのため、実時間は判断に使わない。

## 結果

| プログラム | 解析の手段 | 最大のメモリー（バイト） | CPU 時間（user、秒） | 実時間（秒） | 1 GB 以内 |
| --- | --- | --- | --- | --- | --- |
| 1600 段 | `peg-hs` | `887586816`、`950534144` | `9.44`、`10.90` | `63.68`、`83.85` | はい |
| 1600 段 | `libpeghs` | `1456603136` | `7.34` | `49.28` | いいえ |
| 60 回 | `peg-hs` | `225001472`、`228442112` | `8.23`、`6.53` | `71.85`、`44.69` | はい |
| 60 回 | `libpeghs` | `299499520` | `2.13` | `14.56` | はい |

どの実行も、診断を出さずに終わった。

1600 段のプログラムは、CI の試験にしない。
外部の `peg-hs` でも上限までの余裕が 5% しかなく、負荷の高い計算機では、試験の子プロセスを打ち切る 60 秒も超えるためである。
60 回のプログラムは、`tests/adr0154.rs` の `adr0154_i6_a3_doubling_type_uses_little_memory` が確かめる。

## 入力

### 1600 段

次の Python で作った。

```python
n = 1600
s = "".join(f"f{i} :: Eq a => a -> Bool\nf{i} x = f{i+1} x\n\n" for i in range(n))
s += f"f{n} :: Eq a => a -> Bool\nf{n} x = x == x\n\npub main :: Bool\nmain = f0 1\n"
open("chain.emet", "w").write(s)
```

### 60 回

```haskell
f :: Eq a => Int -> a -> Int
f n x = n <= 0 ? 7 : f (n - 1) (x, x)

pub main :: Int
main = f 60 1
```
