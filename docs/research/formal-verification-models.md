# 形式検証対象モデルの境界と実装対応

本文書は、[ADR 0006](../adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)、[ADR 0008](../adr/0008-integrated-testing-library-and-parallel-runner.md)、[ADR 0009](../adr/0009-sandbox-path-containment-and-recursion-bounds.md)、[ADR 0010](../adr/0010-linux-syscall-vdso-and-macos-trust.md)、[ADR 0011](../adr/0011-dns-resolver-dos-and-spoofing-hardening.md)、[ADR 0012](../adr/0012-constant-time-crypto-and-kat-vectors.md)、[ADR 0013](../adr/0013-tls-x509-security-fixes-and-corpus-verification.md)、[ADR 0014](../adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md)、[ADR 0016](../adr/0016-emit-binary-mcore-ir.md)、[ADR 0017](../adr/0017-full-language-mcore-ir-lowering-and-package-build.md)、[ADR 0018](../adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md)、[ADR 0019](../adr/0019-lossless-cst-formatter-and-layout-completion.md)、[ADR 0021](../adr/0021-lsp-full-features-workspace-and-utf16.md)、[ADR 0025](../adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0027](../adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0109](../adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0113](../adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)、[ADR 0123](../adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、および [ADR 0130](../adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md) に基づき、コンパイラの停止性証明モデル、ロスレス CST フォーマッタの圧縮と字下げと整列の冪等性および停止性モデル、LSP UTF-16 位置変換モデル、バイナリ `mcore-ir v1`/`v2` 符号化とハンドラ分類および深度境界モデル、RFC 8949 最短 CBOR ヘッダ符号化および深度境界モデル、パス封じ込めと深度ガス付きパーサ停止性モデル、インメモリ ELF64 vDSO と検査付き時刻演算モデル、DNS 圧縮名前復号モデル、定数時間暗号と正規 DER モデル、TLS 1.2/1.3 ハンドシェイクおよび X.509 パス検証モデル、ならびに並列テストランナーと並列状態機械の安全性モデルを実装モジュールへ対応づける。

## コンパイラ停止性モデル（Lean 4）

コンパイラの最適化パスが有限入力に対して必ず停止する性質は、[formal/Termination.lean](../../formal/Termination.lean) で定義する。
このモデルは、純粋 Rust 実装である [src/compiler/mcore.rs](../../src/compiler/mcore.rs) の `Purity` 階層、`CoreExpr` 構造、および `optimize_mcore` の有界パス実行に直接対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 対応する不変条件 |
| --- | --- | --- |
| `Emet.Compiler.Purity` | `src/compiler/mcore.rs` の `Purity` | 4 段階純粋性階層による DCE 安全境界 |
| `Emet.Compiler.CoreExpr.size` | `src/compiler/mcore.rs` の `CoreExpr::size` | 構文木サイズの単調非増加測度 |
| `Emet.Compiler.optimizeStep_size_le` | `src/compiler/mcore.rs` の `optimize_expr` | 1 ステップの変換で式サイズが増大しない性質 |
| `Emet.Compiler.optimizeBounded_termination` | `src/compiler/mcore.rs` の `MAX_OPT_PASSES` | 有限パス上限による停止性保証 |

中レベル表現である [src/compiler/mssa.rs](../../src/compiler/mssa.rs) の CFG 降下では、`CoreExpr` の構文木を再帰的に 1 回ずつ走査して基本ブロック列を生成する。
そのため、すべての変換は入力 `CoreExpr::size` に関して構造的再帰で終了する。

## パス封じ込めおよびパーサ停止性モデル（Lean 4）

サンドボックスおよびマニフェスト解決における正規化パス封じ込めと、再帰下降パーサの深度ガスによる有限停止性は、[formal/PathContainment.lean](../../formal/PathContainment.lean) で定義する。
このモデルは、[src/runtime/mod.rs](../../src/runtime/mod.rs) の `RuntimeHostHandler` および `resolve_contained_path`、[src/manifest.rs](../../src/manifest.rs) の `EmetManifest::resolve_entry_file` および `TomlParser`（`MAX_TOML_DEPTH = 128`）、ならびに [src/syntax.rs](../../src/syntax.rs) の `Parser`（`MAX_SYNTAX_DEPTH = 256`）に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 対応する不変条件 |
| --- | --- | --- |
| `Emet.PathContainment.startsWithPath` | `src/runtime/mod.rs` の `resolve_contained_path` | 正規化後の解決パスが `canonical_sandbox_root` を接頭辞に持つ性質 |
| `Emet.PathContainment.resolveContained_contains_root` | `src/manifest.rs` の `EmetManifest::resolve_entry_file` | 相対パス正規化によるパッケージルート外への越境拒否 |
| `Emet.PathContainment.resolveWithHops_contains_root` | `src/runtime/mod.rs` の `RuntimeHostHandler::resolve_path` | ホップ上限付きシンボリックリンク解決後の封じ込め保証 |
| `Emet.PathContainment.parseWithGas` | `src/manifest.rs` の `MAX_TOML_DEPTH` と `src/syntax.rs` の `MAX_SYNTAX_DEPTH` | 再帰下降ごとの残余深度の狭義単調減少と境界超過拒否 |
| `Emet.PathContainment.toml_depth_boundary_verified` | `src/manifest.rs` の `TomlParser` | 深さ 128 受理と深さ 129 拒否の境界停止性 |
| `Emet.PathContainment.syntax_depth_boundary_verified` | `src/syntax.rs` の `Parser` | 深さ 256 受理と深さ 257 拒否の境界停止性 |

## 並列実行安全性モデル（TLA+）

並列テスト実行器と過去タイミング履歴更新およびタイムアウト終端の安全性は、[formal/TestScheduler.tla](../../formal/TestScheduler.tla) で定義する。
並列状態機械の線形化探索と戻り値モデル照合の安全性は、[formal/TestTimeoutAndModel.tla](../../formal/TestTimeoutAndModel.tla) で定義する（[ADR 0014](../adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md)）。
これらの仕様は、[src/testing/runner.rs](../../src/testing/runner.rs) の LPT スケジューリング、壁時計タイムアウト監視、および決定論的出力整列、[src/timings.rs](../../src/timings.rs) の EMA 更新規則、ならびに [src/testing/state_machine.rs](../../src/testing/state_machine.rs) の線形化検証に対応する。

| TLA+ モデル要素 | Rust 実装シンボル | 検証する安全性 |
| --- | --- | --- |
| `TypeInvariant` | `src/testing/runner.rs` の `TestCaseResult` | ワーカーとテスト結果状態の型不変条件 |
| `NoLostTests` | `src/testing/runner.rs` の `run_test_tree` | 全テストの欠落および二重実行の防止 |
| `DeterministicResults` | `src/testing/runner.rs` の結果整列 | スレッド数に依存しない `TestTree` 順出力 |
| `Finish` の `timings'` | `src/timings.rs` の `TimingsStore` | 実行時間履歴の原子的な EMA 更新 |
| `Timeout` と `TimeoutReleasesWorker` | `src/testing/runner.rs` の `run_with_timeout` | 期限超過時の即時 `Timeout` 確定とワーカー解放 |
| `TimingsSafeOnTimeout` | `src/timings.rs` の `TimingsStore::record_outcome` | タイムアウトおよび失敗時に `ema_duration_us` を歪めない不変条件 |
| `TimeoutTerminates` | `src/testing/runner.rs` の `execute_dag` | タイムアウト発生時も全テスト報告完了へ収束する活性条件 |
| `TestTimeoutAndModel` の `ModelOutputMatches` | `src/testing/state_machine.rs` の `check_state_machine_parallel` | 並列実行で受理されたトレースがモデル期待出力と一致する不変条件 |
| `TestTimeoutAndModel` の `OutputMismatchRejected` | `src/testing/state_machine.rs` の `has_valid_interleaving` | モデル期待値と異なる `Ok(wrong_val)` 出力を必ず拒否する安全性 |

## 定数時間暗号および正規 DER モデル（Lean 4）

暗号プリミティブの定数時間ビット論理および正規 DER 符号化の一意性は、[formal/CryptoConstTime.lean](../../formal/CryptoConstTime.lean) で定義する（[ADR 0012](../adr/0012-constant-time-crypto-and-kat-vectors.md)）。
このモデルは、純粋 Rust 実装である [src/runtime/crypto.rs](../../src/runtime/crypto.rs) のビットマスク選択、ビットスライス AES S-box、マスク付き GHASH 乗算、および正規 DER 整数パーサに対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `Emet.Crypto.ctSelectWord` | `src/runtime/crypto.rs` の `U256::ct_select` | 条件分岐のないビットマスク選択の正当性 |
| `Emet.Crypto.gf128StepMasked_eq_branch` | `src/runtime/crypto.rs` の `gf128_mul` | マスク演算と分岐仕様の代数等価性 |
| `Emet.Crypto.aesSboxBitslice_eq_table` | `src/runtime/crypto.rs` の `aes_sbox_bitslice` | 全 256 入力に対する参照 S-box テーブルとの完全一致 |
| `Emet.Crypto.canonicalDerUint_injective` | `src/runtime/crypto.rs` の `parse_der_uint` | 非負正規 DER 整数バイト列と数値の単射性 |

## インメモリ vDSO 境界および時刻演算モデル（Lean 4）

インメモリ ELF64 vDSO の `PT_LOAD` と `PT_DYNAMIC` の範囲計算および `sec * 10^9 + nsec` の検査付き時刻演算のオーバーフロー防止は、[formal/VdsoAndSyscall.lean](../../formal/VdsoAndSyscall.lean) で定義する（[ADR 0010](../adr/0010-linux-syscall-vdso-and-macos-trust.md)）。
このモデルは、[src/runtime/os.rs](../../src/runtime/os.rs) の `parse_elf64_vdso_symbol`、`vaddr_to_offset`、および `checked_timespec_nanos` ならびに [src/runtime/mod.rs](../../src/runtime/mod.rs) の `Time.monotonicNanos` に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `Emet.VdsoAndSyscall.vaddrToOffset_lt` | `src/runtime/os.rs` の `vaddr_to_offset` | 仮想アドレスから画像オフセットへの変換が常に `imageLen` 未満に収まる性質 |
| `Emet.VdsoAndSyscall.phdrSlot_in_bounds` | `src/runtime/os.rs` の `parse_elf64_vdso_symbol` | 検証済みプログラムヘッダ配列の添字アクセス境界安全性 |
| `Emet.VdsoAndSyscall.resolveDynamicSymbolOffset_in_bounds` | `src/runtime/os.rs` の `parse_elf64_vdso_symbol` | `PT_LOAD` と `PT_DYNAMIC` によるシンボル解決結果の境界内収束と短画像時 `none` 返却 |
| `Emet.VdsoAndSyscall.checkedTimespecNanos_le_u64Cap` | `src/runtime/os.rs` の `checked_timespec_nanos` | 検査付き `sec * 10^9 + nsec` 演算の `u64` 上限遵守と桁溢れ時 `none` 返却 |

## DNS 圧縮名前復号の停止性および上限モデル（Lean 4）

DNS ワイヤー形式の圧縮名前復号における有限停止性、非圧縮ドメイン名長上限（`254` バイト）、圧縮ポインタ追跡回数上限（`64` 回）、および単一ラベル内 `.` 拒否は、[formal/DnsName.lean](../../formal/DnsName.lean) で定義する（[ADR 0011](../adr/0011-dns-resolver-dos-and-spoofing-hardening.md)）。
このモデルは、純粋 Rust 実装である [src/runtime/dns.rs](../../src/runtime/dns.rs) の `read_name`、`NON_ENCODED_NAME_MAX`、および `MAX_POINTER_JUMPS` に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `Emet.DnsName.potential` | `src/runtime/dns.rs` の `read_name` ループ測度 | 各ジャンプまたはラベル消費ステップで狭義単調減少するポテンシャル |
| `Emet.DnsName.decodeLoop_bounds` | `src/runtime/dns.rs` の `read_name` | 任意の悪意ある入力で `hops <= 64` かつ `decodedLen <= 254` を維持して停止する性質 |
| `Emet.DnsName.decodeName_bounds` | `src/runtime/dns.rs` の `NON_ENCODED_NAME_MAX` と `MAX_POINTER_JUMPS` | 初期状態 `(offset, 0, 0)` からの有限停止および両上限遵守の主定理 |
| `Emet.DnsName.pointer_cycle_rejected` | `src/runtime/dns.rs` の循環ポインタ検査 | 自己参照ポインタが `64` 回で `.malformed` 停止する性質 |
| `Emet.DnsName.decodeLoop_rejects_over_254` | `src/runtime/dns.rs` の `254` バイト超過検査 | `254` バイト境界を超えるラベルを即時 `.malformed` として拒否する性質 |
| `Emet.DnsName.embedded_dot_rejected` | `src/runtime/dns.rs` のラベル内 `.` 検査 | ラベル内ドットを含む入力を `.malformed` として拒否する性質 |

## TLS 1.2/1.3 ハンドシェイク安全性モデル（TLA+）

TLS 1.2 および TLS 1.3 のレコード処理と鍵確立状態の安全性は、[formal/TlsHandshake.tla](../../formal/TlsHandshake.tla) および有界モデル設定 [formal/TlsHandshake.cfg](../../formal/TlsHandshake.cfg) で定義する（[ADR 0013](../adr/0013-tls-x509-security-fixes-and-corpus-verification.md)）。
このモデルは、純粋 Rust 実装である [src/runtime/tls.rs](../../src/runtime/tls.rs) の `pull_app_data`、`MAX_USELESS_RECORDS`、`TrafficKey::next_nonce`、ダウングレードセンチネル検査、および X25519 共有秘密ゼロ検査に対応する。

| TLA+ モデル要素 | Rust 実装シンボル | 検証する安全性 |
| --- | --- | --- |
| `NoPlaintextCloseNotifyAfterKeys` | `src/runtime/tls.rs` の `pull_app_data` | 鍵確立後に AEAD 認証を通らない平文 `CloseNotify` を受理しない不変条件 |
| `UselessRecordsBounded` | `src/runtime/tls.rs` の `MAX_USELESS_RECORDS` | 連続する空レコードおよび無用 `ChangeCipherSpec` を `16` 回で打ち切る不変条件 |
| `NoSequenceWrap` | `src/runtime/tls.rs` の `TrafficKey::next_nonce` | レコード連番が上限でオーバーフロー折り返しを起こさない不変条件 |
| `NoDowngradeBypass` | `src/runtime/tls.rs` のダウングレードセンチネル検査 | TLS 1.3 対応クライアントが `\x01` / `\x00` センチネル付き TLS 1.2 へ接続しない安全性 |
| `ZeroShareRejected` | `src/runtime/tls.rs` のオールゼロ共有秘密拒否 | X25519 のオールゼロ共有秘密を常に拒否する安全性 |

## X.509 検証停止性および拡張拒否モデル（Lean 4）

未知の `critical` 拡張拒否、`alreadyInChain` 循環検出、複数候補チェーン探索の有限停止性、および RFC 9618 ポリシーグラフの停止性は、[formal/X509Verify.lean](../../formal/X509Verify.lean) で定義する（[ADR 0013](../adr/0013-tls-x509-security-fixes-and-corpus-verification.md)）。
このモデルは、[src/runtime/x509.rs](../../src/runtime/x509.rs) の `verify_certificate`、`already_in_chain`、`build_chains`、`MAX_CHAIN_SIGNATURE_CHECKS`、および `policies_valid` に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `X509Verify.criticalUnknownRejected` | `src/runtime/x509.rs` の `unhandled_critical_extensions` | 未知かつ `critical = true` の拡張を含む証明書を必ず拒否する定理 |
| `X509Verify.alreadyInChain_iff_mem` | `src/runtime/x509.rs` の `already_in_chain` | `Subject + SPKI + SAN` 一致に基づく循環検出と連鎖重複排除の同値性 |
| `X509Verify.buildChains` | `src/runtime/x509.rs` の `build_chains` | `maxChainSignatureChecks = 100` 上限下での多経路探索の構造的停止性 |
| `X509Verify.exploreParents_le` | `src/runtime/x509.rs` の `MAX_CHAIN_SIGNATURE_CHECKS` | 署名検証予算が初期値 `100` を超過しない単調性 |
| `X509Verify.policy_rejects_missing_when_explicit_zero` | `src/runtime/x509.rs` の `policies_valid` | `requireExplicitPolicy = 0` 下での空ポリシー連鎖拒否と有限深さ停止性 |

## バイナリ `mcore-ir` 符号化および深度境界モデル（Lean 4）

`MCOR` v1/v2 バイナリ形式における ZigZag 整数符号化の往復単射性、10 バイト上限付き unsigned LEB128 の往復性、`Perform` と `Handle` と `Resume` と `Closure` と `LetRec` と `RecordMake` と `HostCall` を含む式ネスト深度上限 `4096` 下でのタグ `0..=33` 復号有限停止性、ならびに代数的エフェクトハンドラの分類（`TailResumptive`、`Abortive`、`GeneralCont`）の網羅性と一意性は、[formal/McoreIr.lean](../../formal/McoreIr.lean) で定義する（[ADR 0016](../adr/0016-emit-binary-mcore-ir.md)、[ADR 0017](../adr/0017-full-language-mcore-ir-lowering-and-package-build.md)、[ADR 0025](../adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0027](../adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0109](../adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0113](../adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)、[ADR 0123](../adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0130](../adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)、[ADR 0149](../adr/0149-lower-structural-records-to-mimoid.md)）。
このモデルは、純粋 Rust 実装である [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) の `zigzag_encode`、`zigzag_decode`、`encode_uleb128`、`BinaryCursor::read_uleb128`、`MCORE_MAX_EXPR_DEPTH`、`check_expr_depth`、`decode_val_type`、`decode_inline_hint`、`decode_prim_op`、および `decode_expr`、ならびに [src/effects.rs](../../src/effects.rs) の `HandlerKind` と `classify_handler_clause` に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `Emet.McoreIr.zigzag_roundtrip` | `src/compiler/mcore_ir.rs` の `zigzag_encode` と `zigzag_decode` | 任意整数に対する ZigZag 符号化および復号の往復単射性 |
| `Emet.McoreIr.zigzag_encode_decode` | `src/compiler/mcore_ir.rs` の `zigzag_decode` と `zigzag_encode` | 非負整数領域での逆方向往復一致 |
| `Emet.McoreIr.uleb128_roundtrip` | `src/compiler/mcore_ir.rs` の `encode_uleb128` と `read_uleb128` | `u64` 上限値までの 10 バイト以内 unsigned LEB128 往復一致 |
| `Emet.McoreIr.decodeExprFuel_zero_rejects` | `src/compiler/mcore_ir.rs` の `MCORE_MAX_EXPR_DEPTH` と `decode_expr` | 深度 `4097` 到達時（残余予算 `0`）の即時拒否 |
| `Emet.McoreIr.mcoreIr_depth_4096_bounded` | `src/compiler/mcore_ir.rs` の `check_expr_depth` と `decode_expr` | 初期予算 `4096` 下での `Closure`/`Perform`/`Handle`/`Resume` 含む復号有限停止性と深さ上限保証 |
| `Emet.McoreIr.handlerKind_tag_roundtrip` | `src/compiler/mcore_ir.rs` の `handler_kind_tag` と `decode_handler_kind` | `HandlerKind` ワイヤー形式タグ `0`/`1`/`2` の往復一致 |
| `Emet.McoreIr.classifyHandlerClause` | `src/effects.rs` の `classify_handler_clause` | `TailResumptive`、`Abortive`、および `GeneralCont` の静的分類モデル |
| `Emet.McoreIr.handlerKind_exhaustive` | `src/effects.rs` の `classify_handler_clause` | 任意のハンドラ節本体がいずれかの `HandlerKind` へ分類される網羅性 |
| `Emet.McoreIr.handlerKind_unique` | `src/effects.rs` の `classify_handler_clause` | `TailResumptive`、`Abortive`、および `GeneralCont` の相互排他的一意性 |
| `Emet.McoreIr.validHeaderFlags` / `v2_flags_within_known_mask` | `src/compiler/mcore_ir.rs` の `parse_frontend_core_binary` | `MCOR` v1（`flags = 0`）および v2（`flags <= 255`、`0x00FF`）のヘッダ検証境界（[ADR 0025](../adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0027](../adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0109](../adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0123](../adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0130](../adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)） |
| `Emet.McoreIr.validHostCallFlag` / `hostCall_requires_v2_and_flag` / `v1_rejects_hostCall_flag` | `src/compiler/mcore_ir.rs` の `decode_expr`（タグ `33`） | `HostCall`（タグ `33`）が `version = 2` かつ `MCORE_BIN_FLAG_HOST_CALL_V2`（`0x0080`）を要求し v1 を拒否する検証境界（[ADR 0123](../adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0130](../adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)） |
| `Emet.McoreIr.validValTypeTag` / `validPrimOpTag` | `src/compiler/mcore_ir.rs` の `decode_val_type` と `decode_prim_op` | v1（`ValType 0..=3`、`PrimOp 0..=13`）と v2（`ValType 0..=8`、`PrimOp 0..=65`）のタグ境界検証（[ADR 0027](../adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0109](../adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0113](../adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)） |
| `Emet.McoreIr.validInlineHintTag` / `inlineHintTag_bounded` | `src/compiler/mcore_ir.rs` の `decode_inline_hint` | `FrontendInlineHint` タグ `0..=3` の境界検証（[ADR 0109](../adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)） |
| `Emet.McoreIr.validBigIntWords` / `bigIntWords_bounded` | `src/compiler/mcore_ir.rs` の `MAX_EXACT_INT_WORDS` | `BigIntLit` の 64 ワード（4096 ビット）上限および 65 ワード以上拒否 |
| `Emet.McoreIr.mcoreIrV2_leaf_tags_depth_one` / `decodeExprFuel_depth_le` / `unassigned_tags_above_33_rejected` | `src/compiler/mcore_ir.rs` の `decode_expr` | v2 拡張タグ `25..=29`（`LetRec`、`FloatLit`、`While`、`Throw`、`TryCatch`）、`RecordMake`、`RecordGet`、`RecordSet`（タグ `30..=32`）、および `HostCall`（タグ `33`）を含むタグ `0..=33` の復号と深さ `4096` 停止性保証（[ADR 0027](../adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0123](../adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0130](../adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)、[ADR 0149](../adr/0149-lower-structural-records-to-mimoid.md)） |

## RFC 8949 最短 CBOR 符号化および深度境界モデル（Lean 4）

`peg-hs` rc8 の CBOR 出力を復号する際の RFC 8949 第 4.1 節（Preferred Serialization）最短ヘッダ往復一意性、非最短符号化および不定長と予約追加情報の拒否、ならびにコンテナ深度上限 `256` 下での有限停止性は、[formal/Cbor.lean](../../formal/Cbor.lean) で定義する（[ADR 0018](../adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md)）。
このモデルは、純粋 Rust 実装である [src/cbor.rs](../../src/cbor.rs) の `read_uint_arg`、`DEFAULT_MAX_CBOR_DEPTH`、および `parse_cbor_with_depth` に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `Emet.Cbor.encodeHead` | RFC 8949 第 4.1 節最短ヘッダ仕様 | 主の型と 64 ビット引数に対する最短ヘッダ符号化 |
| `Emet.Cbor.decodeHead` | `src/cbor.rs` の `CborDecoder::read_uint_arg` | 非最短符号化、不定長（`31`）、および予約 `info`（`28..=30`）の拒否 |
| `Emet.Cbor.decodeHead_encodeHead_roundtrip` | `src/cbor.rs` の `read_uint_arg` | 有効最短ヘッダの往復復元一致 |
| `Emet.Cbor.decodeHead_canonical_unique` | `src/cbor.rs` の `read_uint_arg` | 受理されるバイト列が最短符号化と一意に対応する性質 |
| `Emet.Cbor.decodeHead_rejects_non_shortest_24` | `src/cbor.rs` の `info = 24` 検査 | `24` 未満の値に対する `info = 24` 符号化の拒否 |
| `Emet.Cbor.decodeHead_rejects_indefinite_and_reserved` | `src/cbor.rs` の `info = 28..=31` 検査 | 不定長および予約追加情報の拒否 |
| `Emet.Cbor.cbor_depth_256_bounded` | `src/cbor.rs` の `DEFAULT_MAX_CBOR_DEPTH` と `parse_cbor_with_depth` | 深度上限 `256` 下での配列および写像復号の有限停止性 |
| `Emet.Cbor.cbor_depth_boundary_verified` | `src/cbor.rs` の深度境界検査 | 深さ `256` 受理と深さ `257` 拒否の境界停止性 |

## ロスレス CST フォーマッタの冪等性および停止性モデル（Lean 4）

`emet fmt` における連続空行の 1 行圧縮と先頭末尾空行除去、2 スペース単位のブロック字下げ計算、ならびに具象効果行整列の停止性および冪等性（`fmt (fmt d) = fmt d`）は、[formal/Fmt.lean](../../formal/Fmt.lean) で定義する（[ADR 0019](../adr/0019-lossless-cst-formatter-and-layout-completion.md)）。
このモデルは、純粋 Rust 実装である [src/fmt.rs](../../src/fmt.rs) の `format_source`、`format_source_with_cst`、`sort_effect_rows`、`insert_structural_newlines`、および `layout_and_render`、ならびに [src/syntax.rs](../../src/syntax.rs) の `scan_lossless_tokens` と `NewlineClassifier` に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `Emet.Fmt.squeezeBlanks` | `src/fmt.rs` の `layout_and_render`（`pending_blank`） | 先頭および末尾空行除去と連続空行 1 行圧縮の停止性 |
| `Emet.Fmt.squeezeBlanks_idempotent` | `src/fmt.rs` の `layout_and_render` | 連続空行圧縮の厳密冪等性 |
| `Emet.Fmt.layoutLines` | `src/fmt.rs` の `layout_and_render` と `src/syntax.rs` の `NewlineClassifier` | `SepNl`/`Nl` と `{`/`}` に基づく 2 スペース字下げの構造的停止性 |
| `Emet.Fmt.layoutStep_all_even` | `src/fmt.rs` の 2 スペース字下げ規則 | すべての出力行の字下げ幅が 2 の倍数となる性質 |
| `Emet.Fmt.layoutLines_idempotent` | `src/fmt.rs` の `layout_and_render` | レイアウト計算の厳密冪等性 |
| `Emet.Fmt.sortEff` と `Emet.Fmt.sortEffectRow` | `src/fmt.rs` の `sort_effect_rows` と `reorder_effect_inner` | 開放行尾部を保持した具象効果整列と整列済み固定点性 |
| `Emet.Fmt.sortEffectRow_idempotent` | `src/fmt.rs` の `sort_effect_rows` | 効果行整列の厳密冪等性 |
| `Emet.Fmt.fmt_idempotent` | `src/fmt.rs` の `format_source` と `format_source_with_cst` | 空入力、単一項目、連続空行、および既整列行を含む結合モデル全体の冪等性 |

## LSP UTF-16 位置変換モデル（Lean 4）

`emet lsp` における UTF-8 バイト位置と UTF-16 コード単位位置 `(line, character)` の変換境界、単調性、および任意の Unicode スカラー境界（BMP およびサロゲートペアと改行を含む）での往復対応は、[formal/LspUtf16.lean](../../formal/LspUtf16.lean) で定義する（[ADR 0021](../adr/0021-lsp-full-features-workspace-and-utf16.md)）。
このモデルは、純粋 Rust 実装である [src/lsp.rs](../../src/lsp.rs) の `utf8_offset_to_lsp_pos`、`lsp_pos_to_utf8_offset`、および `LspServer` の位置計算に対応する。

| Lean 4 モデル要素 | Rust 実装シンボル | 検証する性質 |
| --- | --- | --- |
| `Emet.LspUtf16.utf8ToUtf16Line_bound` | `src/lsp.rs` の `utf8_offset_to_lsp_pos` | 行内 UTF-16 列位置が常に行 UTF-16 上限内に収まる境界性 |
| `Emet.LspUtf16.lspPosToUtf8Offset_bound` | `src/lsp.rs` の `lsp_pos_to_utf8_offset` | 変換後の UTF-8 バイト位置が常にテキスト総バイト長以下に収まる境界性 |
| `Emet.LspUtf16.utf8OffsetToLspPos_mono` | `src/lsp.rs` の `utf8_offset_to_lsp_pos` | UTF-8 バイト順に対する辞書式 LSP 位置の単調非減少性 |
| `Emet.LspUtf16.lspPosToUtf8Offset_mono` | `src/lsp.rs` の `lsp_pos_to_utf8_offset` | 辞書式 LSP 位置順に対する UTF-8 バイト位置の単調非減少性 |
| `Emet.LspUtf16.utf8_lspPos_roundtrip` | `src/lsp.rs` の `utf8_offset_to_lsp_pos` と `lsp_pos_to_utf8_offset` | 任意のスカラー境界における UTF-8 から LSP 位置を経て UTF-8 へ戻る往復一致 |
| `Emet.LspUtf16.lspPos_utf8_roundtrip` | `src/lsp.rs` の `lsp_pos_to_utf8_offset` と `utf8_offset_to_lsp_pos` | 任意のスカラー境界における LSP 位置から UTF-8 を経て LSP 位置へ戻る往復一致 |

## CI と手元の検証境界

CI の Rust ジョブは外部ツールチェーン（`lean` および `tlc`）に依存せず `cargo test` でこれらの対応関係を検査する。
一方、[.github/workflows/formal.yml](../../.github/workflows/formal.yml) は [ADR 0015](../adr/0015-ci-formal-verification-and-nightly-issues.md) に基づき、[lean-toolchain](../../lean-toolchain)（`leanprover/lean4:v4.7.0`）および有界モデル設定（[formal/TestScheduler.cfg](../../formal/TestScheduler.cfg)、[formal/TestTimeoutAndModel.cfg](../../formal/TestTimeoutAndModel.cfg)、[formal/TlsHandshake.cfg](../../formal/TlsHandshake.cfg)）を用いて Lean 4 証明と TLA+ モデルを検証する。
`pull_request` では [scripts/ci/classify-changes.sh](../../scripts/ci/classify-changes.sh) により `docs_only=true` の場合に実行を省略し、それ以外のプルリクエスト、夜間スケジュール（`0 18 * * *`）、および `workflow_dispatch` では `sorry` / `admit` 不在検査、全 `formal/*.lean` の型検査、および全 `formal/*.tla` の `tlc2.TLC` モデル検査を実行する。
夜間スケジュール実行が失敗した場合は、既存の未解決 `formal-verification-failure` Issue の有無を確認し、既存 Issue があればコメントを追記し、無ければ新規 Issue を自動起票する。
ローカル環境に Lean 4 が導入されている場合は、`lean formal/Termination.lean`、`lean formal/Fmt.lean`、`lean formal/LspUtf16.lean`、`lean formal/McoreIr.lean`、`lean formal/Cbor.lean`、`lean formal/PathContainment.lean`、`lean formal/VdsoAndSyscall.lean`、`lean formal/DnsName.lean`、`lean formal/CryptoConstTime.lean`、および `lean formal/X509Verify.lean` によって証明の型検査を単独で実行できる。
