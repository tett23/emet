# [ADR 0157](../adr/0157-run-standard-functions-on-every-backend.md) 段 1: 標準ライブラリの関数を足す前と後の、大きさと時間

- **日付**: `2026-12-23`
- **変更の前**: `ab32fb5`
- **変更の後**: `ab32fb5` に、[ADR 0157](../adr/0157-run-standard-functions-on-every-backend.md) の段 1 を足した作業ツリー
- **実行環境**: `macOS 27.0`、`Apple M1 Max`、論理 CPU `10`。ほかの作業が動いていて、計測の途中の負荷平均（1 分）は `310` だった
- **バイナリ**: `cargo build --release --locked --bin emet` で、デバッグ情報を付けずに作った `emet`

## 測り方

```sh
RUNS=5 sh scripts/bench/stdlib-size.sh aarch64-apple-darwin <前の emet> <後の emet>
```

時間は、`emet build --emit wasm --target wasm32-wasip1` と `emet check` の CPU 時間（`user` と `sys` の和）を 5 回測った中央値である。
負荷が高いので、経過時間ではなく CPU 時間を記録した。
CPU 時間も負荷で揺れるので、1 秒ほどの差には意味が無い。

プログラムは、次の四つである。

| 名前 | `main` |
| --- | --- |
| `one` | `1` |
| `words` | `List.length (String.words "a b c")` |
| `insert` | `Map.size (Map.insert 1 2 Map.empty)` |
| `upper` | `Char.toUpper 'a' == 'A' ? 1 : 0` |

## 結果

| プログラム | 版 | 実行形式（バイト） | wasm（バイト） | ビルド（秒） | `emet check`（秒） |
| --- | --- | --- | --- | --- | --- |
| `one` | 前 | `49943` | `3446` | `6.21` | `7.80` |
| `one` | 後 | `49943` | `3446` | `6.61` | `6.46` |
| `words` | 前 | ビルドできない | ビルドできない | - | `6.34` |
| `words` | 後 | `49943` | `6632` | `6.77` | `7.24` |
| `insert` | 前 | ビルドできない | ビルドできない | - | `6.17` |
| `insert` | 後 | ビルドできない | ビルドできない | - | `6.11` |
| `upper` | 前 | ビルドできない | ビルドできない | - | `6.87` |
| `upper` | 後 | ビルドできない | ビルドできない | - | `7.48` |

`one` の大きさは、変更の前と同じである。
`insert` と `upper` の関数は段 2 で足すので、段 1 の後も `E09008` で止まる。
