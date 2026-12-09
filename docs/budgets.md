# 性能予算

この文書は、`emet` の性能予算の一覧を定める。
どの予算も [ADR 0030](adr/0030-lsp-and-ci-performance-budgets.md) で定めたしきい値であり、`bin/budget-check` がこの表を読んで自動計測および超過の監視を行う。

| 名前 | 指標と単位 | 比較 | 値 | 計測のコマンド | ADR |
| --- | --- | --- | --- | --- | --- |
| `LSP didChange 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh didChange` | `ADR 0030 A1` |
| `LSP semanticTokens/full 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh semanticTokens` | `ADR 0030 A1` |
| `LSP hover 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh hover` | `ADR 0030 A1` |
| `LSP completion 応答時間` | `中央値 (ms)` | `<=` | `16` | `sh scripts/bench/lsp-budget.sh completion` | `ADR 0030 A1` |
| `プルリクエスト CI 所要時間` | `直近 20 件の第 95 百分位 (秒)` | `<=` | `300` | `sh scripts/ci/ci-latency.sh p95` | `ADR 0030 A2` |
