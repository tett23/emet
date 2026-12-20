# ADR 0130: `formal/McoreIr.lean` と仕様文書の `HostCall`（`0x0080` / `0x00FF` / タグ `33`）同期

Status: accepted-pending

## 文脈

[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md) の実装コミット `1b3f4902302222495f339204ef6c39bf122d36fc` により、`src/compiler/mcore_ir.rs` に `MCORE_BIN_FLAG_HOST_CALL_V2`（`0x0080`）と `FrontendExpr::HostCall`（タグ `33`）が追加され、`MCORE_BIN_KNOWN_FLAGS_V2` は `0x00FF`（`255`）へ拡張された。
しかし、その変更時に `formal/McoreIr.lean`、`docs/specifications.md` の該当 3 箇所、`docs/research/formal-verification-models.md`、および `tests/adr0027.rs` のモデル検証アサーションは更新されなかった。

[ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md)（37 行目、60 行目）はこの食い違いを既存ズレとして記録し、別作業へ切り出した。
本 ADR は、[ADR 0109](0109-mcore-ir-mimoid-v2-primops-and-flags.md) および [ADR 0113](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md) の前例に従い、Lean 4 形式モデル、仕様書、形式検証調査文書、および `tests/adr0027.rs` を現在の `src/compiler/mcore_ir.rs` の実装へ同期させる方針を定める。

## 調査した事項

`tett23/emet`（`145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`）で `0x007F`、`0x00FF`、`v2KnownFlagsMask`、および `HostCall` を検索し、各ファイルを確認した結果は次のとおりである。

### 1. 実装（`src/compiler/mcore_ir.rs`）の現状

- `src/compiler/mcore_ir.rs:30-38`: `MCORE_BIN_FLAG_HOST_CALL_V2: u16 = 0x0080` を定義し、`MCORE_BIN_KNOWN_FLAGS_V2` に含めている（合計 `0x00FF` = `255`）。
- `src/compiler/mcore_ir.rs:943,968-970`: `effective_binary_header` が `expr_has_host_call_v2(&f.body)`（2702 から 2704 行目）に応じて `MCORE_BIN_FLAG_HOST_CALL_V2` を立てる。
- `src/compiler/mcore_ir.rs:1279-1285`: v2 ヘッダ検証は `(flags & !MCORE_BIN_KNOWN_FLAGS_V2) != 0` を `E09004` で拒否する。
- `src/compiler/mcore_ir.rs:4499-4531`: `decode_expr` はタグ `33`（`FrontendExpr::HostCall`）を受理する。`version < 2` または `(flags & MCORE_BIN_FLAG_HOST_CALL_V2) == 0` の場合は `E09006` で拒否し、引数列 `args` は `LetRec` と同様にフレームスタックで反復復号して深度上限 `4096` の制約下へ置く。タグ `30..=32` は未割り当てであり `unknown FrontendExpr tag` として拒否される（4532 から 4535 行目）。
- `src/compiler/mcore_ir.rs:3288-3304,3464-3475,3477-3559`: `decode_val_type`（`v1: 0..=3`、`v2: 0..=8`）、`decode_inline_hint`（`0..=3`）、および `decode_prim_op`（`v1: 0..=13`、`v2: 0..=65`）は既存の `formal/McoreIr.lean` と一致している。

### 2. 形式モデル、文書、およびテストの乖離

- `formal/McoreIr.lean:538-539`: `v2KnownFlagsMask : Nat := 127`（`0x007F`）のまま残っている。`v2_flags_within_known_mask`（551 から 555 行目）と `invalid_v2_flags_rejected`（557 から 560 行目）も `127` を境界にしている。
- `formal/McoreIr.lean:161-188,238-294,420-442`: `ExprNode` と `decodeExprFuel` はタグ `0..=29` のみをモデル化し、タグ `33`（`HostCall`）および `0x0080` フラグ条件を含まない。
- `docs/specifications.md:422-423`: バイナリヘッダ説明が `flags & !0x007F == 0` と `最大 0x007F` のまま残っており、式ノード一覧に `HostCall`（タグ `33`、`0x0080`）が記載されていない。一方、同じ文書の 440 行目（[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md) の説明）は `MCORE_BIN_FLAG_HOST_CALL_V2`（`0x0080`、既知フラグマスク `0x00FF`）および `FrontendExpr::HostCall`（タグ `33`）を記載しており、文書内で矛盾している。
- `docs/specifications.md:448`: 形式検証節が `マスク 127、0x007F` と `タグ 0..=29` のまま残っている。
- `docs/research/formal-verification-models.md:132-135`: `validHeaderFlags` が `flags <= 31`（`0x001F`）、`validValTypeTag` / `validPrimOpTag` が `ValType 0..=5` および `PrimOp 0..=58`、`decodeExprFuel` が `タグ 0..=29` の古い記述のまま残っている。
- `tests/adr0027.rs`: 180 行目と 192 行目は既に `0x0080` と `0x00FF` を検証しているが、695 行目と 715 行目は `formal/McoreIr.lean` の `127` を、943 行目は `docs/specifications.md` の `0x007F` を、949 から 950 行目は `docs/research/formal-verification-models.md` の `flags <= 31` と `0x001F` を固定で要求している。`tests/adr0123.rs:553-554` は `0x0080` と `0x00FF` を検証している。

なお、検証環境には `lean` と `lake` が導入済みであり、`lean-toolchain` は `leanprover/lean4:v4.7.0` を指定している。

## 実装すること

### 1. `formal/McoreIr.lean` の更新

- `v2KnownFlagsMask` を `127` から `255`（`0x00FF`）へ更新する。
- `v2_flags_within_known_mask` の結論を `flags ≤ 255` へ、`invalid_v2_flags_rejected` の仮定を `255 < flags` へ更新する。
- `ExprNode` に `hostCallNode (args : List ExprNode)` を追加し、`ExprNode.depth` で `1 + ExprNode.listDepth args` を返す。
- `decodeExprFuel` に `tag = 33` の分岐を追加し、`LetRec` と同様に `decodeExprListAux (decodeExprFuel fuel) count rest` で引数列を復号する（タグ `30..=32` は引き続き拒否する）。あわせて `decodeExprFuel_depth_le` の証明を拡張する。
- `validHostCallFlag (ver flags : Nat) : Bool`（`ver == 2 && (flags / 128) % 2 == 1`）を追加し、`src/compiler/mcore_ir.rs:4500-4502` に対応する `hostCall_requires_v2_and_flag` および `v1_rejects_hostCall_flag` を証明する。
- 先頭コメント（10 から 13 行目）、`decodeExprFuel` の doc コメント（234 から 237 行目）、および `v2KnownFlagsMask` の doc コメント（538 行目）を更新する。既存の公開定理名（`validHeaderFlags`、`v2_flags_within_known_mask`、`invalid_v2_flags_rejected` 等）は維持する。

### 2. 文書とテストの同期

- `docs/specifications.md` の 422 行目、423 行目、および 448 行目を更新し、`0x00FF`（`255`）、`MCORE_BIN_FLAG_HOST_CALL_V2`（`0x0080`）、および `HostCall`（タグ `33`、タグ `30..=32` は未割り当て）へ統一し、本 ADR へのリンクを追記する。
- `docs/research/formal-verification-models.md` の 132 から 135 行目を現在の実装および `formal/McoreIr.lean`（`flags <= 255`、`0x00FF`、`ValType 0..=8`、`PrimOp 0..=65`、`HostCall` タグ `33`）に合わせて更新する。
- `tests/adr0027.rs` の 695 行目、715 行目、943 行目、および 949 から 950 行目を更新し、`255` / `0x00FF`、`tag = 33`、および `validHostCallFlag` の存在を検証する。

## 実装しないこと

- `src/compiler/mcore_ir.rs` のワイヤ形式やフラグ値、タグ番号の変更は行わない。
- `tests/adr0123.rs` の既存アサーションは既に `0x0080` と `0x00FF` と一致しているため変更しない。
- `formal/McoreIr.lean` 以外の Lean モデルや TLA+ 仕様の変更は行わない。

## 型とデータ構造

`formal/McoreIr.lean` に追加および変更する定義は次のとおりである。

```lean
inductive ExprNode where
  -- 既存バリアントを維持
  | hostCallNode (args : List ExprNode)
  deriving Repr

/-- Known v2 flag mask (`0x00FF = 255`). -/
def v2KnownFlagsMask : Nat := 255

/-- Models `HostCall` (tag `33`) header guard: `version >= 2 && (flags & 0x0080) != 0`. -/
def validHostCallFlag (ver flags : Nat) : Bool :=
  (ver == 2) && ((flags / 128) % 2 == 1)
```

## 不変条件

- I1: `formal/McoreIr.lean` は `sorry` および `admit` を含まず、`v2KnownFlagsMask = 255` の下で `validHeaderFlags 2 flags = true` が `flags ≤ 255` を含意し、`255 < flags` では `false` を返す。
- I2: `formal/McoreIr.lean` の `decodeExprFuel` はタグ `33`（`HostCall`）を `decodeExprListAux` で引数列ごと復号して深度上限 `4096` 以下を保ち、未割り当てタグ `30..=32` は `none` を返す。
- I3: `validHostCallFlag ver flags = true` は `ver = 2` かつ `0x0080` ビットが立っている場合のみ真となり、`ver = 1` では常に `false` を返す。
- I4: `docs/specifications.md`、`docs/research/formal-verification-models.md`、および `tests/adr0027.rs` がすべて `0x00FF`（`255`）および `HostCall` タグ `33` で `src/compiler/mcore_ir.rs` と一致し、古い `0x007F` / `127` / `0x001F` / `31` の規定記述が残らない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `validHeaderFlags 2 255` および `validHeaderFlags 2 256` | `255` は `true`、`256` は `false` | I1 |
| `validHeaderFlags 1 128` | `false`（v1 は `flags = 0` のみ） | I1 |
| `decodeExprFuel 4096 (33 :: 0 :: rest)`（引数 0 個の `HostCall`） | `some (.hostCallNode [], rest)` かつ `depth = 1 ≤ 4096` | I2 |
| `decodeExprFuel fuel (30 :: rest)`、`31`、`32` | いずれも `none` | I2 |
| `validHostCallFlag 2 128`、`validHostCallFlag 2 127`、`validHostCallFlag 1 128` | それぞれ `true`、`false`、`false` | I3 |
| `docs/specifications.md:422-423,440,448` と `docs/research/formal-verification-models.md:132-135` | すべて `0x00FF`（`255`）およびタグ `33` と整合する | I4 |

## 受けいれ条件

- A1: `lean formal/McoreIr.lean` が終了コード `0` で通過し、`sorry` / `admit` を含まない。
- A2: `tests/adr0027.rs` の更新済みテスト（`adr0027_i4_formal_mcore_ir_v2_mask_31_and_tag_29_termination_without_sorry` および `adr0038_a3_adr0027_a3_docs_specifications_formal_table_and_readme_synced`）が通過する。
- A3: `docs/specifications.md` と `docs/research/formal-verification-models.md` から古い `0x007F` / `127` / `0x001F` / `31` の現行仕様記述が解消されている。
- A4: `adr-guard links`、`adr-guard check-status`、`adr-guard check-numbers`、および `bash scripts/ci/check-docs-links.sh` が通過する。

## テスト設計

- `lean formal/McoreIr.lean` を実行し、`I1`、`I2`、`I3` の定理群が `sorry` / `admit` なしで型検査を通過することを確認する（`A1`）。
- `cargo test --locked --test adr0027` を実行し、`I4` および `A2` のアサーションが通過することを確認する。
- `git grep -n "0x007F\|0x001F\|flags <= 31\|flags ≤ 127\|127 < flags" formal/ docs/specifications.md docs/research/formal-verification-models.md` を実行し、現行仕様としての旧マスク表記が残っていないことを確認する（`A3`）。

## トレードオフ

`formal/McoreIr.lean` で `v2KnownFlagsMask` だけを `255` へ書き換え、タグ `33` を未モデル化のまま残す案は、`docs/specifications.md:448` と `src/compiler/mcore_ir.rs:4499-4531` の食い違いを残すため採らない。
`tests/adr0027.rs` のテスト関数名（`adr0027_i4_formal_mcore_ir_v2_mask_31_and_tag_29_termination_without_sorry` 等）は過去の [ADR 0109](0109-mcore-ir-mimoid-v2-primops-and-flags.md) および [ADR 0113](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md) と同様に維持し、差分の最小化と履歴追跡性を優先する。

## 参考文献

- [ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md)
- [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md)
- [ADR 0109](0109-mcore-ir-mimoid-v2-primops-and-flags.md)
- [ADR 0113](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)
- [ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)
- [ADR 0126](0126-mimoid-macho-data-segment-and-stack-sync.md)
- `tett23/emet` `145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`: `src/compiler/mcore_ir.rs:30-38,943,968-970,1279-1285,2702-2704,3288-3304,3464-3475,3477-3559,4499-4535`、`formal/McoreIr.lean:10-13,161-188,234-294,420-442,538-560`、`docs/specifications.md:422-423,440,448`、`docs/research/formal-verification-models.md:132-135`、`tests/adr0027.rs:180,192,695,715,943,949-950`、`tests/adr0123.rs:553-554`
