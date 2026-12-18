# ADR 0114: ByteString、Bytes、Text、および Text.Encoding 組み込み演算のネイティブと Wasm 向け IR 降下

Status: accepted-pending

## 文脈

Emet の `Bytes`、`ByteString`、`Text`、および `Text.Encoding` の各標準ライブラリ関数は、インタプリタと MSSA VM では動作するものの、ネイティブバイナリ（`EmitKind::Exe`）および Wasm の実行では正常に動作しない。
[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L1882-L1889) がこれらの組み込み関数を `FrontendExpr::BuiltinCall` のまま出力しており、下流の `mimoid-native` と `mimoid-wasm` がそれらの組み込み関数名を実装していないためである。

未実装の `BuiltinCall` を受け取った `mimoid-native` および `mimoid-wasm` は、フォールバック分岐で即値 `0`（NULL ポインタ）を返す。
その結果、返り値の `Bytes`、`ByteString`、あるいは `Text` を後続の命令が参照した時点で NULL ポインタ参照による `SIGSEGV`（`exit=139`）や不正な値 `0` が発生する。

さらに、[ADR 0110](0110-haskell-import-bytestring-text-boundary.md) で導入される Haskell import 境界の変換ラッパも、[src/haskell_import.rs](../../src/haskell_import.rs) 内で `ByteString.fromBytes`、`ByteString.toBytes`、`ByteString.slice`、`Text.Encoding.encodeUtf8`、および `Text.Encoding.decodeUtf8Lenient` の `BuiltinCall` を生成する。
そのため、Emet コード由来と Haskell import 境界由来の双方の `BuiltinCall` を `FrontendCoreModule` 内でプリミティブおよび合成ヘルパ関数へ降下し、ネイティブと Wasm でもインタプリタおよび MSSA VM と同じ結果で動作させる必要がある。

## 調査した事項

[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L49-L66) の `builtin_arity` および [CoreExpr::App の降下処理](../../src/compiler/mcore_ir.rs#L1871-L1897) を確認したところ、`ST.*` や `Mut.*` のような可変プリミティブだけが `lower_mutable_prim` によって `FrontendPrimOp` へ変換されている。
それ以外の `Bytes.*`、`ByteString.*`、`Text.*`、`Text.Encoding.*`、および `ByteString.__compare` などの型クラス補助関数はすべて `ensure_builtin` により `BuiltinKind::Stub` として登録され、`FrontendExpr::BuiltinCall` が出力される。
また、[CoreExpr::Closure の降下処理](../../src/compiler/mcore_ir.rs#L1898-L1908) でも同じ関数が `BuiltinKind::Stub` として登録され、高階関数へ渡されるクロージャ生成の対象となる。

[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L1452-L1550) の `lower_core_to_mcore_ir_with_haskell` の処理順を確認したところ、Emet の関数群を降下した後に `merge_haskell_into_frontend` を呼び出し、最後に `module.validate()` を実行している。
したがって、Emet 側の `CoreExpr` 降下時にのみ `BuiltinCall` を展開しても、`merge_haskell_into_frontend` が後から挿入する `ByteString` と `Text.Encoding` の `BuiltinCall` は変換されないまま残る。

`tett23/mimoid` 側の `crates/mimoid-native/src/aarch64.rs`（5782〜5838 行目）、`crates/mimoid-native/src/x86_64.rs`（5959〜6015 行目）、および `crates/mimoid-wasm/src/wasm.rs`（7447〜7503 行目）を確認した。
いずれのバックエンドも、`SsaInst::Builtin` で処理している組み込み関数は `List.length`、`List.reverse`、`List.range`、`List.isEmpty`、および `String.length` の 5 種類のみであり、他の名前はすべて `_ =>` ブランチで `0` を返す実装になっている。

一方で、`FrontendPrimOp` には `Bytes` と `String` を操作するプリミティブがすでに備わっている。
[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs#L96-L163) および `tett23/mimoid` の `crates/mimoid-ir/src/mssa.rs`（2560〜2635 行目）と `crates/mimoid-native/src/aarch64.rs`（5049〜5128 行目、5348〜5380 行目）で確認したプリミティブの仕様は次のとおりである。

- `BytesNew(n)` は長さ `n` バイトの `Bytes` バッファを確保し、`BytesLen(b)` はそのバイト長を返す。
- `BytesGet(b, i)` は `0 <= i < len` なら `0..=255` のバイト値を返し、範囲外または NULL なら `-1` を返す。
- `BytesSet(b, i, v)` は範囲内なら `v & 255` を書き込み、`Unit`（`0`）を返す。
- `BytesCopy(dst, dst_off, src, src_off, len)` は `src[src_off..src_off + len]` を `dst[dst_off..]` へコピーする。
- `StrLen(s)` は UTF-8 バイト長を返し、`StrByteAt(s, i)` はバイト値（範囲外は `-1`）、`StrSlice(s, start, end)` はバイト範囲の部分文字列、`CharToStr(c)` は 1 文字の `String`、`Append(a, b)` は文字列連結、`StrEq(a, b)` は文字列等価比較を行う。

また、インタプリタおよび MSSA VM 側の実装（[src/packed.rs](../../src/packed.rs#L4-L82)、[src/packed/builtins/bytes.rs](../../src/packed/builtins/bytes.rs#L9-L291)、[src/packed/builtins/text.rs](../../src/packed/builtins/text.rs#L12-L160)、および [src/compiler/mssa/bytes.rs](../../src/compiler/mssa/bytes.rs#L15-L120)）から、互換性のために守るべき境界動作を確認した。

- `Bytes.slice` と `ByteString.slice` は負のオフセットを `0` に、長さ超過のオフセットを `len` にクランプし、`end < start` の場合は空バイト列を返す。
- `Bytes.index` と `ByteString.index` は負のインデックスまたは `len` 以上のインデックスに対して `Nothing` を返す。
- `Text` の `length`、`head`、`last`、`index`、`take`、`drop`、`reverse` などの位置と長さは、UTF-8 バイト数ではなく Unicode スカラ値（`Char`）単位で計算する。
- `Text.Encoding.decodeUtf8` は不正な UTF-8 バイト列に対して `Nothing` を返し、`Text.Encoding.decodeUtf8Lenient` は不正なバイト列を置換文字 `U+FFFD` に置き換えてデコードする。

## 実装すること

1. **ランタイム表現の定義**:
   ネイティブおよび Wasm における `Bytes` と `ByteString` は、いずれも `FrontendPrimOp::BytesNew` が生成する `Bytes` ヒープオブジェクトとして同一の表現を採る。
   また、`Text` は `String` と同じ UTF-8 文字列ヒープオブジェクトとして表現する。
   この表現により、`ByteString.fromBytes` と `ByteString.toBytes`、および `Text.pack` と `Text.unpack` は引数をそのまま返す O(1) の恒等写像となり、`Text` の `append` と `==` は既存の `Append` と `StrEq` をそのまま利用できる。

2. **`lower_byte_text_builtins` パスの追加**:
   [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs) に降下パス `lower_byte_text_builtins` を新設し、`lower_core_to_mcore_ir_with_haskell` 内で `merge_haskell_into_frontend` の直後かつ `module.validate()` の直前に実行する。
   このパスはモジュール内の全関数（Haskell 境界ラッパを含む）を走査し、対象モジュールの `FrontendExpr::BuiltinCall` をプリミティブまたは合成ヘルパ関数呼び出し（`FrontendExpr::App`）へ置換する。
   同時に、対象関数を指す `FrontendExpr::Closure` の関数名も対応する合成ヘルパ関数名へ書き換え、降下済みの名前を `module.builtins` から削除する。

3. **`Bytes` および `ByteString` 演算の降下**:
   `Bytes`（[stdlib/Bytes.emet](../../stdlib/Bytes.emet)）の `empty`、`singleton`、`fromList`、`toList`、`fromString`、`toString`、`length`、`null`、`concat`、`concatList`、`slice`、および `index` を降下する。
   `ByteString`（[stdlib/ByteString.emet](../../stdlib/ByteString.emet)）の `empty`、`singleton`、`pack`、`unpack`、`fromBytes`、`toBytes`、`null`、`length`、`head`、`last`、`tail`、`init`、`uncons`、`unsnoc`、`index`、`slice`、`cons`、`snoc`、`append`、`concat`、`intercalate`、`reverse`、`map`、`filter`、`foldl'`、`foldr`、`any`、`all`、`elem`、`notElem`、`find`、`partition`、`take`、`drop`、`splitAt`、`takeWhile`、`dropWhile`、`span`、`break`、`split`、`splitWith`、`isPrefixOf`、`isSuffixOf`、`isInfixOf`、`stripPrefix`、`stripSuffix`、および型クラス補助関数 `ByteString.__compare`、`ByteString.__ordering`、`ByteString.__min`、`ByteString.__max`、`ByteString.__show` を降下する。

4. **`Text` および `Text.Encoding` 演算の降下**:
   `Text.Encoding`（[stdlib/Text/Encoding.emet](../../stdlib/Text/Encoding.emet)）の `encodeUtf8`、`decodeUtf8`、および `decodeUtf8Lenient` を、UTF-8 バイト列と状態機械による検証と置換デコードのヘルパ関数へ降下する。
   `Text`（[stdlib/Text.emet](../../stdlib/Text.emet)）の `empty`、`singleton`、`pack`、`unpack`、`null`、`length`、`compareLength`、`head`、`last`、`tail`、`init`、`uncons`、`unsnoc`、`index`、`cons`、`snoc`、`append`、`concat`、`intercalate`、`reverse`、`map`、`filter`、`foldl'`、`foldr`、`any`、`all`、`find`、`take`、`drop`、`splitAt`、`takeEnd`、`dropEnd`、`takeWhile`、`dropWhile`、`takeWhileEnd`、`dropWhileEnd`、`span`、`break`、`strip`、`stripStart`、`stripEnd`、`lines`、`unlines`、`words`、`unwords`、`chunksOf`、`splitOn`、`breakOn`、`breakOnEnd`、`replace`、`count`、`isPrefixOf`、`isSuffixOf`、`isInfixOf`、`stripPrefix`、`stripSuffix`、`justifyLeft`、`justifyRight`、`center`、および型クラス補助関数 `Text.__compare`、`Text.__ordering`、`Text.__min`、`Text.__max`、`Text.__show` を降下する。

5. **必要なヘルパ関数とコンストラクタのオンデマンド注入**:
   実際にプログラムから参照された組み込み演算とその推移的依存のみを `module.funcs` へ注入し、未使用のプログラムへ `Bytes*` プリミティブ（`MCORE_BIN_FLAG_MUT_EXC_V2`）を混入させない。
   また、ヘルパ関数が返す `Nil`、`Cons`、`Nothing`、`Just`、`__Tuple2`、`LT`、`EQ`、`GT` のコンストラクタ定義が `module.ctors` に不足している場合は補い、注入後に `module.has_v2_features()` を再評価して必要に応じて `module.schema_version` を `MCORE_IR_SCHEMA_VERSION_V2` へ引き上げる。

## 実装しないこと

- `Bytes.sha256`、`ByteString.__read`、`Text.__read`、`Text.toLower`、`Text.toUpper`、`Text.toCaseFold`、および `ByteString.Char8.*` の降下（暗号ハッシュ、構文パーサ、および Unicode CaseFolding テーブルを要するため別 ADR で扱う）。
- `tett23/mimoid` 側の `SsaInst::Builtin` や `PrimOp` 仕様の変更。
- `ByteSlice` や `TextSlice` のようなオフセット共有ゼロコピービュー構造の導入（すべてのスライスは新しいバッファを割り当ててコピーする）。

## アルゴリズムと IR 降下設計

降下パス `lower_byte_text_builtins` は、まず `module.funcs` 全体から対象となる `BuiltinCall` と `Closure` の名前を収集し、書き換えとヘルパ関数生成の 2 段階で動作する。
直接の式置換で済む演算（`Bytes.length` を `FrontendPrimOp::BytesLen` に、`ByteString.fromBytes` を第 1 引数式そのものに、`Text.pack` を第 1 引数式そのものに置換するなど）は呼び出し箇所をインラインで書き換える。
ループや分岐を含む演算は、名前衝突を避けた `__emet_bytes_*`、`__emet_bs_*`、`__emet_text_*`、`__emet_utf8_*` プレフィックスの `FrontendFunc` として生成し、呼び出しを `FrontendExpr::App` へ置換する。

`Bytes` と `ByteString` のスライスや連結は、オフセットクランプとコピー長計算を行った上で `FrontendPrimOp::BytesNew` と `FrontendPrimOp::BytesCopy` を組み合わせる。
`Bytes.slice start end bs` は `s = clamp(start, 0, len)` と `e = clamp(end, s, len)` を求め、`out = BytesNew(e - s)` を確保して `BytesCopy(out, 0, bs, s, e - s)` を実行した後に `out` を返す。
`ByteString.index` や `Bytes.index` は `FrontendPrimOp::BytesGet(bs, i)` が範囲外に対して `-1` を返す性質を利用し、`b < 0` なら `Nothing`、それ以外なら `Just(b)` を構築する。

`Text` の文字単位操作は、UTF-8 先頭バイトのビットパターン判定を用いてバイト位置を文字数単位で進めるヘルパで実装する。
あるバイト `b` について、`b < 0x80` なら 1 バイト、`b < 0xE0` なら 2 バイト、`b < 0xF0` なら 3 バイト、それ以外は 4 バイトの文字として次の文字境界へ進み、文字のコードポイント復元または `StrSlice` による切り出しを行う。
この方式により、`Text.length` や `Text.take` などの位置計算がマルチバイト UTF-8 文字列でもインタプリタおよび MSSA VM と一致する。

`Text.Encoding.encodeUtf8` は `StrLen(s)` でバイト長 `n` を取得して `BytesNew(n)` を確保し、インデックス `0` から `n - 1` まで `StrByteAt(s, i)` を `BytesSet` で書き込む。
`Text.Encoding.decodeUtf8` と `Text.Encoding.decodeUtf8Lenient` は、先頭バイトと後続バイト（`0x80..=0xBF`）、過長符号化、サロゲート範囲（`U+D800..=U+DFFF`）、および最大コードポイント（`U+10FFFF`）を検証しながら 1 文字ずつ `CharToStr` と `Append` で文字列を組み立てる。
不正なバイト列を検出した場合、`decodeUtf8` は即座に `Nothing` を返し、`decodeUtf8Lenient` は WHATWG/Rust の置換規則に従い不正な極大先頭部分列ごとに `U+FFFD` を出力して継続する。

## 不変条件

- I1: `Bytes` および `ByteString` の降下対象演算を含むモジュールは、`FrontendExpr::BuiltinCall` を残さずに `FrontendPrimOp::Bytes*` と合成ヘルパ関数へ降下され、ネイティブバイナリ（`EmitKind::Exe`）および Wasm での実行結果がインタプリタおよび MSSA VM と一致する。
- I2: `Text` および `Text.Encoding` の降下対象演算を含むモジュールは、`FrontendExpr::BuiltinCall` を残さずに `FrontendPrimOp::Str*` および `FrontendPrimOp::Bytes*` と合成ヘルパ関数へ降下され、ASCII、マルチバイト UTF-8、および不正 UTF-8 バイト列に対してネイティブバイナリおよび Wasm での実行結果がインタプリタおよび MSSA VM と一致する。
- I3: [ADR 0110](0110-haskell-import-bytestring-text-boundary.md) により `src/haskell_import.rs` が境界変換ラッパとして挿入する `ByteString.fromBytes`、`ByteString.toBytes`、`ByteString.slice`、`Text.Encoding.encodeUtf8`、および `Text.Encoding.decodeUtf8Lenient` の呼び出しも `lower_byte_text_builtins` により降下され、Haskell モジュールとの境界受け渡しを含むネイティブバイナリが `SIGSEGV`（`exit=139`）なく `exit=0` で期待値を出力する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空の `ByteString`（長さ 0）に対する `length`、`null`、`unpack`、および `slice 0 0` | `0`、`True`、`[]`、および長さ 0 の空 `ByteString` を返す | I1 |
| `0x00` と `0xFF` を含む `ByteString` に対する `pack`、`unpack`、および `index`（`-1`、`0`、`length`） | `-1` と `length` は `Nothing`、`0` は `Just 0` を返し、全バイト値が一致する | I1 |
| 範囲外と逆転の `slice`（`slice (-2) 10 bs` および `slice 3 1 bs`） | それぞれ `0..length` にクランプされた全体と長さ 0 の空 `ByteString` を返す | I1 |
| 空の `Text`（`""`）に対する `length`、`head`、および `encodeUtf8` | `0`、`Nothing`、および長さ 0 の空 `ByteString` を返す | I2 |
| ASCII とマルチバイト UTF-8 混在文字列（`"aé界🚀"`）に対する `length`、`take 2`、`drop 2`、`index 2`、および `encodeUtf8` | 長さ `4`、`"aé"`、`"界🚀"`、`Just '界'`、および 10 バイトの UTF-8 列を返す | I2 |
| 不正 UTF-8 バイト列（`[0xFF, 0x61]` および切り詰め `[0xE7, 0x95]`）に対する `decodeUtf8` と `decodeUtf8Lenient` | `decodeUtf8` は `Nothing` を返し、`decodeUtf8Lenient` は `"\u{FFFD}a"` と `"\u{FFFD}"` を返す | I2 |
| Haskell 境界の非ゼロオフセット `Data.Text.Internal.Text` スライス（`ByteString.slice` と `decodeUtf8Lenient` 経由） | 切り出された部分文字列がネイティブ実行で一致し、`exit=0` で終了する | I3 |

## 受けいれ条件

- A1: `tests/adr0114.rs` が不変条件 `I1` から `I3` までを検証し、`cargo test --locked --test adr0114` がすべて通過する。
- A2: `Bytes`、`ByteString`、`Text`、および `Text.Encoding` を使用する Emet プログラムを `EmitKind::Exe` および `EmitKind::Wasm` でコンパイルして実行した結果が、インタプリタおよび MSSA VM の実行結果と一致し、`SIGSEGV`（`exit=139`）が発生しない。

## テスト設計

`tests/adr0114.rs` に次のテスト関数を実装する。
`adr0114_i1_bytes_and_bytestring_lowering_matches_vm` は、`Bytes` と `ByteString` の生成、変換、連結、および高階走査演算をコンパイルした `FrontendCoreModule` に `BuiltinCall` が残らないことを検証し、ネイティブ実行結果と MSSA VM 実行結果の一致を検証する。
`adr0114_i1_slice_and_index_boundary_clamping` は、空列、負オフセット、長さ超過オフセット、逆転スライス、および範囲外インデックスに対する `Bytes` と `ByteString` の境界一致を検証する。
`adr0114_i2_text_utf8_multibyte_and_lenient_decode` は、マルチバイト UTF-8 文字を含む `Text` の長さ、切り出し、索引、および不正バイト列に対する `decodeUtf8` と `decodeUtf8Lenient` の出力がインタプリタおよび MSSA VM と一致することを検証する。
`adr0114_i3_haskell_boundary_builtins_lowered_without_builtin_call` は、Haskell import 境界ラッパを含む `FrontendCoreModule` で `ByteString.fromBytes` や `Text.Encoding.decodeUtf8Lenient` の `BuiltinCall` が残らず、非ゼロオフセット `Text` スライスを含むネイティブ実行が `exit=0` で終了することを検証する。
`adr0114_a2_native_exe_and_wasm_parity` は、`EmitKind::Exe` と `EmitKind::Wasm` の双方で同じテストプログラムを実行し、インタプリタおよび MSSA VM と同一の出力が得られることを検証する。

## トレードオフ

Emet の `mcore_ir.rs` 内で合成ヘルパ関数と既存の `FrontendPrimOp` へ降下する方式は、`tett23/mimoid` 本体の `SsaInst::Builtin` やランタイム ABI を変更せずに Emet 単体でネイティブおよび Wasm 実行を完結できる。
また、`ByteString` と `Bytes` を同一表現、`Text` と `String` を同一表現としたことで、`fromBytes`/`toBytes` および `pack`/`unpack` の変換コストを O(1) に抑えられる。

一方で、スライスのたびに `BytesCopy` や `StrSlice` による新バッファの割り当てが発生するため、インタプリタの `ByteSlice` や `TextSlice` のような O(1) の共有ビューと比較すると O(n) のコピーコストがかかる。
将来的に大量の部分列スライスをゼロコピーで扱う要件が生じた場合は、オフセットと長さを保持する共有ビュー構造への表現変更を別 ADR で検討する。

## 参考文献

- [ADR 0109: Emet mcore-ir への mimoid v2 プリミティブ（PrimOp 59..=65）と MCOR v2 フラグ（0x0020 / 0x0040）の統合](0109-mcore-ir-mimoid-v2-primops-and-flags.md)
- [ADR 0110: Haskell import 境界への ByteString と Text の型マッピングと変換ラッパの追加](0110-haskell-import-bytestring-text-boundary.md)
- [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)
- [src/packed.rs](../../src/packed.rs)
- [src/packed/builtins/bytes.rs](../../src/packed/builtins/bytes.rs)
- [src/packed/builtins/text.rs](../../src/packed/builtins/text.rs)
- [src/compiler/mssa/bytes.rs](../../src/compiler/mssa/bytes.rs)
- [stdlib/Bytes.emet](../../stdlib/Bytes.emet)
- [stdlib/ByteString.emet](../../stdlib/ByteString.emet)
- [stdlib/Text.emet](../../stdlib/Text.emet)
- [stdlib/Text/Encoding.emet](../../stdlib/Text/Encoding.emet)
- `tett23/mimoid`（`crates/mimoid-ir/src/mssa.rs`、`crates/mimoid-native/src/aarch64.rs`、`crates/mimoid-native/src/x86_64.rs`、`crates/mimoid-wasm/src/wasm.rs`）
