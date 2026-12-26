# [Emet ADR 0176](../adr/0176-sync-peg-hs-b4d5179.md): `libpeghs` の更新前後のメモリー

- **日付**: 2026-12-26
- **計算機**: Darwin 27.0 arm64、Apple M1 Max
- **Emet**: 試行用 `emet-fix`（SHA-256 `31f8071273c3c72161d6e8737bde0f0173a06ef11fd670a3184a78fe15ee4b1a`）
- **解析ライブラリ**: `REVISION` が `758ba17ac10421e1ed44ac19466b00e566a635e8` と `b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` の二つ

## 測り方

`mimoid/.wip/work/a6945fe631d6df4d0` の `emet-fix` と入力を使い、`ulimit -s 8176` の下で、二つの版を交互に 3 回ずつ動かした。`chain.emet` は `Eq` 制約を持つ関数を 1600 段つなぐ 70,347 バイトの入力で、`pair.emet` は型を 60 回二倍にする入力である。入力の SHA-256 はそれぞれ `988e87084b1f3b9637a7021322012ca935f759c6c76a2feed228fad1b4d49cbf` と `8e1f16a2060b87606cd1151aa15e0714fe5c7ed8bcef3add5d5c52775b7c3a04` だった。

各回のコマンドは、`env -u PEG_HS -u GHCRTS LIBPEGHS=<版の lib/shared/libpeghs.dylib> /usr/bin/time -l ./emet-fix check <chain|pair>.emet` である。表の値は `maximum resident set size` をバイトで記録した。`LIBPEGHS` に指定したライブラリの SHA-256 は、旧版が `384e5256654ebcfecbc45fda64dcf6ecb2b6665a732669311500cbb9d81e4641`、新版が `ba463e62dca535cf2465bed2985a4fbd296b8ebf0d9b6f4ed4f579ae2ad34055` だった。

## 結果

| 入力 | `libpeghs` | 1 回目 | 2 回目 | 3 回目 | 1,000,000,000 バイト以内 |
| --- | --- | ---: | ---: | ---: | --- |
| 1600 段 | `758ba17` | 1,130,921,984 | 1,790,279,680 | 1,621,065,728 | いいえ |
| 1600 段 | `b4d5179` | 740,704,256 | 736,313,344 | 739,885,056 | はい |
| 60 回 | `758ba17` | 380,731,392 | 381,747,200 | 366,231,552 | はい |
| 60 回 | `b4d5179` | 311,033,856 | 311,607,296 | 311,312,384 | はい |

12 回とも終了コードは 0 だった。1600 段の入力で新版の最大値は 740,704,256 バイトで、Emet [ADR 0176](../adr/0176-sync-peg-hs-b4d5179.md) の A1 の上限より 259,295,744 バイト小さい。
