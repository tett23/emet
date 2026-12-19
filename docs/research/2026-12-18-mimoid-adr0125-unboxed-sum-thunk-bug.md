# `mimoid ADR 0125` 非ボックス和・タプルパターン照合のサンク未強制バグ調査（2026-12-18）

## 概要

本調査の問いは、`mimoid` `ADR 0129`（`9eecb7d89cf8123265b983f63cc13548e9079f64`）を取り込んだ `emet` `.worktrees/impl-adr-0071-v2` の `Emet.mcor`（`peg-hs 7b924e0` + `mimoid-hs 9eecb7d`）実行時に、`Peg__Runtime__Internal__lam5465` 内で `SIGSEGV (EXC_BAD_ACCESS at 0x5)` が発生する原因を特定することである。

調査の結果、原因は `emet` 側や `mimoid ADR 0129` ではなく、`mimoid ADR 0125`（`e6ae7f7`）で導入された `languages/haskell/src/lower.rs:2887-2889`（`Pat::Con`）の健全性バグと確定した。同箇所が `_UTuple*` / `_USum*` のパターン照合で `force(var(v))` を省略する一方、`build_unboxed_con`（`lower.rs:1536-1551`）がネストした非リフト値（`_USum3_0` 内の `_UTuple2`）を `LetThunk` に包んで格納するため、パターン照合の `LoadTag` が `TAG_THUNK`（`0x54484e4b`）を読み出して不一致となり、`default: None` のフォールバック値 `BoxInt(0)`（`0x1`）が返って後続でデリファレンスされていた。

このバグは `ADR 0129` 直前コミット `c2967d2` でも同一箇所で再現し、`mimoid` 単体の最小 Haskell テストでも再現した。また、`Pat::Con` のスクルティニに `Force` を補った検証では、最小テスト（Wasm32 / AArch64 Native）および `Emet.mcor` の全 1,337 入力がエラーなしで完走することを確認した。

## 範囲と方法

調査対象は `mimoid` `9eecb7d89cf8123265b983f63cc13548e9079f64`（および `ADR 0129` 直前の `c2967d2`）の `languages/haskell/src/lower.rs`、`crates/mimoid-ir/src/mcore.rs`、`languages/haskell/tests/adr0125.rs`、ならびに `emet` `.worktrees/impl-adr-0071-v2` の `Emet.mcor` 実行経路である。

調査方法は macOS クラッシュレポート（`.ips`）のバックトレース解析、`__mimoid_apply1` 戻り値トレース（`repro_dbg`）、`c2967d2` でのバイセクト、最小 Haskell テストによる再現、および `Force` 補完パッチによる全 1,337 入力の完走検証である。

```mermaid
flowchart TD
  Fmap["lam5792 (Functor P fmap): _UTuple2 生成を LetThunk _t_5791 に包む"] --> Sum["_USum3_0 (tag 0x49c77a3) へ _t_5791 を格納"]
  Sum --> Bind["lam5919 (Monad P >>=): _UTuple2 と Case 照合 (Force なし)"]
  Bind --> TagFail["LoadTag が TAG_THUNK (0x54484e4b) != 50305942 で不一致"]
  TagFail --> Fallback["default: None のフォールバックへ分岐し BoxInt(0) = 0x1 を返却"]
  Fallback --> Propagate["lam3632 -> lam3664 -> lam5465 へ 0x1 が伝播"]
  Propagate --> Crash["lam5465+1532: ldrsw x13, [x24, #0x4] (x24=0x1) -> SIGSEGV at 0x5"]
  Fix["lower.rs:2887-2889 で常に force(var(v))"] -. "最小テスト・Emet.mcor 1,337/1,337 完走" .-> OK["正常動作"]
```

## 詳細

| 観点 | 確認した事実 | 根拠 | 備考 |
| --- | --- | --- | --- |
| 直接原因（主因） | `Pat::Con` が `_UTuple*` / `_USum*` のスクルティニのみ `force(var(v))` を省略して `var(v)` をそのまま渡す。`TAG_THUNK` が渡ると `Case` のタグ比較が失敗し、`default: None` のフォールバック（`ConstInt 0; BoxInt; Return` = `0x1`）が返る。 | `mimoid` `languages/haskell/src/lower.rs:2887-2889`（`e6ae7f7`）、`mssa.ir:36060-36085` | `emet` 側 `parser_backend.rs:193-275` は呼出後に動くため無関係 |
| 誘因（サンク生成） | `build_unboxed_con` が全フィールドに `self.delay(f, &mut binds)` を呼び、`is_strict_scalar_or_unlifted` が `_UTuple*` / `_USum*` の `MakeCon` を厳格判定しないため、`_USum3_0` の内側にある `_UTuple2` フィールドが `LetThunk` に包まれる。 | `mimoid` `languages/haskell/src/lower.rs:1308-1342, 1536-1551`、`mcore.ir:926, 1076` | `lam5792` と `lam5389` の双方で確認 |
| 既存テストの抜け | `adr0125_i3_unboxed_tuple_and_sum_fusion` はインライン化により `_UTuple` / `_USum` 自体が消去されるケースのみを検査しており、`NOINLINE` やクロージャ経由でネストした和・タプルを受け渡す経路が未検査だった。 | `mimoid` `languages/haskell/tests/adr0125.rs:198-253` | 新規テスト追加で再現・回帰防止が可能 |
| 修正方針と最適化 | (1) `Pat::Con` の `_UTuple` / `_USum` 特例を廃止し、常に `let scrut = force(var(v));` とする。(2) `build_unboxed_con` と `is_strict_scalar_or_unlifted` で非リフト値の `_UTuple*` / `_USum*` フィールド式に `delay_strict` を使い不要サンクを防止する。 | `mimoid` `crates/mimoid-ir/src/mcore.rs:9681-9705`（`simplify_core` が既知コンストラクタの `Force` を消去） | `_UTuple` 内の持ち上げられたフィールドの遅延評価は維持する |

## 再現と検証結果

クラッシュは `adr0071` テスト（`<empty>` 実行中）および `c2967d2` で再現した。macOS クラッシュレポートおよび `repro_dbg` トレースでは、`[23377]` `Peg__Runtime__Internal__lam5792` が返した `_USum3_0`（`0x1065cfa10`）を受け取った `[23378]` `Peg__Runtime__Internal__lam5919` が `0x1` を返し、そのまま `lam3632` → `lam3664` → `lam5465+1532` へ伝播して `x24 = 0x1`（`address = 0x5`）で停止した。

`mimoid` 単体の最小再現テスト（`newtype P a = P (Int -> (# (# Int, a #) | () | () #))` の `fmap` 結果を `{-# NOINLINE #-}` 関数越しに照合し期待値 `"16\n"` を得る）を実行すると、未修正の `9eecb7d` では Wasm32・Native ともに `"0\n"` を返して失敗した。

修正検証として、まず `lower.rs:2887` を `let scrut = force(var(v));` に変更した最小再現テストを実行したところ、Wasm32 と AArch64 Native の双方で `"16\n"`（exit 0）が通過した。さらに、`9eecb7d` 上で `_UTuple*` / `_USum*` 照合 `Case` のスクルティニに `Force` を補って `Emet.mcor` を実行したところ、`<empty>`、`<valid>`、`<syntax-error>`、`<invalid-utf8-*>`、`tests/fixtures/adr0063/sources/*.emet`、および `stdlib/*.emet` の全 **1,337 / 1,337** 入力がエラーなしで完走した（exit 0）。

## 参考文献

- [P1] `tett23/mimoid` コミット `9eecb7d89cf8123265b983f63cc13548e9079f64` および `c2967d2`（`/Users/tett23/repositories/src/github.com/tett23/mimoid`）:
  - `languages/haskell/src/lower.rs:1308-1342, 1536-1551, 2887-2889`
  - `crates/mimoid-ir/src/mcore.rs:9681-9705`
  - `languages/haskell/tests/adr0125.rs:198-253`
  - コミット `e6ae7f7`（`ADR 0125` 実装）
- [P2] `tett23/emet` `.worktrees/impl-adr-0071-v2` 実行時クラッシュログ:
  - `/Users/tett23/Library/Logs/DiagnosticReports/adr0071-6290bc7aadb105a6-2026-12-18-201040.ips`
  - `src/parser_backend.rs:193-275`
