# ADR 0109: Emet mcore-ir への mimoid v2 プリミティブ（PrimOp 59..=65）と MCOR v2 フラグ（0x0020 / 0x0040）の統合

Status: accepted-pending

## 文脈

Emet はバックエンドとして `tett23/mimoid` を前提としており、[ADR 0103](0103-import-haskell-modules-via-mimoid.md) により Haskell 2010 モジュールも `mimoid-hs` 経由で `MCOR` バイナリおよび Emet 独自の `FrontendCoreModule`（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)）へ変換して結合する構成を採っている。
[ADR 0108](0108-sync-mimoid-and-peg-hs-head.md) で `mimoid` を `b6314784cd68d07c44837608b78df65d9150c761` へ更新した際、`mimoid-ir` 側では Perceus 借用情報とインライン化ヒントを表す MCOR v2 フラグ（`0x0020` と `0x0040`）および `PrimOp` タグ `59..=65` が追加された。
一方で、Emet 側の `FrontendCoreModule` は依然として `0x001F` と `PrimOp` タグ `0..=58` までしか受理しないため、[src/haskell_import.rs](../../src/haskell_import.rs) が `mimoid::frontend_ir::FrontendCoreModule` の `unique_params` と `inline_hint` を強制消去する暫定回避を置いていた。

この暫定回避のままでは、`mimoid-hs` が生成した最適化メタデータが境界で失われるだけでなく、`mimoid-hs` が `PrimOp` タグ `59..=65` を出力した時点で `FrontendCoreModule::from_binary_bytes` が失敗する。
しかし、Emet 独自の IR を `mimoid::frontend_ir` の型へ直接置き換えると、Emet のコンパイラフロントエンドが `mimoid` の内部最適化表現へ結合してしまう。
そのため、Haskell モジュールを Emet 独自の `FrontendCoreModule` へ変換する境界を維持したまま、Emet の IR を Emet 内に閉じ込めつつ `mimoid` 前提の `PrimOp 59..=65` と MCOR v2 フラグ（`0x0020` / `0x0040`）を正式に統合する。

## 調査した事項

`tett23/mimoid`（`b631478`）の `crates/mimoid-ir/src/frontend_ir.rs` を確認した結果は次のとおりである。

- `MCORE_BIN_FLAG_UNIQUE_V2`（`0x0020`）および `MCORE_BIN_FLAG_INLINE_HINT_V2`（`0x0040`）が追加され、`MCORE_BIN_KNOWN_FLAGS_V2` は `0x007F` になっている（20〜28 行目）。
- `schema_version == 2` かつ `0x0020` が立つ場合、関数テーブルの `erased_params` の直後に ULEB128 長さと各パラメータインデックスが並び、`0x0040` が立つ場合はその直後に `InlineHint` の 1 バイトタグ（`0 = None`、`1 = Inlinable`、`2 = Always`、`3 = Never`）が並ぶ（1780〜1796 行目、1956〜1977 行目）。
- `PrimOp` タグ `59..=65` として `ExactIsSmall`（`59`）、`ExactSmallVal`（`60`）、`ExactFromSmall`（`61`）、`BytesCopy`（`62`）、`BytesGetU32`（`63`）、`BytesSetU32`（`64`）、および `BytesFill`（`65`）が定義されている（2927〜2933 行目、3005〜3011 行目）。

Emet 側（`impl-adr-0108` ブランチ `5f36314`）の関連箇所を確認した結果は次のとおりである。

- [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) は `MCORE_BIN_KNOWN_FLAGS_V2 = 0x001F`（28〜32 行目）、`FrontendPrimOp` はタグ `0..=58` のみ（92〜152 行目、3240〜3376 行目）を定義しており、`FrontendPrimOp` を `match` している箇所は同ファイル内の `prim_op_tag`（3240 行目）のみである。
- [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) の `expr_has_ext_v2` は `14..=47`（2556〜2562 行目）、`expr_has_mut_exc_v2` は `>= 48`（2564〜2570 行目）を判定している。
- [src/haskell_import.rs](../../src/haskell_import.rs) の 939〜946 行目は、`mimoid-hs` が生成した `mimoid::frontend_ir::FrontendCoreModule` の `to_binary_bytes()` を呼ぶ直前に全関数の `unique_params` と `inline_hint` を消去してから `FrontendCoreModule::from_binary_bytes` へ渡している。
- Emet の `FrontendFunc` 構築箇所は [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) の 2 箇所（1315 行目、1434 行目）、[tests/adr0016.rs](../../tests/adr0016.rs) の 4 箇所、[tests/adr0025.rs](../../tests/adr0025.rs) の 2 箇所、[tests/adr0027.rs](../../tests/adr0027.rs) の 8 箇所、および [tests/adr0038.rs](../../tests/adr0038.rs) の 1 箇所である。
- [tests/adr0027.rs](../../tests/adr0027.rs) は `MCORE_BIN_KNOWN_FLAGS_V2 == 0x001F`（181 行目）および `0x0020` 拒否（311〜320 行目）を検証している。
- [formal/McoreIr.lean](../../formal/McoreIr.lean) は `v2KnownFlagsMask := 31`（539 行目）および `validPrimOpTag` の `tag ≤ 58`（590〜610 行目）をモデル化しており、[docs/specifications.md](../../docs/specifications.md) の 414〜415 行目と 424 行目も同じ上限を記載している。

## 実装すること

1. **MCOR v2 フラグ `0x0020` と `0x0040` の Emet IR 統合**:
   [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) に `MCORE_BIN_FLAG_UNIQUE_V2`（`0x0020`）と `MCORE_BIN_FLAG_INLINE_HINT_V2`（`0x0040`）を追加し、`MCORE_BIN_KNOWN_FLAGS_V2` を `0x007F` へ拡張する。
   Emet 独自の列挙型 `FrontendInlineHint`（`None`、`Inlinable`、`Always`、`Never`）を定義し、`FrontendFunc` に `unique_params: BTreeSet<usize>` と `inline_hint: FrontendInlineHint` を追加する。
   `FrontendCoreModule::validate` で `unique_params` の各要素が `idx < f.params.len()` を満たすことを検証し（超過時は `E09008`）、`effective_binary_header` で `!f.unique_params.is_empty()`（`0x0020`）または `f.inline_hint != FrontendInlineHint::None`（`0x0040`）を検出したときも `schema_version = 2` へ引き上げ、`to_binary_bytes` と `parse_frontend_core_binary` で関数テーブルの読み書き（不正 `inline_hint` タグ `>= 4` は `E09006`）を行う。

2. **Emet 独自 IR 降下と Haskell 取り込み境界の整理**:
   [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) の `lower_core_to_mcore_ir_with_haskell` における Emet 関数の変換では、`unique_params: BTreeSet::new()` と `inline_hint: FrontendInlineHint::None` を設定し、Emet 自身の構文や最適化パスにはこれらを持ち込まない。
   同時に、[src/haskell_import.rs](../../src/haskell_import.rs) の 939〜943 行目にある `unique_params` と `inline_hint` の強制消去を削除し、`mimoid-hs` が生成した値を `MCOR` v2 バイナリ経由で無損失に `FrontendCoreModule` へ変換して下流の `mimoid` へ渡す。

3. **`FrontendPrimOp` タグ `59..=65` の追加**:
   [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) の `FrontendPrimOp` に `ExactIsSmall`（`59`）、`ExactSmallVal`（`60`）、`ExactFromSmall`（`61`）、`BytesCopy`（`62`）、`BytesGetU32`（`63`）、`BytesSetU32`（`64`）、および `BytesFill`（`65`）を追加する。
   `decode_prim_op` では `schema_version >= 2` の場合のみ `59..=65` を受理し、`schema_version == 1` では `E09006` で拒否する。
   `expr_has_ext_v2` は `(14..=47) | (59..=61)`、`expr_has_mut_exc_v2` は `(48..=58) | (62..=65)` を判定し、`Exact` 系が `0x0008`、`Bytes` 系が `0x0010` のフラグで v2 化されるようにする。

4. **既存テスト、形式モデル、および仕様書の同期**:
   [tests/adr0016.rs](../../tests/adr0016.rs)、[tests/adr0025.rs](../../tests/adr0025.rs)、[tests/adr0027.rs](../../tests/adr0027.rs)、および [tests/adr0038.rs](../../tests/adr0038.rs) の `FrontendFunc` リテラルへ既定値（`BTreeSet::new()`、`FrontendInlineHint::None`）を補い、[tests/adr0027.rs](../../tests/adr0027.rs) のフラグ上限検証を `0x007F` と未知フラグ `0x0080` へ更新する。
   [formal/McoreIr.lean](../../formal/McoreIr.lean) の `v2KnownFlagsMask` を `127`（`0x007F`）、`validPrimOpTag` の v2 上限を `65` に更新し、`validInlineHintTag`（`0..=3`）のモデルを追加して `lake build` で証明を維持する。
   [docs/specifications.md](../../docs/specifications.md) の `MCOR` v2 フラグ、プリミティブ演算、および形式検証の説明と ADR 一覧を更新する。

## 実装しないこと

- `mimoid::frontend_ir::FrontendCoreModule` の直接利用による Emet 独自 `FrontendCoreModule`（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)）の廃止、または `haskell_import` における `FrontendCoreModule::from_binary_bytes` 変換のバイパス。
- Emet 言語仕様への `INLINE` プラグマ、借用パラメータ構文、または `ExactIsSmall` 等 7 種のプリミティブを呼び出す Emet 標準ライブラリ関数の追加。
- `mimoid` 側の `CoreProgram` / `mSSA` 最適化の Emet 側への移植。

## 型とデータ構造

[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) に追加および変更する定数と型は次のとおりである。

```rust
pub const MCORE_BIN_FLAG_UNIQUE_V2: u16 = 0x0020;
pub const MCORE_BIN_FLAG_INLINE_HINT_V2: u16 = 0x0040;
pub const MCORE_BIN_KNOWN_FLAGS_V2: u16 = MCORE_BIN_FLAG_HOST_EFFECTS
    | MCORE_BIN_FLAG_BIGINT_LITS
    | MCORE_BIN_FLAG_LETREC
    | MCORE_BIN_FLAG_EXT_V2
    | MCORE_BIN_FLAG_MUT_EXC_V2
    | MCORE_BIN_FLAG_UNIQUE_V2
    | MCORE_BIN_FLAG_INLINE_HINT_V2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum FrontendInlineHint {
    #[default]
    None,
    Inlinable,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrontendPrimOp {
    // 既存 0..=58 に続けて追加
    ExactIsSmall,   // 59
    ExactSmallVal,  // 60
    ExactFromSmall, // 61
    BytesCopy,      // 62
    BytesGetU32,    // 63
    BytesSetU32,    // 64
    BytesFill,      // 65
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrontendFunc {
    pub name: String,
    pub is_pub: bool,
    pub params: Vec<String>,
    pub param_types: Vec<FrontendValType>,
    pub ret_type: FrontendValType,
    pub constraints: Vec<String>,
    pub erased_params: BTreeSet<usize>,
    pub unique_params: BTreeSet<usize>,
    pub assumes: Vec<ConstraintPred>,
    pub inline_hint: FrontendInlineHint,
    pub body: FrontendExpr,
}
```

## 不変条件

- I1: `MCORE_BIN_KNOWN_FLAGS_V2`（`0x007F`）の範囲内の `MCOR` v2 フラグ（`0x0020` と `0x0040` を含む）および `FrontendInlineHint` タグ `0..=3` を持つ `FrontendCoreModule` は、`to_binary_bytes` と `from_binary_bytes` で無損失に往復一致し、未知フラグ `>= 0x0080` は `E09004`、不正 `inline_hint` タグ `>= 4` は `E09006`、範囲外 `unique_params` インデックスは `E09008` で拒否される。
- I2: `FrontendPrimOp` タグ `59..=65` は `schema_version == 2` の `MCOR` バイナリでのみ往復一致し、`schema_version == 1` の入力に出現した場合は `E09006` で拒否される。
- I3: [src/haskell_import.rs](../../src/haskell_import.rs) は `mimoid-hs` が出力した `unique_params`、`inline_hint`、および `PrimOp 59..=65` を消去せずに `FrontendCoreModule::from_binary_bytes` 経由で Emet の `FrontendCoreModule` へ変換して下流へ渡す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `unique_params = {0}` かつ `inline_hint = Always`（タグ `2`）の v2 モジュール | フラグ `0x0060` でエンコードされ、デコード後に元の値と一致する | I1 |
| `MCOR` v2 ヘッダフラグ `0x0080` | `E09004` で拒否される | I1 |
| `inline_hint` バイト値 `4` または `unique_params` に `params.len()` 以上のインデックス | タグ `4` は `E09006`、範囲外インデックスは `E09008` で拒否される | I1 |
| `FrontendPrimOp::ExactIsSmall`（`59`）〜 `BytesFill`（`65`）を含む v2 モジュール | すべて往復一致し、`Exact` 系は `0x0008`、`Bytes` 系は `0x0010` を立てる | I2 |
| `schema_version == 1` ヘッダに `PrimOp` タグ `59` を含むペイロード | `E09006` で拒否される | I2 |
| `unique_params` と `inline_hint`（`Inlinable`）を持つ `mimoid-hs` モジュール | [src/haskell_import.rs](../../src/haskell_import.rs) の変換後の `FrontendCoreModule` に同一の値が保持される | I3 |

## 受けいれ条件

- A1: `tests/adr0109.rs` および更新した `tests/adr0027.rs` を含む `cargo test --locked` と `cargo clippy --all-targets --locked -- -D warnings` がすべて通過する。
- A2: [formal/McoreIr.lean](../../formal/McoreIr.lean) の更新後に `lake build McoreIr` がエラーと `sorry` なしで通過し、`adr-guard check-status` と `adr-guard check-numbers` が通過する。

## テスト設計

`tests/adr0109.rs` を新設し、次のテストケースで `I1`〜`I3` を検証する。

- `adr0109_i1_v2_flags_0x007f_unique_params_and_inline_hint_roundtrip_and_rejects`: `0x0020` と `0x0040` の往復一致、未知フラグ `0x0080` の `E09004` 拒否、不正 `inline_hint` タグ `4` の `E09006` 拒否、および範囲外 `unique_params` の `E09008` 拒否を確かめる。
- `adr0109_i2_primop_59_to_65_v2_roundtrip_and_v1_rejection`: `ExactIsSmall`〜`BytesFill`（`59..=65`）の v2 往復一致と `0x0008` / `0x0010` フラグ付与、および v1 ヘッダでの `E09006` 拒否を確かめる。
- `adr0109_i3_haskell_import_preserves_mimoid_v2_hints_and_primops`: `mimoid-hs` からの取り込みで `unique_params` と `inline_hint` が保持されて `FrontendCoreModule` へ変換されること、および `PrimOp 59..=65` を含む `MCOR` v2 が結合経路を通過することを確かめる。

あわせて、[tests/adr0027.rs](../../tests/adr0027.rs) の `adr0027_i2_mcor_v2_flags_0x001f_tags_25_29_primop_58_roundtrip_and_rejects` を `0x007F` と `0x0080` の境界に合わせて更新し、`A2` の `lake build McoreIr` を実行する。

## トレードオフ

`FrontendFunc` に `unique_params` と `inline_hint` の 2 フィールドを追加するため、既存の `FrontendFunc` 構築箇所への既定値補完と [formal/McoreIr.lean](../../formal/McoreIr.lean) の更新が必要になる。
一方で、`from_binary_bytes` 時にこれらを破棄する案と比べると、`FrontendCoreModule` の往復一致（`from_binary_bytes` ↔ `to_binary_bytes`）を保ちながら `mimoid-hs` の最適化ヒントを下流へ無損失で渡せる。
さらに、Emet 自身の lowering では常に空集合と `FrontendInlineHint::None` を設定するため、Emet 独自の最適化やフロントエンド IR の独立性を損なわない。

## 参考文献

- [ADR 0027: mimoid PoC 同期と mcore-ir v2 拡張](0027-mimoid-poc-sync-and-mcor-v2-extensions.md)
- [ADR 0103: mimoid 経由での無拡張 Haskell モジュール直接 import と相互再帰](0103-import-haskell-modules-via-mimoid.md)
- [ADR 0108: mimoid を HEAD（b631478）へ、peg-hs を HEAD（3ec8b81）へ更新する](0108-sync-mimoid-and-peg-hs-head.md)
- `tett23/mimoid` コミット `b6314784cd68d07c44837608b78df65d9150c761`（`crates/mimoid-ir/src/frontend_ir.rs`）
