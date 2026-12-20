# Lean の依存関係: `mcore-ir` 形式モデル（Emet [ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）

- 調べたコミット: この文書を含むコミット（親は `c4dc334`）
- Lean: `Lean (version 4.7.0, aarch64-apple-darwin, commit 6fce8f7d5cd1, Release)`
- 範囲: `formal/McoreIr.lean` の全 35 定理（[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md) の `HostCall` 同期後）
- 更新した日付: 2026-12-20

この文書は、`formal/McoreIr.lean` が定義する 35 定理と Lean の標準公理の依存関係を記録する。
[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md) により、`v2KnownFlagsMask` の `255`（`0x00FF`）化、`ExprNode.hostCallNode`（タグ `33`）、および `validHostCallFlag` の定理群を追加した後の実際の依存関係である。
`lean formal/McoreIr.lean` は、誤りも警告も出さずに終了コード `0` で受理する。

## 公理の一覧

新しい公理は追加していない。
すべての定理は、Lean の標準公理だけに依存し、`sorryAx` に依存しない。

| 公理 | 概要 | なぜ必要か | 由来 | 依存する定理の数 |
| --- | --- | --- | --- | --- |
| `propext` | 命題外延性 | `simp` が命題や等式を書き換えるときに入る | Lean 標準 | 31 |
| `Quot.sound` | 商型の健全性 | `simp` の書き換えや `omega`、`decide` 系補題の展開から入る | Lean 標準 | 25 |
| `Classical.choice` | 古典的選択公理 | `omega` による線形算術の証明手続きが入れる | Lean 標準 | 15 |

公理を一切使わない定理は次の 4 つである（`decodeExprFuel_zero_rejects`、`handlerKind_tag_roundtrip`、`v2_valTypeTag_8_valid`、`v2_valTypeTag_9_rejected`）。

## モジュールの依存図

`formal/McoreIr.lean` は他の `formal/*.lean` モジュールを `import` しない単独モジュールである。
そのため、モジュール間の依存辺は無い。

```mermaid
flowchart TB
  mcore["formal/McoreIr.lean（35 定理）"]
```

## `formal/McoreIr.lean`

### 目的

`formal/McoreIr.lean` は、`src/compiler/mcore_ir.rs` のバイナリ `mcore-ir v1/v2`（`MCOR`）符号化、`MCORE_MAX_EXPR_DEPTH = 4096` の復号停止性、および `src/effects.rs` の `HandlerKind` 分類の網羅性と一意性をモデル化する（ファイルの先頭コメントおよび [formal-verification-models.md](research/formal-verification-models.md)）。
[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md) により、v2 既知フラグマスク `0x00FF`（`255`）、`HostCall`（タグ `33`、フラグ `0x0080`）、および未割り当てタグ `30..=32` の拒否を含む仕様へ同期した。

### 結論の定理

範囲内の他の定理から使われない定理は 31 個である。
以下、節ごとにまとめる。

- ZigZag 往復（[ADR 0016](adr/0016-emit-binary-mcore-ir.md)）: `zigzag_roundtrip`（33 行）、`zigzag_encode_decode`（45 行）は、`zigzagEncode` と `zigzagDecode` の両方向の往復単射を示す。
- 有界 LEB128 往復（[ADR 0016](adr/0016-emit-binary-mcore-ir.md)）: `uleb128_roundtrip`（146 行）は、`2^64` 未満の自然数が 10 バイト以内に符号化でき、そのまま復号できることを示す。
- 式復号の深さ上限（[ADR 0016](adr/0016-emit-binary-mcore-ir.md)、[ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）: `decodeExprFuel_zero_rejects`（308 行）は燃料 `0` での即時拒否を、`mcoreIr_depth_4096_bounded`（472 行）は初期燃料 `4096` 下での復号結果の深さ上限 `4096` を示す。
- ハンドラ分類（[ADR 0017](adr/0017-full-language-mcore-ir-lowering-and-package-build.md)）: `handlerKind_tag_roundtrip`（502 行）はタグ `0`、`1`、`2` の往復を、`handlerKind_exhaustive`（543 行）と `handlerKind_unique`（551 行）は分類の網羅性と一意性を示す。
- ヘッダフラグ境界（[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0109](adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）: `v1_flags_must_be_zero`（572 行）、`v2_flags_within_known_mask`（578 行、`flags ≤ 255`）、`invalid_v2_flags_rejected`（584 行、`255 < flags`）、および `unsupported_schema_version_rejected`（616 行）はスキーマバージョンと既知フラグマスクの境界を示す。
- `HostCall` ガードと未割り当てタグ（[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）: `hostCall_requires_v2_and_flag`（593 行）は `validHostCallFlag` が真のとき `ver = 2` かつ `0x0080` ビットが立つことを、`v1_rejects_hostCall_flag`（599 行）は v1 での拒否を、`unassigned_tags_30_to_32_rejected`（603 行）はタグ `30..=32` の拒否を、`hostCall_zero_args_decode`（612 行）は引数 0 個の `HostCall` 復号を示す。
- `ValType` タグ境界（[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0113](adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)）: `v1_valTypeTag_bounded`（626 行）、`v2_valTypeTag_bounded`（630 行）、`invalid_v1_valTypeTag_rejected`（634 行）、`invalid_v2_valTypeTag_rejected`（639 行）、`v2_valTypeTag_8_valid`（644 行）、および `v2_valTypeTag_9_rejected`（647 行）は v1（`0..=3`）と v2（`0..=8`）の境界を示す。
- `PrimOp` タグ境界（[ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0109](adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)）: `v1_primOpTag_bounded`（654 行）、`v2_primOpTag_bounded`（658 行）、`invalid_v1_primOpTag_rejected`（662 行）、および `invalid_v2_primOpTag_rejected`（667 行）は v1（`0..=13`）と v2（`0..=65`）の境界を示す。
- `InlineHint`、`BigIntLit`、および v2 葉タグ（[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0109](adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)）: `inlineHintTag_bounded`（676 行）、`invalid_inlineHintTag_rejected`（680 行）、`bigIntWords_bounded`（689 行）、`bigIntWords_overflow_rejected`（694 行）、および `mcoreIrV2_leaf_tags_depth_one`（700 行）は各境界と葉ノード復号を示す。

### 補題

範囲内の他の定理の証明に使われる補題は 4 つである。

| 補題 | 命題 | 使われる先 | 行 |
| --- | --- | --- | --- |
| `uleb128EncodeAux_some_of_lt` | `0 < fuel` かつ `n < 128 ^ fuel` なら `uleb128EncodeAux fuel n` が成功する | `uleb128_roundtrip` | 95 |
| `uleb128Aux_roundtrip` | `uleb128EncodeAux fuel n = some bytes` なら `uleb128DecodeAux fuel (bytes ++ tail) = some (n, tail)` | `uleb128_roundtrip` | 117 |
| `decodeExprListAux_depth_le` | 要素復号器が深さ `k` 以下を保つなら、リスト復号結果の最大深さも `k` 以下である | `decodeExprFuel_depth_le` | 205 |
| `decodeExprFuel_depth_le` | `decodeExprFuel fuel tokens = some (node, rem)` なら `node.depth ≤ fuel`（タグ `0..=29` および `33` を含む） | `mcoreIr_depth_4096_bounded` | 313 |

### 定理の図

実線は定理から定理への直接の参照、点線は依存先を経由せずに公理を最初に持ち込む定理への公理依存を示す。
実線をたどった先の定理も、同じ公理に依存する。
`sorry` に感染した定理は無いため、`classDef sorry` は使用していない。

```mermaid
flowchart TB
  subgraph axioms["公理"]
    propext["propext"]
    choice["Classical.choice"]
    quot["Quot.sound"]
  end
  zz1["zigzag_roundtrip"]
  zz2["zigzag_encode_decode"]
  uenc["uleb128EncodeAux_some_of_lt"]
  uaux["uleb128Aux_roundtrip"]
  urt["uleb128_roundtrip"]
  dlaux["decodeExprListAux_depth_le"]
  dz["decodeExprFuel_zero_rejects"]
  dfle["decodeExprFuel_depth_le"]
  d4096["mcoreIr_depth_4096_bounded"]
  hkt["handlerKind_tag_roundtrip"]
  hke["handlerKind_exhaustive"]
  hku["handlerKind_unique"]
  v1f["v1_flags_must_be_zero"]
  v2f["v2_flags_within_known_mask"]
  iv2f["invalid_v2_flags_rejected"]
  hcr["hostCall_requires_v2_and_flag"]
  v1hc["v1_rejects_hostCall_flag"]
  u30["unassigned_tags_30_to_32_rejected"]
  hc0["hostCall_zero_args_decode"]
  usv["unsupported_schema_version_rejected"]
  v1vt["v1_valTypeTag_bounded"]
  v2vt["v2_valTypeTag_bounded"]
  iv1vt["invalid_v1_valTypeTag_rejected"]
  iv2vt["invalid_v2_valTypeTag_rejected"]
  vt8["v2_valTypeTag_8_valid"]
  vt9["v2_valTypeTag_9_rejected"]
  v1po["v1_primOpTag_bounded"]
  v2po["v2_primOpTag_bounded"]
  iv1po["invalid_v1_primOpTag_rejected"]
  iv2po["invalid_v2_primOpTag_rejected"]
  ihb["inlineHintTag_bounded"]
  iih["invalid_inlineHintTag_rejected"]
  bib["bigIntWords_bounded"]
  bio["bigIntWords_overflow_rejected"]
  v2leaf["mcoreIrV2_leaf_tags_depth_one"]
  uenc --> urt
  uaux --> urt
  dlaux --> dfle
  dfle --> d4096
  propext -.-> zz1
  choice -.-> zz1
  quot -.-> zz1
  propext -.-> zz2
  choice -.-> zz2
  quot -.-> zz2
  propext -.-> uenc
  choice -.-> uenc
  quot -.-> uenc
  propext -.-> uaux
  choice -.-> uaux
  quot -.-> uaux
  propext -.-> dlaux
  choice -.-> dlaux
  quot -.-> dlaux
  propext -.-> hke
  propext -.-> hku
  propext -.-> v1f
  quot -.-> v1f
  propext -.-> v2f
  quot -.-> v2f
  propext -.-> iv2f
  choice -.-> iv2f
  quot -.-> iv2f
  propext -.-> hcr
  quot -.-> hcr
  propext -.-> v1hc
  propext -.-> u30
  quot -.-> u30
  propext -.-> hc0
  propext -.-> usv
  quot -.-> usv
  propext -.-> v1vt
  quot -.-> v1vt
  propext -.-> v2vt
  quot -.-> v2vt
  propext -.-> iv1vt
  choice -.-> iv1vt
  quot -.-> iv1vt
  propext -.-> iv2vt
  choice -.-> iv2vt
  quot -.-> iv2vt
  propext -.-> v1po
  quot -.-> v1po
  propext -.-> v2po
  quot -.-> v2po
  propext -.-> iv1po
  choice -.-> iv1po
  quot -.-> iv1po
  propext -.-> iv2po
  choice -.-> iv2po
  quot -.-> iv2po
  propext -.-> ihb
  propext -.-> iih
  choice -.-> iih
  quot -.-> iih
  propext -.-> bib
  propext -.-> bio
  choice -.-> bio
  quot -.-> bio
  propext -.-> v2leaf
  quot -.-> v2leaf
```

## `sorry` の位置と感染

`formal/McoreIr.lean` の中に `sorry` および `admit` は無い。
`sorryAx` に依存する定理も無い（全 35 定理を Lean 4.7.0 の `CollectAxioms.collect` で確認した）。

## 未確認の範囲

無い。
`lean formal/McoreIr.lean` および全 35 定理の公理依存抽出を Lean 4.7.0 で実行した。
