# ADR 0090: mimoid の ValType::Bytes に対応し最新 HEAD へ追従する

Status: accepted-pending

## 文脈

現在の Emet は、コンパイラバックエンドの `mimoid` を `origin/main` の `defdc1e268b94e65ad296baa129e43e73acb0d91`（短縮表記 `defdc1e`）に固定しており、ビルドは通る。

しかし、`mimoid` のローカル `HEAD`（`bd58e5299905920d31942425c2497320c3ed3622`）では [mimoid ADR 0050](https://github.com/tett23/mimoid/blob/main/docs/adr/0050-call-haskell-functions-from-a-host-with-byte-strings.md) により `ValType::Bytes`（ABI タグ `6`）が追加された。
そのため、新しい `mimoid` へ追従すると、`src/ffi.rs` の網羅的な `match` 式が未対応のバリアント `Bytes` によりコンパイルエラーになる。

本 ADR は、`mimoid` の `ValType::Bytes` を Emet の FFI Manifest JSON 出力へ対応させ、`mimoid` が `origin/main` へプッシュされた後に固定リビジョンを更新する方針を定める。

## 調査した事項

現在固定されている `mimoid` のリビジョン `defdc1e268b94e65ad296baa129e43e73acb0d91` は、設定ファイル、文書、およびテストの 8 箇所に記載されている。
具体的には、`Cargo.toml`（14 行目、`default-features = false`）、`Cargo.lock`（15 行目）、`fuzz/Cargo.lock`（90 行目）、`README.md`（117 行目）、`README.ja.md`（121 行目）、`docs/specifications.md`（410 行目）、`tests/adr0027.rs`（70 行目）、および `tests/adr0038.rs`（20 行目）である。

一方、`mimoid` リポジトリの `origin/main` は `defdc1e268b94e65ad296baa129e43e73acb0d91` であり、ローカル `HEAD` は未プッシュの `bd58e5299905920d31942425c2497320c3ed3622` である。
このローカル `HEAD` の `src/builtins.rs`（4 行目から 12 行目）は `ValType::Bytes` を追加し、`src/lib.rs` の `abi_val_tag`（1005 行目から 1015 行目）および `abi_decode_val`（1017 行目から 1028 行目）は `ValType::Bytes` に ABI タグ `6` を割り当てている。
また、`mimoid` のコミット `f5335b0`（[mimoid ADR 0050](https://github.com/tett23/mimoid/blob/main/docs/adr/0050-call-haskell-functions-from-a-host-with-byte-strings.md)）では `mimoid/src/frontend_ir.rs`（2184 行目と 2196 行目）の `FrontendValType` にも `Bytes`（タグ `6`）が追加されている。

Emet における `MimoidValType` と FFI Manifest JSON 出力、および `mcore-ir v2` の型タグ定義は次のように構成されている。
`MimoidValType` は `src/embed.rs`（42 行目）で `mimoid::ValType` を再エクスポートした別名である。
FFI Manifest JSON 出力は `src/ffi.rs`（659 行目）の `emet_compile_cbor` が返す `"abi"` フィールドであり、`abi_manifest_to_json`（2182 行目から 2284 行目）が生成する。
`FrontendValType` は `src/compiler/mcore_ir.rs`（74 行目から 81行目）で定義される Emet 側 `mcore-ir v1` および `v2` の値表現分類であり、`val_type_tag`（3106 行目から 3115 行目）と `decode_val_type`（3117 行目から 3130 行目）が `mcore-ir v2` のタグ `0..=5` を扱う。
対応する形式モデル `validValTypeTag` は `formal/McoreIr.lean`（569 行目から 578 行目）で定義されており、`v2` では `tag ≤ 5` を要求する。

さらに、`emet` の `src/` 全体で `MimoidValType` と `mimoid` 公開 API の参照箇所を調査したところ、新しい `mimoid` によるビルド失敗は `src/ffi.rs` の 1 箇所のみに局所化されることを確認した。
`rg` で `src/` を検索した結果、`MimoidValType` および `mimoid::ValType` の参照は `src/embed.rs`（42 行目）の再エクスポートと `src/ffi.rs`（19 行目のインポート、2162 行目から 2171 行目の `mimoid_val_type_str`、2302 行目、2306 行目、および 2307 行目のテスト）のみに存在する。
`abi_manifest_to_json`（2182 行目から 2284 行目）は `exports` の引数と戻り値、`ctors` の `field_types`、および `host_effects` の引数と戻り値で `mimoid_val_type_str` を呼ぶ。
また、`mimoid` の `defdc1e..bd58e52` における `src/lib.rs`、`src/builtins.rs`、および `src/profiler.rs` の差分を確認した結果、`emet` が `src/` から参照する既存の公開型（`EmitKind`、`TargetTriple`、`CompileErrorKind`、`CompileOptions`、`TailCallMode`、`CompileProfile`、`Purity`、および `AbiFuncSig`）に破壊的変更はない。

## 実装すること

まず、`mimoid` の変更が `origin/main` へプッシュされた後、固定リビジョンを対象のコミットハッシュへ更新する。
現在の `defdc1e` には `ValType::Bytes` が存在しないため、`Cargo.toml` と `Cargo.lock` の更新を先行または同時に行わなければ `src/ffi.rs` の `MimoidValType::Bytes` 分岐はコンパイルできない。
固定リビジョンの更新対象は `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、および固定リビジョン検査テスト（`tests/adr0027.rs` と `tests/adr0038.rs`）である。
あわせて、`README.md`（117 行目）、`README.ja.md`（121 行目）、および `docs/specifications.md`（410 行目）にある `[Emet ADR 0062]` への参照リンクは本 ADR 0090 へ更新し、`docs/specifications.md`（604 行目）の `AbiManifest` 写像説明にも `Bytes` が `"bytes"` へ写像される旨を追記する。
`tests/adr0027.rs`（67 行目）および `tests/adr0038.rs`（54 行目）の固定リビジョン検査テストには、この ADR で更新した不変条件 `I2` を表すため `adr0090_i2_` の接頭辞を追加する。

次に、`src/ffi.rs` の `mimoid_val_type_str` に `MimoidValType::Bytes => "bytes"` の分岐を追加する。
これにより、`abi_manifest_to_json` が `exports`、`ctors`、および `host_effects` の `ValType::Bytes` を `"bytes"` として JSON 出力できるようになる。

さらに、`src/ffi.rs` のテストモジュールへ単体テスト `adr0090_i1_mimoid_val_type_str_maps_bytes` を追加し、`mimoid_val_type_str` と `abi_manifest_to_json` の両方で `MimoidValType::Bytes` が `"bytes"` へ写像されることを確かめる。

## 実装しないこと

Emet 自身の `mcore-ir v2` における `FrontendValType`（`src/compiler/mcore_ir.rs`）および形式仕様 `formal/McoreIr.lean` への `Bytes` 追加は行わない。
[mimoid ADR 0050](https://github.com/tett23/mimoid/blob/main/docs/adr/0050-call-haskell-functions-from-a-host-with-byte-strings.md) は Haskell の `ByteString` を扱う FFI ABI 向けであり、`mimoid` 側の `FrontendValType` にはタグ `6` が追加されたものの、Emet 側の `mcore-ir v2` タグ `0..=5` は当面変更しないまま維持する。

また、`mimoid` が `origin/main` へプッシュされる前に、`Cargo.toml` を未プッシュのローカルパスや未プッシュのコミットハッシュへ切り替えることはしない。

## 不変条件

- `I1`: `mimoid_val_type_str(MimoidValType::Bytes)` は `"bytes"` を返し、`abi_manifest_to_json` は `exports`、`ctors`、および `host_effects` に含まれる `MimoidValType::Bytes` をすべて JSON 文字列 `"bytes"` として出力する。
- `I2`: `Cargo.toml`、`Cargo.lock`、`fuzz/Cargo.lock`、`README.md`、`README.ja.md`、`docs/specifications.md`、`tests/adr0027.rs`、および `tests/adr0038.rs` に記載された `mimoid` の固定リビジョンはすべて同一のコミットハッシュと一致し、`Cargo.toml` は `default-features = false` を維持する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `MimoidValType::Bytes` を `mimoid_val_type_str` へ渡す | `"bytes"` が返る | I1 |
| 引数、戻り値、構築子フィールド、およびホスト効果に `MimoidValType::Bytes` を含む `AbiManifest` | `abi_manifest_to_json` の該当要素がすべて `"bytes"` になる | I1 |
| `Cargo.toml`、両 `Cargo.lock`、文書、および固定リビジョン検査テストの `mimoid` リビジョン参照 | 全 8 箇所が同一のコミットハッシュに一致し、`Cargo.toml` が `default-features = false` を保つ | I2 |

## 受けいれ条件

- `A1`: `mimoid` の `origin/main` へ固定リビジョンを更新した上で、`src/ffi.rs` に `MimoidValType::Bytes => "bytes"` と単体テスト `adr0090_i1_mimoid_val_type_str_maps_bytes` が追加され、テストが通る。
- `A2`: 更新後の固定リビジョンが `mimoid` の `origin/main` に存在し、全 8 箇所の更新後に `cargo test`、`cargo fmt --check`、および `cargo clippy --all-targets --locked -- -D warnings` が通る。

## テスト設計

まず、`mimoid` の `origin/main` コミットへ `Cargo.toml` と `Cargo.lock` を更新した状態で、`src/ffi.rs` の `tests` モジュールへ `adr0090_i1_mimoid_val_type_str_maps_bytes` を追加し、`mimoid_val_type_str(MimoidValType::Bytes)` と `abi_manifest_to_json` の出力を検証する。
`I2` の固定リビジョン整合は、`tests/adr0027.rs`（67 行目）および `tests/adr0038.rs`（54 行目）にある既存の固定リビジョン検査テストへ `adr0090_i2_` 接頭辞を付与し、更新後のコミットハッシュで実行して確かめる。
`A2` の前提である `origin/main` 上の存在確認は、実装時に `git ls-remote` または `git rev-parse` で検証する。

## トレードオフ

Emet 側の `FrontendValType` へも `Bytes` を同時に追加する選択肢もある。
しかし、Emet 言語側の `mcore-ir v2` バイナリ形式と Lean 形式仕様を変更すると影響範囲が広がるため、当面は FFI Manifest JSON 出力での受け入れにとどめ、フロントエンドの拡張は必要になった時点で別 ADR として切り出す。

## 参考文献

- [ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md)
- [ADR 0038](0038-mimoid-head-sync-and-compile-options.md)
- [ADR 0062: peg-hs と mimoid を現在の上流 HEAD にそろえる](0062-sync-peg-hs-and-mimoid-head.md)
- [mimoid ADR 0050: ホストから、バイト列を受け取りバイト列を返す Haskell の関数を呼ぶ](https://github.com/tett23/mimoid/blob/main/docs/adr/0050-call-haskell-functions-from-a-host-with-byte-strings.md)
