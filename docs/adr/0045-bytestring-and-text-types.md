# ADR 0045: 不変バイト列型 `ByteString` および packed Unicode テキスト型 `Text` の独立新規導入

Status: superseded-pending [{"part":"Bytes の内部表現、スライスの所有方法と相互変換","by":["docs/adr/0051-share-bytes-and-bytestring-storage.md"]}]

## 文脈

現在の `emet` には文字列型 `String`（[stdlib/String.emet](../../stdlib/String.emet)）およびバイト列型 `Bytes`（[stdlib/Bytes.emet](../../stdlib/Bytes.emet)）が存在する。
しかし `String` はリテラル `"..."`、Haskell `[Char]` 由来の文字リスト志向 API、`Read` と `Show`、`File.read` などのホストエフェクト、および `tett23/golem` 連携ヘルパ（[ADR 0036](0036-golem-stdlib-list-and-string-functions.md)）と強く結び付いている。
一方 `Bytes` は評価器内部で `RuntimeVal::Data { type_name: "Bytes", fields: [RuntimeVal::List(...)] }`（[src/eval.rs](../../src/eval.rs) 11492-11520 行）として表現されており、各要素を `BigNat` 値にボックス化した連結リストを毎回詰め直す構造を持つため、そのままでは Haskell の `Data.ByteString` や `Data.Text` が備える O(1) 部分スライス共有や高効率なテキスト演算に適さない。

さらに、`Bytes` は既存の `File.readBytes` と `File.writeBytes`（[stdlib/File.emet](../../stdlib/File.emet) 6-15 行）および結合テスト（[tests/adr0009.rs](../../tests/adr0009.rs) 127 行、[tests/adr0022.rs](../../tests/adr0022.rs) 607 行）と結合している。
そのため本 ADR では、既存の `String` および `Bytes` の構造や後方互換性を一切引きずらず、packed 共有スライス表現に基づく独立した新設プリミティブ型として `ByteString` および `Text`（ならびに `ByteString.Char8` と `Text.Encoding`）を定義する。

## 調査した事項

現行 `main`（`617b74a`）の型検査器、評価器、中間表現、および C ABI を調査し、次の一次事実を確かめた。

- **`String` と `Bytes` の現行構造（[src/eval.rs](../../src/eval.rs)、[src/typesys.rs](../../src/typesys.rs)）**：
  - `String` は `Value::String(String)`（[src/eval.rs](../../src/eval.rs) 94 行）および `EvalPattern::String`（340 行）と一体化しており、文字列リテラルは単一の型 `String` に固定されている。
  - `Bytes` は `pack_bytes` と `unpack_bytes`（11492-11520 行）が示すとおり、`Data` コンストラクタ内部に `Nat` の連結リストを保持している。
- **公開値型、C ABI、およびコンパイラ IR（[src/eval.rs](../../src/eval.rs)、[src/ffi.rs](../../src/ffi.rs)、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、[src/compiler/mssa.rs](../../src/compiler/mssa.rs)）**：
  - [src/ffi.rs](../../src/ffi.rs)（1330-1455 行）の `value_to_json` と `json_to_value` は `$nat`、`$int`、`$rat`、`$char`、`$symbol`、`$tuple`、`$host_opaque`、および `$data` のタグ符号化を採用しており、`ByteString` と `Text` も同じタグ規則で非曖昧に往復できる。
  - [src/compiler/mssa.rs](../../src/compiler/mssa.rs)（1410-1460 行）の `value_to_vm` と `vm_to_value` および [src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)（118, 130-133 行）は評価器と差動検証用の値を写像している。
- **Emet の全域アクセス規約（[stdlib/List.emet](../../stdlib/List.emet)、[stdlib/Bytes.emet](../../stdlib/Bytes.emet)）**：
  - Emet 標準ライブラリの先頭要素や添字参照関数（`List.head` 35 行、`List.tail` 39 行、`List.at` 164 行、`Bytes.index` 23 行）はすべて空入力や範囲外で例外を投げず `Maybe` を返す全域仕様を採っている。

## 実装すること

### 1. 独立した packed スライス内部表現と公開 `Value` 型（`src/eval.rs`, `src/ffi.rs`, `src/compiler/`）

`String` および `Bytes` の既存構造を再利用せず、`ByteString` と `Text` それぞれ専用の不変 packed 表現を導入する。

- **ゼロコピー共有スライス表現（[src/eval.rs](../../src/eval.rs)）**：
  - `Value`（87-110 行）へ `Value::ByteString(Vec<u8>)` と `Value::Text(String)` を独立バリアントとして追加し、既定の `Value::String` および `Value::Data { type_name: "Bytes", .. }` は変更しない。
  - `RuntimeVal` および `FrozenVal` へ次の共有スライス表現を追加する。
    - `ByteSlice { buf: Rc<[u8]>, start: usize, end: usize }`（不変条件 `start <= end <= buf.len()`）：`length`、`null`、`head`、`last`、`tail`、`init`、`uncons`、`unsnoc`、`index`、`take`、`drop`、`splitAt`、および `slice` を基底バッファのコピーなし O(1) で行う。
    - `TextSlice { buf: Rc<str>, start: usize, end: usize }`（不変条件 `start <= end <= buf.len()` かつ `buf.is_char_boundary(start)` かつ `buf.is_char_boundary(end)`）：不正な UTF-8 境界を型および構造不変条件で防ぎ、`strip`、`stripPrefix`、`stripSuffix`、`take`、`drop`、`splitAt`、`uncons`、および `unsnoc` で元の `Rc<str>` をゼロコピー共有する。
  - パターン検査およびリテラル推論において `"..."` は引き続き純粋な `String` のみを表し、`ByteString` と `Text` は `EvalPattern::String` や `String` 値と暗黙には一致させない。
- **C ABI CBOR タグ符号化（[src/ffi.rs](../../src/ffi.rs)）**：
  - `value_to_json` と `json_to_value`（1330-1455 行）へ `{"$bytestring": "<lowercase hex>"}` と `{"$text": "<utf-8 string>"}` を追加する。奇数長や非 16 進文字を含む不正 `$bytestring` は明確な変換エラーを返し、`String` への暗黙フォールバックを行わない。
- **`mCore` / `mSSA` 整合（[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs), [src/compiler/mssa.rs](../../src/compiler/mssa.rs)）**：
  - `VmVal::ByteString(Vec<u8>)` と `VmVal::Text(String)` ならびに組込関数降下経路を追加し、評価器とコンパイラの差動一致を保つ。

### 2. 型システム、型クラスインスタンス、および境界変換（`src/typesys.rs`, `src/eval.rs`）

- **独立型登録とインスタンス完備（[src/typesys.rs](../../src/typesys.rs), [src/eval.rs](../../src/eval.rs)）**：
  - `BaseTypeEnv::types` にカインド `*` の組み込み型 `"ByteString"` と `"Text"` を登録する（`String` および `Bytes` の型別名にはしない）。
  - `ByteString` と `Text` の双方に `Eq`、`Ord`（`ByteString` は符号なしバイト辞書順、`Text` は Unicode スカラ値辞書順）、`Show`、`Read`、`Semigroup`、および `Monoid` インスタンスを実装する。なおカインドが `*` であるため、`Functor`、`Foldable`、および `Traversable` インスタンスは付けない。
  - `ByteString` および `Text` の各バイト構成 API（`pack`、`singleton`、`cons`、`snoc`）では `0..=255` 範囲外の整数入力に対して既存の `runtime_int_to_u8` と同じく `E02101` エラーを返す。

### 3. Haskell `Data.ByteString` および `Data.Text` 準拠モジュール群（`stdlib/`, `src/stdlib.rs`, `src/scope.rs`, `src/lsp.rs`）

既存の `String.*` 互換名を引き継がず、Haskell の `bytestring` および `text` パッケージ設計にならった 4 モジュールと階層別名を新設する。Emet の全域アクセス規則に従い、空入力や範囲外になり得る要素参照と先頭末尾分解は `Maybe` を返す。

- **`ByteString`（別名 `Data.ByteString`, `Data::ByteString`, `Data.ByteString.Strict`）**：
  - 生成と変換：`empty`, `singleton :: Nat -> ByteString`, `pack :: List Nat -> ByteString`, `unpack :: ByteString -> List Nat`, `fromBytes :: Bytes -> ByteString`, `toBytes :: ByteString -> Bytes`。
  - 照会と O(1) スライス分解：`null`, `length :: ByteString -> Int`, `head :: ByteString -> Maybe Nat`, `last :: ByteString -> Maybe Nat`, `tail :: ByteString -> Maybe ByteString`, `init :: ByteString -> Maybe ByteString`, `uncons :: ByteString -> Maybe (Nat, ByteString)`, `unsnoc :: ByteString -> Maybe (ByteString, Nat)`, `index :: ByteString -> Int -> Maybe Nat`, `slice :: Int -> Int -> ByteString -> ByteString`。
  - 結合、走査、分割、および述語：`cons`, `snoc`, `append`, `concat`, `intercalate`, `reverse`, `map`, `filter`, `foldl'`, `foldr`, `any`, `all`, `elem`, `notElem`, `find`, `partition`, `take`, `drop`, `splitAt`, `takeWhile`, `dropWhile`, `span`, `break`, `split`, `splitWith`, `isPrefixOf`, `isSuffixOf`, `isInfixOf`, `stripPrefix`, `stripSuffix`。
- **`ByteString.Char8`（別名 `Data.ByteString.Char8`, `Data::ByteString::Char8`）**：
  - Latin-1 下位 8 ビット写像による ASCII およびバイナリ文字操作：`empty`, `singleton :: Char -> ByteString`, `pack :: String -> ByteString`, `unpack :: ByteString -> String`, `cons :: Char -> ByteString -> ByteString`, `snoc :: ByteString -> Char -> ByteString`, `head :: ByteString -> Maybe Char`, `index :: ByteString -> Int -> Maybe Char`, `lines`, `unlines`, `words`, `unwords`, `readInt :: ByteString -> Maybe (Int, ByteString)`（`'\u{FF}'` を超える文字が `pack`、`singleton`、`cons`、または `snoc` に渡された場合は暗黙切り詰めせず `E02101` で拒否し、文字化けを防ぐ）。
- **`Text`（別名 `Data.Text`, `Data::Text`）**：
  - 生成と変換：`empty`, `singleton :: Char -> Text`, `pack :: String -> Text`, `unpack :: Text -> String`。
  - スカラ値基準の照会と共有スライス：`null`, `length :: Text -> Int`, `compareLength :: Text -> Int -> Ordering`, `head :: Text -> Maybe Char`, `last :: Text -> Maybe Char`, `tail :: Text -> Maybe Text`, `init :: Text -> Maybe Text`, `uncons :: Text -> Maybe (Char, Text)`, `unsnoc :: Text -> Maybe (Text, Char)`, `index :: Text -> Int -> Maybe Char`。
  - テキスト演算と空白、大文字小文字、分割、および検索：`cons`, `snoc`, `append`, `concat`, `intercalate`, `reverse`, `map`, `filter`, `foldl'`, `foldr`, `any`, `all`, `find`, `take`, `drop`, `splitAt`, `takeEnd`, `dropEnd`, `takeWhile`, `dropWhile`, `takeWhileEnd`, `dropWhileEnd`, `span`, `break`, `strip`, `stripStart`, `stripEnd`, `toLower`, `toUpper`, `toCaseFold`, `lines`, `unlines`, `words`, `unwords`, `chunksOf`, `splitOn`, `breakOn`, `breakOnEnd`, `replace`, `count`, `isPrefixOf`, `isSuffixOf`, `isInfixOf`, `stripPrefix`, `stripSuffix`, `justifyLeft`, `justifyRight`, `center`。
- **`Text.Encoding`（別名 `Data.Text.Encoding`, `Data::Text::Encoding`）**：
  - UTF-8 符号化と復号：`encodeUtf8 :: Text -> ByteString`、`decodeUtf8 :: ByteString -> Maybe Text`（不正 UTF-8 バイト列に対して例外を投げず `Nothing` を返す全域仕様）、および `decodeUtf8Lenient :: ByteString -> Text`（不正列を `U+FFFD` 置換文字で復号）。
- **スコープ、LSP、および Prelude 統合方針**：
  - 既存の `Prelude` 124 関数と [stdlib/String.emet](../../stdlib/String.emet) および [stdlib/Bytes.emet](../../stdlib/Bytes.emet) のシグネチャは変更しない。
  - [src/stdlib.rs](../../src/stdlib.rs)、[src/scope.rs](../../src/scope.rs)、および [src/lsp.rs](../../src/lsp.rs) に 4 モジュール、階層別名、および型名 `ByteString` と `Text` を登録する。

## 実装しないこと

- 文字列リテラル `"..."` の多相化（Haskell `OverloadedStrings` / `IsString` 型クラスの導入）。
- `String` および `Bytes` の既存公開シグネチャ、`Value::String` / `Bytes` `Data` 構造、または `File.read` / `File.readBytes` の戻り値型の破壊的置換（本 ADR では互換性を維持する）。
- 可変のインプレース配列およびバッファや遅延チャンク型 `Data.ByteString.Lazy` / `Data.Text.Lazy` の導入（必要時は別 ADR とする）。

## 不変条件

- I1: `ByteString` と `Text` は `String` および `Bytes` と型の単一化において互いに交わらず、`String` リテラルを `Text` または `ByteString` へ暗黙に与えた式は型不一致エラーとなる。
- I2: `ByteSlice`（`Rc<[u8]>` 範囲）および `TextSlice`（`Rc<str>` 文字境界範囲）に基づく `take`、`drop`、`splitAt`、`tail`、`init`、`strip`、および `uncons` が基盤バッファをコピーせず正しい部分値と O(1) または UTF-8 境界保証を満たす。
- I3: 空の `ByteString` と `Text` および範囲外インデックスに対する `head`、`last`、`tail`、`init`、`uncons`、`unsnoc`、`index`、ならびに不正 UTF-8 列に対する `decodeUtf8` はいずれもクラッシュせず `Nothing` を返し、`decodeUtf8Lenient` は `U+FFFD` で置換復号し、`0..=255` 外のバイト値や非 Latin-1 文字の `Char8.pack` は `E02101` を返す。
- I4: `Value::ByteString` と `Value::Text` が評価器、`mCore` / `mSSA` 降下、および C ABI（`$bytestring` / `$text` CBOR タグ）を通じて値を損なわず往復でき、既存の `String` と `Bytes` テスト（[tests/adr0009.rs](../../tests/adr0009.rs)、[tests/adr0022.rs](../../tests/adr0022.rs)、[tests/adr0036.rs](../../tests/adr0036.rs)）が壊れない。
- I5: 実装後も `wasm32-wasip1` 静的ライブラリビルドと [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算上限（LSP `<= 16` ms、PR CI `<= 300` s）を満たす。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Text` 引数の関数へ `"hello"` を渡す式、または `String` 引数へ `Text.pack "hello"` を渡す式 | 型不一致でコンパイル時エラーとなる | I1 |
| 1 MiB の `ByteString` と日本語を含む `Text` に対する `drop`, `take`, `splitAt`, `strip`, `uncons`, `fromBytes`/`toBytes` | 新バッファ割り当てなしで期待どおりのスライス、コードポイント長、および相互変換結果を返す | I2 |
| `ByteString.head ByteString.empty`、`Text.index (Text.pack "a") 5`、`Text.Encoding.decodeUtf8` への `0xff` バイト列 | クラッシュせずすべて `Nothing` を返す | I3 |
| `ByteString.pack [256]` および `ByteString.Char8.pack "あ"` | 暗黙切り詰めせず `E02101` エラーを返す | I3 |
| `ByteString` と `Text` の `Eq`, `Ord`, `Semigroup`, `Monoid`, `Show`, `Read`、および C ABI `$bytestring`/`$text` 往復 | すべての比較、合成、直列化、および `Value` 往復が元の値と一致する | I4 |
| `Text.Encoding.encodeUtf8` 後に `decodeUtf8` および `decodeUtf8Lenient` 適用（正規 UTF-8 と不正 `[0xff, 0x61]`） | 正規列は `Just` で復元し、不正列は `decodeUtf8` が `Nothing`、`decodeUtf8Lenient` が `"\u{FFFD}a"` を返す | I2, I3 |
| 全モジュール追加後の `wasm32-wasip1` staticlib ビルドと `scripts/ci/validate-budgets.sh` | 警告 0 でビルド成功し全予算値以下を維持する | I5 |

## 受けいれ条件

- A1: `ByteString`、`ByteString.Char8`、`Text`、および `Text.Encoding` の全公開 API が `BaseTypeEnv`、`src/stdlib.rs`、`stdlib/*.emet`、`src/scope.rs`、`src/lsp.rs`、および `src/eval.rs` に実装され、単体および結合テストで動作する。
- A2: `Value::ByteString`、`Value::Text`、C ABI（`$bytestring` / `$text`）、`mCore` / `mSSA` 表現、`Eq`/`Ord`/`Show`/`Read`/`Semigroup`/`Monoid` インスタンス、および既存の `String` / `Bytes` 後方互換性がすべてテストで確認されている。
- A3: [docs/specifications.md](../specifications.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が最新化され、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`wasm32-wasip1` staticlib ビルド、および予算検査が通過する。

## テスト設計

- TDD 手順に従い、`tests/adr0045.rs` へ次の 5 本のテストを先行追加し、実装前の失敗を確認したうえで実装する。
  - `ADR 0045 I1: ByteString と Text が String および Bytes と暗黙互換を持たず独立型として検査される`
  - `ADR 0045 I2: ByteSlice と TextSlice の演算群が UTF-8 境界と高速スライス共有および相互変換を満たす`
  - `ADR 0045 I3: 空入力と範囲外と不正 UTF-8 と範囲外バイト入力に対して全域 Maybe と E02101 を返す`
  - `ADR 0045 I4: 型クラスインスタンスと C ABI 往復および mCore 降下が整合し既存 String と Bytes を壊さない`
  - `ADR 0045 A1: 埋め込み 4 モジュールと Haskell 階層別名および LSP 補完とホバーがすべて通る`

## トレードオフ

- `String` リテラルの多相化（`OverloadedStrings`）を入れないため `Text.pack` の明示記述は必要になるが、Hindley-Milner 型推論における曖昧な型制約と既存の大量の `String` テストへの影響を完全に回避できる。
- `ByteString` と `Bytes` が一時的に並存するが、`File` エフェクトや既存テストを壊さずに段階的移行ができ、既存の `List Nat` ベース実装に引きずられない設計を保てる。

## 参考文献

- [Haskell `bytestring` (`Data.ByteString`, `Data.ByteString.Char8`)](https://hackage.haskell.org/package/bytestring)
- [Haskell `text` (`Data.Text`, `Data.Text.Encoding`)](https://hackage.haskell.org/package/text)
- [ADR 0007: Haskell 準拠の標準ライブラリと libc および OpenSSL 非依存のランタイム基盤](0007-standard-library-and-independent-runtime.md)
- [ADR 0031: 標準ライブラリの拡充および Golem 固有型の非予約化](0031-complete-stdlib-and-unreserve-golem-types.md)
- [ADR 0036: Golem 連携向け `List` および `String` 標準ライブラリ関数 11 種の完備](0036-golem-stdlib-list-and-string-functions.md)
