# `textDocument/inlayHint` の応答時間の記録

- **日付**: `2026-12-15`
- **測ったコミット**: `c46d84164e2989e685232c665efe8293615c8fe8`（[Emet ADR 0080](../adr/0080-inlay-type-hints-for-local-binders.md) の実装）
- **実行環境**: `Darwin 27.0.0 arm64`（`uname -mrs`）、論理 CPU `10`。ほかの作業が並んで動いており、測る直前の CPU の空きは `5.85%` だった（`top -l 2 -n 0`）。
- **バイナリ**: `cargo build --release --locked --bin emet` で作った `emet`（`EMET_BIN` で渡した）。

## 測り方

[Emet ADR 0080](../adr/0080-inlay-type-hints-for-local-binders.md) のテスト設計のとおり、予算の計測（[ADR 0030](../adr/0030-lsp-and-ci-performance-budgets.md)）と同じ文書と回数で測った。
`sh scripts/bench/lsp-budget.sh inlayHint` は、`tests/fixtures/lsp_bench_202.emet` を開いた言語サーバーに、文書の全体（`0:0` から `202:0`）の `textDocument/inlayHint` を、ウォームアップの `3` 回の後に `15` 回送り、応答までの時間の中央値をミリ秒で出す。
`syntax-error` を付けると、102 行目に構文エラーを一つ持つ同じ文書（`tests/fixtures/lsp_bench_202_syntax_error.txt`）で測る。

この文書は `where` も `case` も持たないので、ヒントは返らない。
したがって、この値は構文木を一度歩き、空の配列を返すまでの時間である。

## 結果

| 操作 | 文書 | 中央値 (ms) |
| --- | --- | --- |
| `inlayHint` | `lsp_bench_202.emet` | `0.026` |
| `inlayHint` | `lsp_bench_202.emet`（2 回目） | `0.019` |
| `inlayHint` | `lsp_bench_202_syntax_error.txt` | `0.129` |
| `hover`（比べるため） | `lsp_bench_202.emet` | `0.026` |
| `hover`（比べるため、2 回目） | `lsp_bench_202.emet` | `0.837` |

`inlayHint` の応答時間は予算に含めない（[Emet ADR 0080](../adr/0080-inlay-type-hints-for-local-binders.md) の「実装しないこと」）。
値は、予算の四つの操作の上限 `16` ms（[docs/budgets.md](../budgets.md)）を大きく下回った。
CPU が混んでいたので、`hover` の 2 回の値の差のように、測るたびに揺れる。
