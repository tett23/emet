# mimoid MCOR 実行時のヒープ残留原因調査（2026-12-18）

## 概要

本調査の問いは、`mimoid`（`9e83e775edc8b42ed98643398831abf85bbd13b5`）がコンパイルした `Emet.mcor`（`peghs_parse_cbor_cst`）において、実行中および `__mimoid_drop(tup)` 呼び出し後も `__mimoid_heap_in_use()` が回収されない根本原因を特定することである。`<empty>` 入力で `1,643,720 B`、`stdlib/List.emet` 入力で `1,182,818,400 B`（実行時間 `11.17 s`）が残留する現象について、`mimoid` の Perceus RC・IR 低水準化・ネイティブコード生成・実行時ヒープグラフを調査した。

調査の結果、フリーリスト再利用と `__mimoid_heap_in_use()` のバイト数計上は正常であり、残留は **7 つの RC・IR 低水準化・ネイティブコード生成上の欠陥** の複合によって発生していると判明した。最大の要因は `SsaTerm::TailApplyClosure` に対する Perceus RC（`Dup`/`Drop`）の完全欠落（`<empty>` 残留の 64.3%）と、循環 `LetRec` / 自己参照サンク（`newtype P` ラップ相互再帰を含む 468 SCC）への無条件 `SsaInst::MakeImmortal` 付与である。さらに、`mimoid` ローカル `HEAD`（`a720436ef13787fef3dd722f2727c1bedb6affe9`）を実コード確認した結果、`tett23/mimoid ADR 0127`（`13824bf`）で修正されたのは #3（`RefNew` / `RefSet` / `ArraySet` の二重 `Dup`）のみであり、#1・#2・#4・#5・#6・#7 はすべて未修正と確定した。

加えて、#1〜#7 と `newtype P` ラップサイクルをすべて解消する実験パッチを適用した結果、`<empty>`・`Map.emet`・`ByteString.emet`・`Text.emet`・`List.emet` の全ケースで `__mimoid_drop(tup)` 後の残留が **`0 B`** になることを実測で確認した。100% 完全ヒープ走査（`overflow=0`、`unreached=0 B`）により、これら 7 要因以外に第 8 のリーク要因は存在しないことも確定した。

## 範囲と方法

調査対象は `mimoid` 固定コミット `9e83e775edc8b42ed98643398831abf85bbd13b5`（展開先 `/Users/tett23/.cargo/git/checkouts/mimoid-53834b80834f48be/9e83e77/`）および `mimoid` ローカル `HEAD` `a720436ef13787fef3dd722f2727c1bedb6affe9`（`/Users/tett23/repositories/src/github.com/tett23/mimoid`）の `crates/mimoid-ir/`、`crates/mimoid-native/`、`crates/mimoid-wasm/`、`languages/haskell/` と、`emet` `.worktrees/impl-adr-0071-v2` の FFI 境界である。対象外は外部 GC の導入および `peg-hs` 上流アルゴリズムの変更である。

調査方法は静的コード読解と実測プローブの併用である。元リポジトリは無変更のまま、一時複製（`/tmp/mimoid_exp*`）と計測ハーネス（`/tmp/mimoid_probe*`、`mmap_hook2.c` 131,072 スロット + O(1) ハッシュ、`probe_stack.c` による 64 MiB スタック消費バイト計測）を用いて全アリーナと全専用 `mmap` の生存オブジェクトグラフを 100% 走査した。

```mermaid
flowchart TD
  Call["peghs_parse_cbor_cst(arg: Unknown, rc=1)"] --> Entry["公開 FFI 境界: #5 borrowed 扱いで arg 残留"]
  Call --> TailApply["TailApplyClosure (2,778箇所): #1 RC 欠落と中間 PAP 漏れ"]
  Call --> LetRec["LetRec / newtype P 相互再帰 (468 SCC): #2 MakeImmortal 固定"]
  Call --> Mut["RefNew / RefSet / ArraySet: #3 二重 Dup (HEAD `tett23/mimoid ADR 0127` で修正済)"]
  Call --> Apply1["__mimoid_apply1(TAG_THUNK): #4 強制後クロージャ Drop 漏れ"]
  Call --> TailCall["TailCall: #7 borrowed 引数を moved 扱いし Drop 漏れ"]
  LetRec --> PegStore["Emet.Grammar.Peg'Store (407フィールド): #6 arity>32 ptr_mask 打ち切り"]
  TailApply --> Leak["__mimoid_drop 後もヒープ残留 (未修正時)"]
  LetRec --> Leak
  Apply1 --> Leak
  Entry --> Leak
  TailCall --> Leak
  PegStore -. "解放時に 375 子要素がリーク" .-> Leak
  Leak --> Fixed["#1-#7 解消実験パッチで全ケース leaked = 0 B"]
```

## 詳細

### 特定された 7 つの欠陥と `HEAD` での状態

| ID | 欠陥 | 確認した事実とメカニズム | 根拠（`9e83e77` / `HEAD` `a720436`） | `HEAD` 状況 |
| --- | --- | --- | --- | --- |
| #1 | `TailApplyClosure` の RC 欠落と中間 PAP 漏れ | `is_trampoline_candidate_func` が全 `TailApplyClosure` 保持関数を登録し、`expand_non_transferring_tail_calls` が展開をスキップする。`insert_perceus_rc_in_func` も `_ => {}` に落ちるため `Dup`/`Drop` が入らない。さらに `args.len() >= 2` ループで中間 PAP を `__mimoid_drop` せず上書きする。 | `mssa.rs:7673-7680, 7690, 7718-7742, 7996-8162`（`HEAD`: `7764-7771, 7781-7833, 8253`）、`aarch64.rs:6188-6194`、`x86_64.rs:6369-6376` | **未修正** |
| #2 | 循環 `LetRec` / `newtype P` ラップ相互再帰への `MakeImmortal` | `lower_bind_group` がローカル再帰関数を `CycleMode::Blackhole` 付き `let_rec` と自己捕捉 `Closure`（または `P(...)` ラップの相互再帰サンク `suffixes` / `manyMemoS`）に変換し、`mssa` が毎回 `MakeImmortal`（`rc = i32::MAX`）を発行する。 | `lower.rs:2559-2574`、`mssa.rs:1366, 1564, 1737, 1749, 1767`（`HEAD`: `1374, 1542, 1573, 1746, 1758, 1776`）、`aarch64.rs:5191-5199` | **未修正** |
| #3 | `RefNew` / `RefSet` / `ArraySet` の二重 `Dup` | `perceus_inst_consuming_args` が格納値を消費指定して MSSA 側で `Dup` する一方、ネイティブ側でも `__mimoid_dup` を呼んでいた。 | `mssa.rs:7781-7795`、`aarch64.rs:2756, 2815, 2933`、`x86_64.rs:2845, 2907, 3030` | **修正済み**（`tett23/mimoid ADR 0127` `13824bf`） |
| #4 | `__mimoid_apply1` の `TAG_THUNK` 強制後 `Drop` 漏れ | `clo` が `TAG_THUNK` のとき `__mimoid_force` は所有権付き（`__mimoid_dup` 済み）の `real_clo` を返すが、飽和ディスパッチおよび部分適用リターンのいずれでも `real_clo` を `__mimoid_drop` しない。 | `aarch64.rs:1887-1972`（`HEAD`: `1920-2005`）、`x86_64.rs:1970-2063`（`HEAD`: `2004-2097`） | **未修正** |
| #5 | 公開 FFI 引数 `peghs_parse_cbor_cst` の所有権不一致 | `lower.rs` が引数を `FrontendValType::Unknown` として生成し、`insert_perceus_rc` は `ValType::Bytes` 以外は `borrowed` と扱う。Rust 側が `rc = 1`（所有権移譲）で渡した入力 `TAG_BYTEARRAY` が常に +1 RC 残留する。 | `lower.rs:980-982`、`mssa.rs:8309-8326`（`HEAD`: `8442-8474`）、`emet/src/parser_backend.rs:182, 193-202, 243` | **未修正** |
| #6 | 大アリティコンストラクタの 32-bit `ptr_mask` 打ち切り | `emit_init_con_fields` が `ptr_mask` を `u32`（`idx < 32`）で生成し、`__mimoid_drop` の `mask_loop` も 32-bit のみ走査する。407 フィールドの `Peg'Store` 解放時にフィールド `32..406`（375 子要素）がリークする。 | `aarch64.rs:1561-1602, 6024-6038`（`HEAD`: `1582-1615, 6207-6221`）、`x86_64.rs:6270-6283`（`HEAD`: `1640-1680, 6459-6473`）、`wasm.rs`（`HEAD`: `2135-2175, 7725-7745`） | **未修正** |
| #7 | `SsaTerm::TailCall` の `borrowed` 引数 `Drop` 漏れ | `callee_borrowed` に含まれる引数でも `!borrowed_vregs.contains(&a)` なら `moved` に入る一方 `Dup` は出されないため、`Drop` が抑止される。また `is_pub` 関数（Haskell トップレベル関数すべて）は展開されない。 | `mssa.rs:7720-7726, 8002-8034`（`HEAD`: `7811-7817, 8102-8107`）、`lower.rs:980-982` | **未修正** |

フリーリストと計測機構の切り分けも実施した。`__mimoid_alloc` と `__mimoid_free_cell`（`aarch64.rs:940-1070, 1625-1694`、および `x86_64.rs:985-1065, 1695-1775`）は `<= 256 B` ブロック回収時に `DATA_OFF_HEAP_USED` を減算し、`> 256 B` の専用 `mmap` ブロックも `_munmap` とともに減算する。`__mimoid_force`（`aarch64.rs:2150-2151, 2278-2279`）もキャッシュ置換時に旧クロージャを正しく `__mimoid_drop` しており、ランタイムのヒープ勘定自体は正常である。

### 解消アプローチの比較と #1 方式の実測比較

| 対象課題 | 修正アプローチ | 主な変更箇所 | 効果 | 副作用・トレードオフ |
| --- | --- | --- | --- | --- |
| #1 `TailApplyClosure` | (A) `expand_non_transferring_tail_calls` で全展開 | `mssa.rs:7673-7760` | 全ケース `leaked = 0 B` | 末尾呼出最適化は消えるが、`List.emet` の `peak_stack` 増は +391 KiB（`4,834.7 -> 5,216.5 KiB`）に留まる |
| #1 `TailApplyClosure` | (B1) 選択的展開（`args.len() >= 2` または owned 値時のみ展開） | `mssa.rs:7673-7760, 7996-8162` | 全ケース `leaked = 0 B` | `Emet.mcor` 上のほぼすべての `TailApplyClosure` が条件に該当するため生成バイナリ・`peak_stack` とも (A) と同一 |
| #1 `TailApplyClosure` | (B2) `lower_trampolines`（`TAG_TRAMP_MORE` + `ApplyBounce`、オフバイワン修正含む） | `mssa.rs:4645-4765, 5373-5472, 5820` | 全ケース `leaked = 0 B` | `TAG_TRAMP_MORE` 確保解放により `List.emet` が `26.05s`（約 2.5 倍）に鈍化し、成果物も +2.0 MB 増。PEG 非末尾再帰下降が主因のため `peak_stack` は `5,407.4 KiB` へ微増 |
| #2 `MakeImmortal` | `break_cyclic_closure_letrecs`（素の `Closure` SCC と `P(...)` ラップ相互再帰 SCC の非循環化） | `lower.rs:2559-2574`、`mssa.rs:1720-1772` | 468 SCC を非循環化し、`MakeImmortal` 固定を完全解消 | 相互再帰データ（非クロージャ循環サンク）のみ別途循環対策を維持 |
| #4 `__mimoid_apply1` | `__mimoid_force` が返した `real_clo` を飽和後・部分適用後に `__mimoid_drop` | `aarch64.rs:1887-1972`、`x86_64.rs:1970-2063` | サンク包み高階関数適用時のクロージャリーク解消 | 飽和時の末尾分岐を `bl` + `drop` に変更する必要がある（サンク経由時のみ） |
| #5 `peghs_parse_cbor_cst` | 内部参照されない `is_pub` FFI エントリ関数の全引数を owned 化（または `ValType::Bytes` 明示） | `mssa.rs:8309-8326` または `lower.rs:980-982` | 入力 `TAG_BYTEARRAY` の残留ゼロ化 | Rust 側の `rc=1` 移譲規約とそのまま整合 |
| #6 `arity > 32` `ptr_mask` | `tag != TAG_THUNK && arity > 32` で非タグ付ポインタ判別による全フィールド走査、または拡張ビットマップ | `aarch64.rs:1561-1602, 6024-6038`、`x86_64.rs:6270-6283`、`wasm.rs:7544-7561` | 407 フィールドの `Peg'Store` 解放時の 375 子要素リークを防止 | 全フィールド走査は uniform boxing が前提のため拡張ビットマップがより安全 |
| #7 `TailCall` | 非展開 `TailCall` 先へ owned 引数が渡る場合の `callee.borrowed_params` 除去 | `mssa.rs:7720-7726, 8002-8034` | `pub` 関数や自己再帰 `TailCall` での所有引数リーク解消 | 末尾呼出を維持したまま owned 規約で統一可能 |

## 再現と検証結果

実行環境は macOS arm64（`aarch64-apple-darwin`）、`StaticLib`、`CompileOptions::for_embedding()`（`ConcurrencyMode::SingleThread`, `optimize: true`）、64 MiB ワーカースタックである。`Emet.mcor` のベースライン統計は `Frontend funcs: 6348, ctors: 181`、`MakeImmortal`: 472（`MakeClosure` 468、`AllocThunk` 4）、`TailApplyClosure`: 2,778、`ApplyClosure`: 6,703、`AllocThunk`: 14,012、`DropReuse`: 0 であった。

### 100% 完全ヒープ走査による第 8 要因の不在証明

中間パッチ（#1(A)+#3+#4+#6）適用後の `stdlib/List.emet` 残余 `258,197,352 B` について、`mmap_hook2.c`（131,072 スロット、`overflow=0`）と `list_graph2` で全ヒープを走査した。その結果、`immortal_roots=546,409` が生存オブジェクト全量（`4,636,879` 個・`258,197,352 B`）を保持し、`CLOSURE=0`、`THUNK=0`、`MUTARRAY=0`、`BARR=1 (8,192 B = 入力 arg)`、`unreached=0 B` となり、第 8 のリーク要因が存在しないことが確定した。

続いて素の `Closure` SCC 解消 + #5 + #7 を追加したところ残余は `49,886,784 B` へ減少し、クロスアリーナフリーリスト誤計上を除外した `list_graph3` 走査で `heap_in_use = 49,886,784 B == live_sum`（`immortal_roots=18,904 -> 1,514,231 objs`、`over_roots=0`、`unreached=0 B`）となった。全サンプル（`tag=0x54484e4b`, `bsz=32`）の追跡により、`Peg__Runtime__Internal__suffixes`（`mssa.ir:35361-35387`）と `manyMemoS`（`mssa.ir:35703-35726`）の `newtype P` ラップ相互再帰が `AllocThunk` + `MakeImmortal` を生成していたと特定した。

### 全解消パッチ適用後の実測（`leaked = 0 B`）

`/tmp/mimoid_exp2` に #1〜#7 と `newtype P` ラップサイクル解消（`break_cyclic_closure_letrecs: broken=468, total_funcs=5362`, `artifact=27,310,376 B`, `rc_drops_emitted=108,114`）を適用し、`/tmp/mimoid_probe3/probe_multi` で計測した結果、全ケースで **`after_drop = 0`、`leaked = 0`** となった。

| ケース | 入力 (B) | CBOR 出力 (B) | ベースライン残留 (B) | 全解消後 `after_parse` (B) | 全解消後 `after_drop` / `leaked` (B) | 実行時間 `dt` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `<empty>` #0 | 0 | 121 | 1,643,720 | 352 | **0** | 0.0263s |
| `<empty>` #1 | 0 | 121 | 1,643,720 | 352 | **0** | 0.0084s |
| `<empty>` #2 | 0 | 121 | 1,643,720 | 352 | **0** | 0.0091s |
| `Map.emet` | 1,515 | 205,482 | — | 208,992 | **0** | 4.4676s |
| `ByteString.emet` | 2,269 | 205,101 | — | 208,992 | **0** | 4.6560s |
| `Text.emet` | 2,403 | 264,179 | — | 266,336 | **0** | 3.5773s |
| `List.emet` | 6,607 | 988,154 | 1,182,818,400 | 991,328 | **0** | 15.9619s |

### #1 方式別の速度・スタック・ヒープ比較（`probe_stack.c` 実測）

| 方式 | `trampolines_lowered` | `<empty>` `dt` / `leaked` / `peak_stack` | `List.emet` `dt` / `leaked` / `peak_stack` | `artifact` サイズ |
| --- | ---: | --- | --- | ---: |
| Baseline (`9e83e77`, #1〜#7 未修正) | 2 | 0.0277s / 1,643,720 B / 60,704 B (59.3 KiB) | 24.5985s / 1,182,818,400 B / 4,950,704 B (4,834.7 KiB) | 27,026,192 B |
| **(A) 全非末尾展開 (`probe3`)** | 2 | 0.0260s / **0 B** / 60,864 B (59.4 KiB) | 17.6585s / **0 B** / 5,341,712 B (5,216.5 KiB) | 27,310,376 B |
| **(B1) 選択的展開 (`probe4`)** | 2 | 0.0175s / **0 B** / 60,864 B (59.4 KiB) | 10.4272s / **0 B** / 5,341,712 B (5,216.5 KiB) | 27,310,376 B |
| **(B2) `lower_trampolines` (`probe5`)** | 2,758 | 0.0284s / **0 B** / 60,960 B (59.5 KiB) | 26.0516s / **0 B** / 5,537,200 B (5,407.4 KiB) | 29,335,752 B |

`List.emet` で `peak_stack` が約 5.0〜5.4 MiB に達する主因は `TailApplyClosure` ではなく PEG パーサ自体の非末尾再帰下降（`evalBody_` ↔ `chunkLookupRes_` 等の `Call` / `ApplyClosure` / `__mimoid_force`）であり、#1 は (A) / (B1) 方式が実行時間・スタック・バイナリサイズともに最も均衡している。

## 参考文献

- [P1] `tett23/mimoid` 固定コミット `9e83e775edc8b42ed98643398831abf85bbd13b5`（展開先 `/Users/tett23/.cargo/git/checkouts/mimoid-53834b80834f48be/9e83e77/`）:
  - `crates/mimoid-ir/src/mssa.rs:1345-1380, 1550-1575, 1720-1780, 4645-4765, 5373-5472, 5740-5830, 7673-7805, 7995-8175, 8308-8326`
  - `crates/mimoid-native/src/aarch64.rs:940-1070, 1505-1694, 1873-2320, 2580-2656, 2745-2944, 6010-6043, 6182-6207, 6313-6351`
  - `crates/mimoid-native/src/x86_64.rs:985-1065, 1695-1775, 1970-2063, 2835-2915, 3006-3041, 6270-6283, 6363-6390, 6457-6501`
  - `crates/mimoid-wasm/src/wasm.rs:7544-7561`
  - `languages/haskell/src/lower.rs:980-982, 2559-2574`
  - `languages/haskell/lib/GHC/ST.hs:12-26`
- [P2] `tett23/mimoid` ローカル `HEAD` `a720436ef13787fef3dd722f2727c1bedb6affe9`（`/Users/tett23/repositories/src/github.com/tett23/mimoid`）:
  - `crates/mimoid-ir/src/mssa.rs:1374, 1542, 1573, 1746, 1758, 1776, 7764-7850, 8089-8126, 8253, 8442-8474`
  - `crates/mimoid-native/src/aarch64.rs:1582-1615, 1920-2005, 6207-6221, 6365-6390`
  - `crates/mimoid-native/src/x86_64.rs:1640-1680, 2004-2097, 6459-6473, 6552-6579`
  - `crates/mimoid-wasm/src/wasm.rs:2135-2175, 7725-7745`
  - `13824bf88bb6b63517b0329a9059f09e6a04a50c`（`tett23/mimoid ADR 0127`: `RefNew`/`RefSet`/`ArraySet` 二重 `Dup` 修正）
- [P3] `tett23/emet` `.worktrees/impl-adr-0071-v2`（基点 `24b6c51`）:
  - `Cargo.toml:13-18`、`Cargo.lock`、`build.rs:75-143`、`src/parser_backend.rs:166-265`
