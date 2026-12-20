# ADR 0129: プロセス全体のパーサコールバックの解放後参照防止と単体テストの分離

Status: accepted-pending

## 文脈

`emet` の `cargo test --lib --locked` を既定の並列実行で走らせた際、過去の実行で `SIGSEGV` が発生していた。
一方、[.github/workflows/ci.yml](../../.github/workflows/ci.yml) の `rust-test`（74 行目）および `rust-windows`（274 行目）はいずれも `--test-threads=1` を指定していない。

当初は `libpeghs` の GHC ランタイム初期化競合が疑われたが、クラッシュレポートとコードの調査により、原因は `libpeghs` ではないことが判明した。
原因は、`src/parser_backend.rs` のプロセス全体のコールバック登録 `CALLBACK` が呼び出し完了までロックを保持しない構造と、`src/cst.rs` の単体テスト `adr0063_i7_callback_errors_reach_caller` がその `CALLBACK` を並列テストの実行中に一時的に書き換えて解放することの組み合わせである。

この欠陥は解放後参照による `SIGSEGV` だけでなく、並列実行中の標準ライブラリ読み込みがモックコールバックを拾って `PARSED_STDLIB` キャッシュを欠損状態のまま固定する不具合も引き起こす。
本 ADR では、`CALLBACK` の読み書きロック化による寿命保証と、単体テストからのプロセス全体状態変更の排除を定める。

## 調査した事項

`tett23/emet`（`145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`）におけるクラッシュ記録、ソースコード、および再実行結果を確認した事実は次のとおりである。

### 1. クラッシュレポートの解析

`/Users/tett23/Library/Logs/DiagnosticReports/emet-e13f44f3e9015123-2026-12-20-180543.ips`（採取時刻 `2026-12-20 18:05:41.4800 +0900`）は、`EXC_BAD_ACCESS`（`SIGSEGV`、`KERN_INVALID_ADDRESS at 0x0000000000000007`）を記録していた。
ロード済みイメージ一覧に `libpeghs` は含まれていなかった（`libpeghs loaded: False`）。

クラッシュしたスレッド `cst::adr0068::adr0068_i1_error_free_sources_match_records` のスタックは次の経路だった。

- `src/cst.rs:3997`（`adr0068::outcomes` の `OnceLock` 初期化）から `src/cst.rs:4007`（`peg_record` 呼び出し）へ進んだ。
- `src/cst.rs:3515`（`peg_record`）から `src/parser_backend.rs:58`（`HostParser::parse`）を呼び出した。
- `src/cst.rs:3784`（`adr0063::test_parse` の `state.cbor.clone().into_boxed_slice()`）で `copy_nonoverlapping` と `_platform_memmove` を経由して不正アドレス `0x7` を読み取り、クラッシュした。

同じ時点の別スレッド（T5 から T10、`adr0068_i5_nesting_limit_counts_syntax_levels` および `eval::packed_*` テスト）はいずれも `src/parser_backend.rs:278`（`parse_with_cli`）を実行中だった。

### 2. `CALLBACK` とテストコードの競合構造

`src/parser_backend.rs` はプロセス全体のコールバックを次の構造で管理している。

- `src/parser_backend.rs:135` は `static CALLBACK: Mutex<Option<HostParser>> = Mutex::new(None);` を持つ。
- `HostParser`（`src/parser_backend.rs:34-43`）は `Copy` 型であり、生ポインタ `user: *mut c_void` をそのまま保持する。
- `registered_callback`（`src/parser_backend.rs:151-153`）は `HostParser` をコピーした直後に `Mutex` を解放する。
- `select_backend`（`src/parser_backend.rs:207-210`）は `libpeghs` や CLI より先に `registered_callback()` を返し、`parse_source`（`src/parser_backend.rs:240-242`）はロックを保持せずに `HostParser::parse` を呼ぶ。
- `src/ffi.rs:820-824` の安全要件は、`parse` と `free` が「コールバックがクリアまたは置換されるまで」有効であることをホストへ求めている。しかし、現在の実装では `emet_clear_parser_callback`（`src/ffi.rs:843-846`）または `emet_set_parser_callback`（`src/ffi.rs:825-839`）が進行中の `HostParser::parse` を待たずに戻るため、呼び出し元が直後に `user` を解放すると解放後参照が発生する。

`src/cst.rs` の単体テストはこの競合を直接踏む実装になっている。

- `adr0063::adr0063_i7_callback_errors_reach_caller`（`src/cst.rs:3837-3862`）はモジュール局所の `GLOBAL: Mutex<()>`（`src/cst.rs:3460`）だけを取得し、ヒープ上の `CallbackState`（3841 から 3846 行目）の生ポインタを `set_parser_callback`（3850 行目）で登録して `parse_module_peg`（3852 行目）を呼んだ後、`clear_parser_callback`（3853 行目）を呼んで関数末尾で `state` を解放する。さらに 3852 行目がパニックすると 3853 行目の解除は実行されない。
- `adr0063::adr0063_i5_no_backend`（`src/cst.rs:3627-3649`）および `adr0063::adr0026_i3_explicit_libpeghs_failure_does_not_fall_back_to_cli`（`src/cst.rs:3655-3665`）は `GLOBAL` を保持するが、`clear_parser_callback()` を呼んでいる（3631 行目、3659 行目）。
- 一方、`adr0068::outcomes`（`src/cst.rs:3994-4007`）、`adr0068::adr0068_i5_nesting_limit_counts_syntax_levels`（`src/cst.rs:4165-4175`）、および `eval::*` の各テスト（`try_parse_module`、`src/cst.rs:290-298`）は `GLOBAL` を取得しない。
- `adr0063::any_backend`（`src/cst.rs:3495-3499`）は `LIBPEGHS` と `PEG_HS` のいずれも見つからないとき `select_backend(&Discovery::default())`（3498 行目）へ落ちる。また `try_parse_module` は `LIBPEGHS` の有無にかかわらず `parse_source`（`src/parser_backend.rs:240-242`）経由で `registered_callback()` を最優先で確認する。

なお、統合テストでは `tests/adr0072.rs:475` と `tests/adr0075.rs:454` が `set_parser_callback` を呼ぶが、これらは別バイナリであり単体テストバイナリとはプロセスを共有しない。

### 3. `libpeghs` の確認とローカル再実行結果

参考として `libpeghs.dylib`（`$HOME/.local/opt/emet-peg-hs-758ba17/lib/shared/libpeghs.dylib`）を確認したところ、`otool -L` はスレッド対応の `libHSrts-1.0.2_thr-ghc9.10.3.dylib` をリンクしていた。
また `tett23/peg-hs` の `packages/peg-clib/cbits/peghs.c:21-34` は `pthread_once` で GHC RTS を一度だけ初期化している。

ローカルでの実行結果は次のとおりである。

- 1 回目（`LIBPEGHS` と `PEG_HS` を設定、`cargo test --lib --locked`）: 終了コード `0`、`85 passed; 0 failed`（`34.75s`）。
- 2 回目（同条件、`cargo test --lib --locked`）: 終了コード `0`、`85 passed; 0 failed`（`65.09s`）。
- 3 回目（`env -u LIBPEGHS`、`PEG_HS` を設定し `target/debug/build/emet/e13f44f3e9015123/out/emet-e13f44f3e9015123 adr0063_i7 adr0068_i5 adr0051` を実行）: 終了コード `101`、`8 passed; 3 failed`（`59.33s`）。

3 回目で失敗した 3 テスト（`eval::packed_bytes_tests::adr0051_a2_bytes_return_spread_is_charged_as_list`、`compiler::mssa::packed_bytes_tests::adr0051_a2_vm_bytes_public_round_trip`、`compiler::mssa::packed_bytes_tests::adr0051_a2_vm_bytes_operations_match_direct_evaluation`）は、いずれも `E02101: cannot apply non-function of type Unit` でパニックした。
`src/stdlib.rs:7221-7236` の `parse_stdlib_modules_with` は、回復した構文エラーで `bag.has_errors(false)` が真になった標準ライブラリモジュールを `map` へ入れずに `Ok(map)` を返す。
そのため、別スレッドが `adr0063_i7_callback_errors_reach_caller` の一時コールバックで標準ライブラリを解析して `PARSED_STDLIB`（`src/stdlib.rs:7242-7249`）を初期化したことが、この 3 件の失敗の直接の経路として整合する。

ただし、3 回目では `SIGSEGV` 自体は再現しておらず、`SIGSEGV` の直接根拠は上記クラッシュレポート（`emet-e13f44f3e9015123-2026-12-20-180543.ips`）である。
また、[.github/workflows/ci.yml](../../.github/workflows/ci.yml) の `rust-windows`（257 行目、274 行目）は `peg-hs-env.sh cli` だけを使うため、`LIBPEGHS` がない条件で同じ競合に晒される。

## 実装すること

### 1. `src/parser_backend.rs` でのコールバック寿命の保護

`src/parser_backend.rs:135` の `CALLBACK` を、`RwLock<Option<HostParser>>` を包む内部型 `CallbackSlot` として実装する。
`set_parser_callback` と `clear_parser_callback` は書き込みロックを取得して値を更新または削除し、進行中のコールバック呼び出しが完了するまで復帰しない。

`parse_source`（`src/parser_backend.rs:240-242`）は、`CallbackSlot::with_callback` で読み取りロックを保持したまま `HostParser::parse` を呼び出す。
コールバックが未登録のときは読み取りロックを即座に解放してから、`libpeghs` および外部 CLI の選択と解析を行う。
これにより、公開型 `HostParser`（`Copy`）および `ParserBackend::Callback(HostParser)` の互換性を保ちつつ、`src/ffi.rs:820-824` の安全要件（クリアまたは置換が戻るまで有効であれば安全）を `parse_source` 経路で満たす。

あわせて、`src/ffi.rs:820-824` の doc コメントと `src/parser_backend.rs` の doc コメントに、コールバック内部から同一スレッドで `set_parser_callback` または `clear_parser_callback` を再入呼び出ししてはならないことを明記する。

### 2. 単体テストからのグローバル `CALLBACK` 操作の排除

`src/cst.rs` に `pub(crate) fn parse_module_with_backend(file: &str, source: &str, backend: &ParserBackend, bag: &mut DiagnosticBag) -> Option<Module>` を追加し、`try_parse_module`（`src/cst.rs:290-298`）と変換処理を共通化する。

`adr0063::adr0063_i7_callback_errors_reach_caller`（`src/cst.rs:3837-3862`）は、`set_parser_callback` と `clear_parser_callback` を呼ばず、`ParserBackend::Callback(HostParser::new(test_parse, test_free, user))` を直接 `parse_module_with_backend` へ渡す形に変更する。
また、`adr0063::adr0063_i5_no_backend`（`src/cst.rs:3627-3649`）および `adr0063::adr0026_i3_explicit_libpeghs_failure_does_not_fall_back_to_cli`（`src/cst.rs:3655-3665`）から `clear_parser_callback()` 呼び出しを除去し、`src/lib.rs` 単体テスト内のいずれのテストもプロセス全体の `CALLBACK` を変更しない構成にする。

あわせて、`src/parser_backend.rs` に局所的な `CallbackSlot` を用いた並列単体テストを追加し、読み取りロック下のコールバック実行中に別スレッドの `clear` がブロックされ、コールバック終了後にのみ復帰することを検証する。

## 実装しないこと

- `cargo test` や [.github/workflows/ci.yml](../../.github/workflows/ci.yml) に `--test-threads=1` を追加して並列競合を隠すことは行わない。
- 公開型 `HostParser` の `Copy` 実装や `ParserBackend::Callback(HostParser)` バリアントの削除といった破壊的 API 変更は行わない。
- `libpeghs` および `tett23/peg-hs` 側の変更は行わない（今回のクラッシュ原因が `libpeghs` ではないため）。
- `src/stdlib.rs:7221-7236` の `parse_stdlib_modules_with` が構文エラーを含む標準モジュールをスキップして `Ok(map)` を返す挙動自体の変更は本 ADR の範囲外とし、必要であれば別 ADR で扱う。
- `tests/adr0072.rs:475` と `tests/adr0075.rs:454` は別プロセスの統合テストバイナリであるため変更しない。

## 型とデータ構造

`src/parser_backend.rs` に追加する内部型は次のとおりである。

```rust
struct CallbackSlot(RwLock<Option<HostParser>>);

impl CallbackSlot {
    const fn new() -> Self {
        Self(RwLock::new(None))
    }

    fn set(&self, host: HostParser) {
        let mut slot = self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(host);
    }

    fn clear(&self) {
        let mut slot = self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
    }

    fn get(&self) -> Option<HostParser> {
        *self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn with_callback<R>(&self, f: impl FnOnce(&HostParser) -> R) -> Option<R> {
        let guard = self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map(f)
    }
}
```

## 不変条件

- I1: `CallbackSlot::with_callback` が `Some(&host)` のクロージャを実行している間、別スレッドから呼ばれた `CallbackSlot::clear` および `CallbackSlot::set` はクロージャが返るまで復帰しない。
- I2: `CallbackSlot` が `None` のとき、`parse_source` は書き込みロックをブロックせずに `libpeghs` または外部 CLI へ進む。
- I3: `src/lib.rs` の単体テスト群（`adr0063`、`adr0068`、`eval::*`、`compiler::*` を含む）はいずれもプロセス全体の `CALLBACK` を変更せず、並列実行で他テストの `parse_source` や `PARSED_STDLIB` 初期化へモックコールバックを混入させない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `CallbackSlot` にコールバックを登録し、別スレッドが `with_callback` 内で待機している間に `clear` を呼ぶ | `clear` は待機を続け、`with_callback` 終了後に初めて復帰し、直後の `get()` は `None` を返す | I1 |
| `CallbackSlot` にコールバックを登録し、`with_callback` 実行中に別スレッドが `set` で置換する | `set` は `with_callback` 終了後に初めて復帰し、置換前の `HostParser` が途中で無効化されない | I1 |
| `CallbackSlot` が `None` の状態で `parse_source` を呼ぶ | `with_callback` は即座に `None` を返してロックを解放し、`libpeghs` または CLI で解析する | I2 |
| `LIBPEGHS` 未設定かつ `PEG_HS` 設定で `cargo test --lib --locked` を並列実行する | `adr0063_i7` のコールバックが他テストへ漏れず、`SIGSEGV` も `E02101` の標準ライブラリ欠損も発生しない | I3 |
| `LIBPEGHS` と `PEG_HS` の両方を設定して `cargo test --lib --locked` を並列実行する | 全単体テストが成功する | I3 |

## 受けいれ条件

- A1: `src/parser_backend.rs` に `CallbackSlot` が実装され、`parse_source`、`set_parser_callback`、`clear_parser_callback` がこれを使用する。
- A2: `src/parser_backend.rs` の単体テストが `I1` と `I2` を検証し通過する。
- A3: `src/cst.rs` の `adr0063_i7_callback_errors_reach_caller` が `parse_module_with_backend` を使用し、`adr0063_i5_no_backend` および `adr0026_i3_explicit_libpeghs_failure_does_not_fall_back_to_cli` を含め、`src/lib.rs` の単体テストから `set_parser_callback` / `clear_parser_callback` 呼び出しが除去されている。
- A4: `LIBPEGHS` 設定時および `env -u LIBPEGHS` かつ `PEG_HS` 設定時の双方で、並列 `cargo test --lib --locked` が終了コード `0` で通過する。
- A5: `src/ffi.rs:820-824` と `src/parser_backend.rs` に再入禁止の注意書きが記載されている。

## テスト設計

- `src/parser_backend.rs` に `#[cfg(test)] mod tests` を追加し、次の単体テストを実装する。
  - `adr0129_i1_callback_slot_clear_waits_for_inflight_call`: `CallbackSlot` にコールバックを登録し、`std::thread::scope` 内でコールバックが `Barrier` に到達した後に別スレッドが `clear()` を呼び、`clear()` が完了フラグより先に終わらないことを検証する。
  - `adr0129_i1_callback_slot_set_waits_for_inflight_call`: 同様に `clear()` の代わりに `set()` で差し替える場合も完了を待つことを検証する。
  - `adr0129_i2_empty_callback_slot_returns_none`: 未登録時に `with_callback` が `None` を返しクロージャを呼ばないことを検証する。
- `src/cst.rs` の `adr0063::adr0063_i7_callback_errors_reach_caller` を `parse_module_with_backend` 呼び出しへ置き換え、既存の `E01009` 診断検証および `frees == 1` 検証を維持する。
- 受けいれ確認（`A4`）として、次の 2 条件で並列 `cargo test --lib --locked` を実行して成功を確認する。
  - `LIBPEGHS` と `PEG_HS` の双方を設定した状態。
  - `env -u LIBPEGHS` かつ `PEG_HS` を設定した状態（少なくとも `adr0063_i7 adr0068_i5 adr0051` フィルタおよび全件実行）。

## トレードオフ

`--test-threads=1` を CI や開発手順に強制する案は、`src/ffi.rs` に残る本番の解放後参照バグを修正できず、単体テストの実行時間も伸びるため採らない。
`CALLBACK` を `RwLock` 化する案はコールバック内部からの再入 `set` / `clear` でデッドロックする制約を伴うが、通常の C ABI ホストはコールバック中に自己登録を変更しないため、`src/ffi.rs:820-824` の契約を最小変更で守る妥当な選択である。
`select_backend` が返す公開 `ParserBackend::Callback(HostParser)` をそのまま呼び出す外部呼び出し元はロック保護の外に残るが、`HostParser` から `Copy` を外す破壊的変更を避ける代わりに、`parse_source` と内部テスト経路を確実に保護する方針とする。

## 参考文献

- [ADR 0063](0063-parse-sources-with-peg-hs.md)
- [ADR 0068](0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)
- `tett23/emet` `145f0d616b7be8ebd8ca6e98d5e6e8f880a062d3`: `src/parser_backend.rs:34-43,54-83,135-153,207-210,240-242,278`、`src/ffi.rs:820-846`、`src/cst.rs:279-298,3460,3495-3499,3515,3627-3665,3763-3792,3837-3862,3994-4007,4165-4175`、`src/stdlib.rs:7221-7249`、`.github/workflows/ci.yml:74,257,274`、`tests/adr0072.rs:475`、`tests/adr0075.rs:454`
- `tett23/peg-hs`: `packages/peg-clib/cbits/peghs.c:21-34`
- クラッシュレポート: `/Users/tett23/Library/Logs/DiagnosticReports/emet-e13f44f3e9015123-2026-12-20-180543.ips`
