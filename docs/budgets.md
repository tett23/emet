# 性能予算

この文書は、`emet` の性能予算の一覧を定める。
どの予算も [ADR 0030](adr/0030-lsp-and-ci-performance-budgets.md) で定めたしきい値であり、`bin/budget-check` がこの表を読んで自動計測および超過の監視を行う。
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
