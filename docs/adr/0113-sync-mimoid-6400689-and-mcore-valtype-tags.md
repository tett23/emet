# ADR 0113: mimoid を 6400689 へ更新し mcore-ir の ValType タグ 6..=8 に対応する

Status: accepted-pending

## 文脈

Emet は内蔵コンパイラバックエンドおよび Haskell 取り込み基盤として `tett23/mimoid` を依存クレートに固定しており、現在は [ADR 0108](0108-sync-mimoid-and-peg-hs-head.md) で確定した `b6314784cd68d07c44837608b78df65d9150c761` を参照している。
上流の `tett23/mimoid` は `6400689533a338eaba29d94586e0162152977d61` まで進み、`mimoid ADR 0131` から `0135` までの実装が完了した。

`mimoid ADR 0132` および `0135` は Haskell 側の `GHC.IO` や `Data.ByteString` などの標準ライブラリ群を拡充した。
この拡充により、[src/haskell_import.rs](../../src/haskell_import.rs#L1389-L1390) が `mimoid-hs` から受け取る `MCOR` バイナリに `ValType` タグ `6`（`Bytes`）が出現し得る。

しかし、Emet 側の [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L78-L85) にある `FrontendValType` はタグ `0..=5` までしか定義していない。
そのため、`mimoid 6400689` へ更新した状態で `Bytes` や将来の `Simd128` および `Simd256` を含む `MCOR` バイナリを受信すると、`decode_val_type` が `E09006` で復号に失敗する。
本 ADR では `mimoid` の固定リビジョンを `6400689533a338eaba29d94586e0162152977d61` へ更新すると同時に、Emet 側 `mcore-ir` の `FrontendValType` と形式モデルを `ValType` タグ `6..=8` に対応させる。

## 調査した事項

`tett23/mimoid` の `b6314784cd68d07c44837608b78df65d9150c761..6400689533a338eaba29d94586e0162152977d61` には次の変更が含まれる。

- `e99495a` / `c47ef0e`: `mimoid ADR 0131`（公開 FFI 戻り値の自動強制と正常パース後残存ヒープの回収）
- `a5ab6f8` / `6400689`: `mimoid ADR 0132`（`GHC.IO` および `Peg.Runtime.Cbor.Direct` 経路のサポート）
- `723adde` / `12e68ac`: `mimoid ADR 0133`（6 言語の人気ライブラリ 20 種拡張と CI 分離）
- `9e99352` / `0e7a36b`: `mimoid ADR 0134`（`deriving` 展開の再パースへの外部パーサコールバック伝播）
- `650c44e` / `55b6cea`: `mimoid ADR 0135`（`peg-hs` 向け `mimoid-hs` `BASE_LIBRARY` 拡充）

`git diff b631478..6400689 -- crates/mimoid-ir/src/frontend_ir.rs languages/haskell/src/lib.rs` を実行した結果、差分は空であった。
したがって、[ADR 0108](0108-sync-mimoid-and-peg-hs-head.md) および [ADR 0109](0109-mcore-ir-mimoid-v2-primops-and-flags.md) で統合済みの `mimoid::frontend_ir` および `mimoid-hs` の公開 API に対する破壊的変更はない。

`mimoid` 側の `crates/mimoid-ir/src/builtins.rs`（3〜14 行目）および `crates/mimoid-ir/src/frontend_ir.rs`（2383〜2410 行目）の `ValType` 定義とタグ対応を確認した結果は次のとおりである。

- `val_type_tag` は `Scalar`（`0`）、`HeapPtr`（`1`）、`SmallInt`（`2`）、`Unknown`（`3`）、`HostOpaque`（`4`）、`Float64`（`5`）、`Bytes`（`6`）、`Simd128`（`7`）、および `Simd256`（`8`）を出力する。
- `mimoid` 側の `has_v2_only` 判定（1604〜1614 行目）は `FrontendValType::Bytes` を v2 専用要素として扱い、`schema_version = 2` を選択する。

Emet 側の関連箇所を確認した結果は次のとおりである。

- `mimoid` リビジョンの固定箇所は [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、[fuzz/Cargo.lock](../../fuzz/Cargo.lock)、[README.md](../../README.md#L121)、[README.ja.md](../../README.ja.md#L126)、[docs/specifications.md](../../docs/specifications.md#L424)、[tests/adr0027.rs](../../tests/adr0027.rs#L74)、および [tests/adr0038.rs](../../tests/adr0038.rs#L20) である。
- [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L78-L85) の `FrontendValType` は `Scalar`、`HeapPtr`、`SmallInt`、`Unknown`、`HostOpaque`、および `Float64` の 6 種のみを定義し、`val_type_tag`（3216〜3225 行目）と `decode_val_type`（3227〜3240 行目）もタグ `0..=5` のみを受け付ける。
- [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L864-L883) の `FrontendCoreModule::has_v2_features` は `HostOpaque` と `Float64` のみを v2 要素として判定している。
- [src/ffi.rs](../../src/ffi.rs#L2213-L2223) の `mimoid_val_type_str` および [docs/specifications.md](../../docs/specifications.md#L641) の `AbiManifest` 説明はすでに `Bytes`、`Simd128`、および `Simd256` に対応しているため変更不要である。
- [formal/McoreIr.lean](../../formal/McoreIr.lean#L568-L589) の `validValTypeTag` は `ver == 2` の上限を `tag ≤ 5` としており、`v2_valTypeTag_bounded` と `invalid_v2_valTypeTag_rejected` も上限 `5` に固定している。

## 実装すること

1. **`mimoid` 依存リビジョンの `6400689` への更新**:
   [Cargo.toml](../../Cargo.toml#L14-L15) の `mimoid` および `mimoid-hs` の `rev` を `6400689533a338eaba29d94586e0162152977d61` へ更新し、[Cargo.lock](../../Cargo.lock) と [fuzz/Cargo.lock](../../fuzz/Cargo.lock) を再ロックする。
   あわせて [README.md](../../README.md#L121)、[README.ja.md](../../README.ja.md#L126)、[docs/specifications.md](../../docs/specifications.md#L424)、[tests/adr0027.rs](../../tests/adr0027.rs#L74)、および [tests/adr0038.rs](../../tests/adr0038.rs#L20) のリビジョン表記とテスト定数を `6400689533a338eaba29d94586e0162152977d61` へ同期する。

2. **Emet `mcore-ir` の `FrontendValType` タグ `6..=8` 対応**:
   [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L78-L85) の `FrontendValType` に `Bytes`、`Simd128`、および `Simd256` を追加する。
   `val_type_tag`（3216〜3225 行目）に `Bytes => 6`、`Simd128 => 7`、`Simd256 => 8` を追加し、`decode_val_type`（3227〜3240 行目）で `u32::from(version) >= MCORE_IR_SCHEMA_VERSION_V2` の場合のみタグ `6..=8` を復号する。
   `schema_version == 1` のストリームにタグ `6..=8` が現れた場合、および任意のバージョンでタグ `9` 以上が現れた場合は従来どおり `E09006`（`CODE_INVALID_INDEX_OR_TAG`）で拒否する。
   また、`FrontendCoreModule::has_v2_features`（864〜883 行目）の `ctors.field_types`、`funcs.ret_type`、および `funcs.param_types` 判定に `Bytes | Simd128 | Simd256` を含め、これらを含むモジュールを自動で `schema_version = 2` として直列化し、明示的 `schema_version = 1` 指定時は `validate`（947〜952 行目）で `E09008` により拒否する。

3. **形式モデルと仕様書の同期**:
   [formal/McoreIr.lean](../../formal/McoreIr.lean#L568-L589) の `validValTypeTag` を `ver == 2` 時に `tag ≤ 8` へ拡張し、`v2_valTypeTag_bounded` と `invalid_v2_valTypeTag_rejected` の境界を `8` へ更新する。
   [docs/specifications.md](../../docs/specifications.md#L417) と形式検証節（426 行目）および ADR 一覧へ `ValType` タグ `6..=8` と本 ADR の内容を反映する。

## 実装しないこと

- Emet 言語の型構文および型推論器（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L2313-L2348) の `val_type_from_type_expr` / `val_type_from_type_str`）への `Bytes`、`Simd128`、および `Simd256` の直接マッピング追加。
- `FrontendValType` 使用時の追加ヘッダフラグ新設（既存の `schema_version = 2` 判定に統一し、`MCORE_BIN_KNOWN_FLAGS_V2 = 0x007F` を維持する）。
- `mimoid` 側の `decode_val_type`（`6400689` 時点でタグ `0..=6` のみ受理）の挙動変更。

## 型とデータ構造

[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L78-L85) に追加する `FrontendValType` の定義とタグ割り当ては次のとおりである。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrontendValType {
    Scalar,     // tag 0 (v1/v2)
    HeapPtr,    // tag 1 (v1/v2)
    SmallInt,   // tag 2 (v1/v2)
    Unknown,    // tag 3 (v1/v2)
    HostOpaque, // tag 4 (v2 only)
    Float64,    // tag 5 (v2 only)
    Bytes,      // tag 6 (v2 only)
    Simd128,    // tag 7 (v2 only)
    Simd256,    // tag 8 (v2 only)
}
```

[formal/McoreIr.lean](../../formal/McoreIr.lean#L568-L589) で更新する `validValTypeTag` の定義は次のとおりである。

```lean
/-- Models `decode_val_type` tag validation (`v1`: `0..=3`, `v2`: `0..=8`). -/
def validValTypeTag (ver tag : Nat) : Bool :=
  (ver == 1 && tag ≤ 3) || (ver == 2 && tag ≤ 8)
```

## 不変条件

- I1: [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、[fuzz/Cargo.lock](../../fuzz/Cargo.lock)、[tests/adr0027.rs](../../tests/adr0027.rs#L74)、[tests/adr0038.rs](../../tests/adr0038.rs#L20)、[README.md](../../README.md#L121)、[README.ja.md](../../README.ja.md#L126)、および [docs/specifications.md](../../docs/specifications.md#L424) が参照する `mimoid` リビジョンがすべて `6400689533a338eaba29d94586e0162152977d61` で一致する。
- I2: `FrontendValType::Bytes`（`6`）、`FrontendValType::Simd128`（`7`）、および `FrontendValType::Simd256`（`8`）を含む `FrontendCoreModule` は `to_binary_bytes` で `schema_version = 2` として符号化され、`from_binary_bytes` で元の型を失わずに往復一致する。
- I3: `schema_version == 1` の `MCOR` バイナリに `ValType` タグ `6..=8` が現れた場合、および任意の `schema_version` でタグ `9` 以上が現れた場合、`FrontendCoreModule::from_binary_bytes` は `E09006` で拒否する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 全リビジョン固定ファイルとロックファイル | すべて `6400689533a338eaba29d94586e0162152977d61` に一致する | I1 |
| `Bytes`（`6`）のみを含む `FrontendCoreModule`（`schema_version = 2`） | `schema_version = 2` で直列化され、復号結果が元のモジュールと一致する | I2 |
| `Simd128`（`7`）および `Simd256`（`8`）を境界上限として含む `FrontendCoreModule` | `schema_version = 2` で直列化され、復号結果が元のモジュールと一致する | I2 |
| `schema_version = 1` の `MCOR` バイト列に `ValType` タグ `6` を埋め込んだ入力 | `E09006` で拒否される | I3 |
| `schema_version = 2` の `MCOR` バイト列に境界外 `ValType` タグ `9` を埋め込んだ入力 | `E09006` で拒否される | I3 |

## 受けいれ条件

- A1: `cargo test --lib --locked`、`cargo clippy --all-targets --locked -- -D warnings`、関連結合テスト（`adr0016`、`adr0027`、`adr0038`、`adr0103`、`adr0109`、`adr0113`）、および `adr-guard` 検査がすべて通過する。
- A2: `lake build` により [formal/McoreIr.lean](../../formal/McoreIr.lean) の型検査および定理証明が `sorry` なしで通過する。

## テスト設計

既存の結合テスト（[tests/adr0027.rs](../../tests/adr0027.rs)、[tests/adr0038.rs](../../tests/adr0038.rs)、[tests/adr0103.rs](../../tests/adr0103.rs)、[tests/adr0109.rs](../../tests/adr0109.rs)）に加えて、新規テストファイルまたは既存テスト群に次のテストケースを追加する。

- `adr0113_i1_mimoid_6400689_revision_sync`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、および `docs/specifications.md` の `mimoid` リビジョンが `6400689533a338eaba29d94586e0162152977d61` で一致することを検証する（`I1`）。
- `adr0113_i2_valtype_bytes_and_simd_v2_roundtrip`: `FrontendValType::Bytes`（`6`）、`Simd128`（`7`）、および `Simd256`（`8`）をコンストラクタ引数、関数パラメータ、および戻り値型に配置した `FrontendCoreModule` が `schema_version = 2` で直列化され、`from_binary_bytes` で往復一致することを検証する（`I2`）。
- `adr0113_i3_valtype_6_to_8_rejected_in_v1_and_tag_9_rejected`: `schema_version = 1` ヘッダに改変した `ValType` タグ `6..=8`、および `schema_version = 2` の境界外タグ `9` が `from_binary_bytes` により `E09006` で拒否されることを検証する（`I3`）。
- `adr0113_a2_lean_formal_valtype_tag_bounds`: [formal/McoreIr.lean](../../formal/McoreIr.lean) に `validValTypeTag 2 8 = true` および `validValTypeTag 2 9 = false` に対応する定理が存在し、`lake build` が通過することを検証する（`A2`）。

## トレードオフ

`ValType` タグ `6..=8` を `schema_version = 2` のみで許可し新しいヘッダフラグを割り当てないため、`MCORE_BIN_KNOWN_FLAGS_V2`（`0x007F`）の互換性を保ったまま最小限の変更で `mimoid 6400689` に追従できる。
一方で、`mimoid` 側の `decode_val_type` は `6400689` 時点でタグ `0..=6` までしか復号しないため、Emet から `Simd128`（`7`）または `Simd256`（`8`）を含む `MCOR` バイナリを `mimoid` へ送る経路は将来の `mimoid` 側対応まで利用できない。
本 ADR では `mimoid-hs` から Emet への `Bytes`（`6`）受信経路の閉塞解消と `MCOR` 形式定義の先行同期を優先し、`Simd128` / `Simd256` の Emet 言語側への露出は見送る。

## 参考文献

- `tett23/mimoid` コミット `6400689533a338eaba29d94586e0162152977d61`（`mimoid ADR 0131`〜`0135` 完了）
- [ADR 0108: mimoid を HEAD（b631478）へ、peg-hs を HEAD（3ec8b81）へ更新する](0108-sync-mimoid-and-peg-hs-head.md)
- [ADR 0109: Emet mcore-ir への mimoid v2 プリミティブ（PrimOp 59..=65）と MCOR v2 フラグ（0x0020 / 0x0040）の統合](0109-mcore-ir-mimoid-v2-primops-and-flags.md)
