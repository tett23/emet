# 性能予算

この文書は、`emet` の性能予算の一覧を定める。
どの予算も、表の「ADR」の列の ADR で定めたしきい値である。`bin/budget-check` がこの表を読んで自動計測および超過の監視を行う。
「プルリクエスト CI 所要時間」の行は、同じしきい値を受けいれ条件に持つ [ADR 0060](adr/0060-remove-redundant-host-builds-from-ci.md) の A4 と [ADR 0065](adr/0065-shorten-pr-ci-critical-path-jobs.md) の A8 も確かめる。

| 名前 | 指標と単位 | 比較 | 値 | 計測のコマンド | ADR |
| --- | --- | --- | --- | --- | --- |
| `LSP didChange 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh didChange` | `ADR 0030 A1` |
| `LSP semanticTokens/full 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh semanticTokens` | `ADR 0030 A1` |
| `LSP hover 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh hover` | `ADR 0030 A1` |
| `LSP completion 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh completion` | `ADR 0030 A1` |
| `プルリクエスト CI 所要時間` | `直近 20 件の第 95 百分位 (秒)` | `<=` | `300` | `sh scripts/ci/ci-latency.sh p95` | `ADR 0030 A2`、`ADR 0060 A4`、`ADR 0065 A8` |
| `テストの skip 件数` | `件` | `<=` | `0` | `sh scripts/ci/test-skip-count.sh` | `ADR 0102 A1` |
| `emet check の標準ライブラリのモジュールのほかの解析の回数` | `回` | `<=` | `2` | `sh scripts/bench/check-parse-count.sh` | `ADR 0138 A1` |
| `1600 段の emet check の最大常駐メモリー` | `バイト` | `<=` | `1000000000` | `sh scripts/bench/check-memory.sh` | `ADR 0176 A1` |
| `約 2000 ビットの整数の積の命令数` | `命令` | `<=` | `14000` | `sh scripts/bench/numeric-insns.sh mul` | `ADR 0158 A5` |
| `約 4000 ビットを約 2000 ビットで割る命令数` | `命令` | `<=` | `40000` | `sh scripts/bench/numeric-insns.sh div` | `ADR 0158 A5` |
| `約 4000 ビットの整数の 10 進の表示の命令数` | `命令` | `<=` | `120000` | `sh scripts/bench/numeric-insns.sh show` | `ADR 0158 A5` |
| `約 4000 ビットの最大公約数の命令数` | `命令` | `<=` | `13000000` | `sh scripts/bench/numeric-insns.sh gcd` | `ADR 0158 A5` |
| `整数の積の命令数の、1024 語から 2048 語への増えかた` | `倍` | `<=` | `3.3` | `sh scripts/bench/numeric-insns.sh mul-growth` | `ADR 0158 A5` |
| `整数の商の命令数の、1024 語から 2048 語への増えかた` | `倍` | `<=` | `3.7` | `sh scripts/bench/numeric-insns.sh div-growth` | `ADR 0158 A5` |
| `整数の表示の命令数の、1024 語から 2048 語への増えかた` | `倍` | `<=` | `3.7` | `sh scripts/bench/numeric-insns.sh show-growth` | `ADR 0158 A5` |

「整数の」で始まるか「ビット」を含む名前の行は、`src/numeric.rs` だけを最適化してビルドし、計算 1 回の命令数を測る（[ADR 0158](adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md)）。
macOS では `proc_pid_rusage`、ほかでは `valgrind` で測る。
