# ADR 0151: 公開していない Haskell のコンストラクタを、網羅性の検査で知らせる

Status: superseded-pending {"changes":[{"part":"「存在型のコンストラクタ」の扱いと、`needs_wildcard` を真にする条件に、名前を Emet の `Upper` の規則で読めないコンストラクタを加えること","by":["docs/adr/0163-hide-symbolic-haskell-constructors.md"],"kind":"supplement"}],"depends":["docs/adr/0153-keep-haskell-types-distinct.md","https://github.com/tett23/mimoid/blob/main/docs/adr/0179-report-unexported-constructors-in-haskell-interface.md","https://github.com/tett23/mimoid/blob/main/docs/adr/0183-support-the-ghc-extensions-of-golem-and-peg-hs.md"]}

## 文脈

Haskell のモジュールは、データ型のコンストラクタの一部だけを公開できる。
次のモジュールは、型 `T` のコンストラクタのうち、`A` だけを公開する。

```haskell
module M (T(A), mk, code) where
data T = Z Int | A Int | B Int
mk :: Int -> T
mk n = if n > 0 then A n else B n
code :: T -> Int
code (Z n) = 100 + n
code (A n) = 200 + n
code (B n) = 300 + n
```

[ADR 0153](0153-keep-haskell-types-distinct.md) は、Haskell のデータ型の値を、変換せずに Emet へ渡す。
公開していない `B` の値も、Haskell の形のまま Emet を通り、Haskell の関数に戻る。
このため、値が壊れる誤りは、[ADR 0153](0153-keep-haskell-types-distinct.md) の実装で無くなる。

残るのは、網羅性の検査である。
次の `case` は、`mk` が `B` を返すと、当てはまる枝が無い。

```emet
import h::{T, A, mk}

pub main :: Int
main = case mk 0 of { A n -> 7 }
```

Emet は `T` を、コンストラクタが `A` だけの型とみなすので、この漏れを知らせない。
この ADR は、漏れを `emet check` で知らせる。

以下では、一つ以上のコンストラクタを公開し、公開していないコンストラクタもあるデータ型を、一部公開の型と呼ぶ。

## 調査した事項

調査は 2026-12-23 に、emet の main（`89b53e9`、mimoid `993e4b2`）のデバッグビルドで行った。
調査の時点の main の先頭 `3859b87` でも、`src/haskell_import.rs` と `src/pattern.rs` は同じである。

### 今の結果

`through t = code t` は、`T` を引数に取る Emet の関数である。

| 公開と import | 式 | 正しい結果 | aarch64-apple-darwin | wasm32-wasip1 |
| --- | --- | --- | --- | --- |
| `T(A)`、`import h::{T, A, mk}` | `case mk 0 of { A n -> 7 }` | 網羅していない | 診断なしで `0` | 診断なしで `0` |
| 同上 | `case mk 0 of { A n -> 7; _ -> 9 }` | `9` | SIGSEGV | 診断なしで `7` |
| `T(A)`、`import h::{T, mk, code}` | `through (mk 0)` | `300` | SIGSEGV | 診断なしで `200` |
| 同上 | `code (mk 0)` | `300` | `300` | `300` |
| `T(..)`、`import h::{T, A, mk}` | `case mk 0 of { A n -> 7 }` | 網羅していない | `E02103`、漏れは `B _` | 同左 |
| `T(..)`、`import h::{A, mk}` | 同上 | 網羅していない | 診断なしで `0` | 診断なしで `0` |

2 行目と 3 行目の原因は、境界の変換が、公開したコンストラクタの分岐だけを持つことにある（`src/haskell_import.rs:3525-3559`、`default: None`）。
[ADR 0153](0153-keep-haskell-types-distinct.md) は、この変換を無くす。
パターンの照合は、Haskell のタグをコンストラクタの修飾名から引く（同 2650-2660 行の `hs_tag`）ので、公開していないコンストラクタと取り違えないと推測する。
この二つが直ることは、この ADR の A1 で確かめる。

1 行目と 6 行目は、[ADR 0153](0153-keep-haskell-types-distinct.md) の後も残る。
原因は、二つある。

- mimoid の `HaskellInterface` は、公開していないコンストラクタがあることを伝えない。
- 網羅性の検査は、型検査の環境にあるコンストラクタだけを集める（`src/typesys.rs:15432-15479` の `build_external_data_specs`）。Haskell の import は、型の名前か、そのコンストラクタの名前を選んだときだけ、コンストラクタを環境に入れる。6 行目は `T` も `B` も選んでいないので、`B` は検査に現れない。

公開していない `B` をパターンに書くと、今も `E02102: unbound constructor` になる。
この診断は変えない。

### peg-hs と golem の型

peg-hs（`758ba17`）と golem（`312e6ac32`）の、git が追う `*.hs` の公開の一覧を調べた。
一部公開の型は、どちらにも無かった。

コンストラクタの名前を一つずつ書いた一覧は、peg-hs の `Diagnostic (DiagnosticWith, Diagnostic, …)` と、golem の `SrcSpan (MkSrcSpan, SrcSpan, …)` だけである。
どちらも、宣言のコンストラクタは一つで、もう一つの名前はパターンシノニムなので、全てを公開している。

コンストラクタを一つも公開しない型は、peg-hs に 22 個、golem に 78 個あった。
[ADR 0153](0153-keep-haskell-types-distinct.md) は、この型を、受け取り、保存し、渡すことだけができる型とする。

どのモジュールも公開しない型が、公開の関数の型に現れることもある。
peg-hs の `Peg.Runtime.Internal` の `ChunkTable` がこれに当たる。

### ラッパーを書くために要るもの

[ADR 0153](0153-keep-haskell-types-distinct.md) の決定で、公開の関数のラッパーを書けるかを、次の関数の型で確かめた。
[ADR 0153](0153-keep-haskell-types-distinct.md) は実装の途中なので、文書の規則と照らしただけで、動かしていない。

| 関数 | 型 | 書き方 |
| --- | --- | --- |
| peg-hs `syntaxRange` | `SyntaxNode -> (Int, Int)` | Emet の側だけ。`SyntaxNode` は公開しない型だが、名前を書いて受け渡せる。結果は `toPair` と `toInt` |
| peg-hs `relocateDiagnostic` | `(Loc -> Loc) -> Diagnostic -> Diagnostic` | Emet の側だけ。`fromFun` を使う。`Loc` は照合できる |
| peg-hs `syntaxJson` | `(SyntaxKind -> Text) -> SyntaxNode -> Json` | Emet の側だけ。`fromFun` と `fromText` を使う |
| peg-hs `discardingRules` | `Grammar -> Set Text` | Haskell の側で `Set.toList` を使う |
| peg-hs `interpretValueRecoverWith` | `Config -> Interpreter -> Maybe Text -> Text -> (SyntaxNode, [SyntaxError], Maybe Json, Stats)` | 四つ組なので、Haskell の側で入れ子の組かデータ型に直す |
| peg-hs `memoArg` | `Ord k => (r -> ArgTable s k a) -> …` | 型クラスの制約があるので `E03006`。Haskell の側で型を決める |
| golem `noteLinesOf` | `[LineBox] -> Int` | Emet の側だけ。リストは Haskell の値のまま渡す |
| golem `ownerOf` | `Facts -> Set FilePath -> FilePath -> Maybe Owner` | Haskell の側で `Set.fromList` を使う |
| golem `invert8` | `Word8 -> Word8` | Haskell の側で `fromIntegral` を使う |
| golem `parsePathData` | `(Rational -> Sp) -> Text -> Either PathDataError Path` | 引数の関数を Haskell の側で決める。`Rational` の変換の関数は無いので、分子と分母に分ける |
| golem `cslYear` | `Scientific -> Maybe Integer` | `Scientific` は公開しない型。Haskell の側で `Integer` から作る |
| golem `dist` | `P -> P -> Double`（`P` は `(Double, Double)` の別名） | [ADR 0146](0146-add-float-and-double-types.md) の後は、Emet の側だけ |

どの関数にも、書き方があった。
足りないのは、次の二つの決まりである。

- どのモジュールも公開しない型の名前を、書けるか。
- 公開していないコンストラクタがあることを、どの文面で知らせるか。

## 実装すること

この ADR は、[ADR 0153](0153-keep-haskell-types-distinct.md) の後に実装する。

### 網羅性の検査

網羅性の検査は、Haskell のデータ型の、次の全てを使う。

- import したかに関わらず、公開しているコンストラクタ。
- 一部公開の型では、公開していないコンストラクタの全てを表す、名前の無い一つの場合。
- Emet で使えるコンストラクタが一つも無い型では、全ての値を表す、名前の無い一つの場合。

名前の無い場合を受けるのは、`_` と変数のパターンだけである。
公開したコンストラクタを全て書いても、`_` の無い `case` は `E02103` になる。
公開したコンストラクタの漏れがあれば、先にその漏れを示す。
名前の無い場合だけが漏れたときは、次の診断を出す。

```text
error[E02103]: non-exhaustive `case` expression: missing pattern `_`
help: Haskell type `h::M::T` has constructors that Emet cannot match; add a `_` branch
```

Emet で使えるコンストラクタが一つも無い型の help は、「コンストラクタを使えない型」の節で定める。
どちらの help も、その値を調べる位置に、`_` も変数のパターンも無いときだけ付ける。

型の名前は、[ADR 0153](0153-keep-haskell-types-distinct.md) の「型の名前」の形で示す。
関数の等式とラムダ式でも、同じ help を今の `E02103` に付ける。
公開したコンストラクタを全て書いた後の `_` は到達するので、`E07100` を出さない。

import していないコンストラクタが漏れたときは、Emet のモジュールの型と同じく、その名前を `B _` のように示す。
import していないコンストラクタは、その型の場合の一覧だけに加え、コンストラクタの名前から型やフィールドを引く表（`src/pattern.rs` の `ctor_to_type` と `ctor_fields`）には加えない。
この表は短い名前で引くので、加えると、同じ名前の Emet のコンストラクタの型を取り違えうるためである。

この ADR は、検査だけを変える。
値の表現、パターンの照合、生成するコードは、[ADR 0153](0153-keep-haskell-types-distinct.md) のままとする。

### コンストラクタの一覧

一つの型を、いくつものモジュールが違う一覧で公開することがある。
Emet は、同じ修飾名の型の公開したコンストラクタを、読み込んだ全てのモジュールから集め、宣言の順に並べる。
main は、最初に読んだ一つのモジュールの一覧を使っている（`src/haskell_import.rs:1905-1914`）。

集めた結果が宣言の全てのコンストラクタを含めば、その型は一部公開の型ではない。
宣言の全ての名前は、`tett23/mimoid ADR 0179` の `HaskellDataSig::declared_constructors` から取る。
この情報を持つ mimoid の版に更新することを、この ADR の実装の前提とする。

したがって、`T(P)` だけを公開するモジュールから import しても、別のモジュールが `Q` を公開していれば、漏れは `Q _` と示す。
網羅するかの判定は、どのモジュールから import したかで変わらない。
`hs::` の標準ライブラリは、プログラムが使うモジュールだけを読むので、漏れとして示す名前は、読んだモジュールで変わりうる。

公開していないコンストラクタの名前は、診断、補完、ホバーに出さない。

### コンストラクタを使えない型

Emet で使えるコンストラクタが一つも無い Haskell の型の値を受けられるのは、`_` と変数のパターンだけである。
次の型がこれに当たる。

- どのモジュールもコンストラクタを公開しない型。
- `Int`、`Char`、`ByteString` のように、宣言にコンストラクタが無い型。
- `Bool` のように、[ADR 0153](0153-keep-haskell-types-distinct.md) がコンストラクタを Emet に見せない型。

この型は、名前の無い場合だけを持つ型として調べる。
コンストラクタが零個の型として調べると、今の検査は、`case mk 0 of {}` も、`f t True = 1` の `False` の漏れも、網羅とみなすためである（`src/pattern.rs` の `find_missing_witness_with_gadt` を読んだ判断で、動かしていない）。
宣言にコンストラクタが無い型には、`data V` のような値の無い型も含む。
`declared_constructors` が空の型は、`Int` か `V` かを見分けられないので、どちらにも `_` を求める。

漏れは `_` と示し、help は二つに分ける。
[ADR 0153](0153-keep-haskell-types-distinct.md) の「変換の関数」の表に、その型を受け取る `to…` があれば、その関数を示す。

```text
error[E02103]: non-exhaustive `case` expression: missing pattern `_`
help: Haskell type `hs::Prelude::Bool` has no constructors that Emet can match; convert with `Haskell.toBool` from `std::Haskell`, or add a `_` branch
```

ほかの型では、`_` だけを示す。

```text
help: Haskell type `h::M::T` has no constructors that Emet can match; add a `_` branch
```

したがって、Haskell の `Bool` で分けるには、`case Haskell.toBool b of { True -> 1; False -> 0 }` と書く。

### 公開しない型の名前

型の名前を公開するモジュールがあれば、`h::M::T` の形で署名に書ける。
どのモジュールも公開しない型は、名前を書くと、無い型と同じ `E02102` にする。
その値は、`code (mk 0)` のように、式の中でだけ受け渡せる。
トップレベルの Emet の関数は署名が要るので、引数にするには、Haskell の側のラッパーのモジュールで型の名前を公開する。
Haskell でも、公開していない型の名前は書けない。

型の別名は、公開していない型の名前には当たらない。
[ADR 0153](0153-keep-haskell-types-distinct.md) が展開するためである。

### 存在型のコンストラクタ

存在型のコンストラクタは、公開していないコンストラクタと同じに扱う。
`tett23/mimoid ADR 0183`（`accepted-pending`）は、`HaskellCtorSig::is_existential` が真のコンストラクタの値を、呼び出し元が作ることも分けることも禁じるためである。
Emet はこのコンストラクタを環境に入れず、式やパターンに書くと `E02102` にする。
漏れとして名前を示すこともせず、`_` を求める。

この扱いは、`tett23/mimoid ADR 0183` を含む版に上げる変更で実装する。
それまでの mimoid は、存在型の宣言を読めない。

### 仕様書

`docs/specifications.md` の Haskell の import の説明に、網羅性の検査の規則、`_` が要る型、二つの help を書く。

## 実装しないこと

- パターンシノニムを Emet のパターンに使うこと。宣言のコンストラクタだけを数える。
- or パターンとレコードのパターンの網羅性。[ADR 0150](0150-check-or-and-record-pattern-exhaustiveness.md) で決める。
- `Rational` や `Set` などの変換の関数を足すこと。
- 公開していない名前を import したときの診断。使った位置で `E02102` になる。

## 型とデータ構造

```rust
// src/haskell_import.rs
pub struct HaskellDataBridge {
    // 既存のフィールドに加える。名前の無い場合を持つとき真。
    // 一部公開の型と、Emet で使えるコンストラクタが無い型がこれに当たる。
    pub needs_wildcard: bool,
}

// src/pattern.rs
pub struct ExternalDataSpec {
    // 既存のフィールドに加える。真なら、`_` だけが受ける場合を一つ足す。
    pub needs_wildcard: bool,
}
```

`build_external_data_specs` は、Haskell のデータ型では、環境のコンストラクタの代わりに、`HaskellDataBridge` の一覧を使う。
`HaskellDataBridge` を持たない Haskell の型（リスト、タプル、関数など）も、名前の無い場合だけを持つ型として調べる。

## 不変条件

- I1: 一部公開の型か、Emet で使えるコンストラクタが無い型を調べる `case`、関数の等式、ラムダ式に、`_` か変数のパターンが無ければ、`emet check` は `E02103` を返す。
- I2: Haskell のデータ型が網羅するかの判定は、コンストラクタを import したかと、どのモジュールから import したかで変わらない。import していないコンストラクタは、ほかの型の判定を変えない。
- I3: 全てのコンストラクタを公開した型では、公開したコンストラクタを全て書けば `case` は網羅し、その後の `_` は `E07100` になる。
- I4: 公開していないコンストラクタの値は、公開したコンストラクタのパターンに一致せず、`_` と変数のパターンに一致する。Emet を通して Haskell に戻すと、受け取った値と同じである。
- I5: `emet check` を通ったプログラムの、生成するコードと結果は、この ADR の前と同じである。

結果が `Int` の Haskell の関数は、表では `Haskell.toInt` を省いて書く。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `case mk 0 of { A n -> 7 }` | `E02103`、漏れは `_` | I1 |
| `f (A n) = 7` だけの関数の等式 | `E02103`、漏れは `_` | I1 |
| `case mk 0 of { A n -> 7; _ -> 9 }` | `9`。`E07100` は無い | I1, I4 |
| `case mk 5 of { A n -> n; _ -> 9 }` | `5` | I4 |
| `case mk 0 of { t -> code t }` | `300` | I1, I4 |
| `through (mk 0)` | `300` | I4 |
| Emet で作った `A 5` を `code` に渡す | `205` | I4 |
| `T(..)` を公開し、`import h::{A, mk}` で `A` の枝だけを書く | `E02103`、漏れは `B _` か `Z _` | I2 |
| `T(P)` と `T(Q)` を別のモジュールが公開し、`P` の枝だけを書く | `E02103`、漏れは `Q _` | I2 |
| 同じ型で `P` と `Q` の枝を書く | 網羅。期待した値 | I2, I3 |
| `T(..)` を公開し、`Z`、`A`、`B`、`_` の枝を書く | `_` に `E07100` | I3 |
| 型 `T` だけを公開し、`case mk 0 of {}` と書く | `E02103`、漏れは `_`。help は `_` だけを示す | I1 |
| 型 `T` だけを公開し、`f :: h::M::T -> Bool -> Int` の等式を `f t True = 1` だけにする | `E02103`、漏れは `_ False`。Haskell の型の help は付かない | I1 |
| 同じ `f` に `f t False = 0` を足す | 網羅。期待した値 | I1 |
| Haskell の `Bool` を返す `isBig` で、`case isBig (mk 0) of {}` と書く | `E02103`、漏れは `_`。help は `Haskell.toBool` を示す | I1 |
| Haskell の `Int` を返す `code` で、`case code (mk 0) of {}` と書く | `E02103`、漏れは `_`。help は `Haskell.toInt` を示す | I1 |
| 値の無い `data V` を公開し、`V` の値を `case v of {}` で調べる | `E02103`、漏れは `_` | I1 |
| `T(..)` を公開し、`import h::{A, mk}` と、別の Emet のモジュールの `data E = B Int \| C` を使い、`Maybe E` を `Just (B n)`、`Just C`、`Nothing` で分ける | 網羅。期待した値 | I2 |
| 公開していない `B` をパターンに書く | `E02102` | I1 |
| 型 `T` だけを公開し、署名に `h::M::T` を書いて受け渡す | 期待した値 | I4 |
| どのモジュールも公開しない型の名前を署名に書く | `E02102` | I1 |
| 同じ型の値を、`code (mk 0)` の形で渡す | `300` | I4 |

## 受けいれ条件

- A1: 不変条件の表の全ての入力が、aarch64-apple-darwin のネイティブと wasm32-wasip1 で期待のとおりになる。
- A2: `tests/adr0153.rs` と、既存の Haskell の import の試験が通る。
- A3: [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の peg-hs の試験が通る。

## テスト設計

`tests/adr0151.rs` に次の試験を置く。
期待する値は定数で書く。

- `adr0151_i1_missing_wildcard_is_rejected`
- `adr0151_i1_types_without_usable_constructors_need_a_wildcard`
- `adr0151_i2_exhaustiveness_ignores_import_lists`
- `adr0151_i2_unimported_constructors_do_not_shadow_emet_constructors`
- `adr0151_i3_fully_exported_types_are_unchanged`
- `adr0151_i4_hidden_constructor_values_pass_through`
- `adr0151_i4_types_without_constructors_and_without_names`

## トレードオフ

取り下げて、[ADR 0153](0153-keep-haskell-types-distinct.md) だけにする案がある。
peg-hs と golem に一部公開の型は無いので、この二つを動かす目的には、一部公開の部分は要らない。
しかし、漏れのある `case` が、診断なしで誤った値を返す誤りが残る。
import の一覧を短くしただけで起きる 6 行目の誤りは、全てのコンストラクタを公開した型でも起きる。
そこで、検査だけの小さな変更として残す。

mimoid の変更を待たずに、import しなかったコンストラクタの漏れだけを先に直すこともできる。
その場合は、`declared_constructors` を使わず、公開の一覧だけを集める。
一部公開の型の漏れは残るので、二つを分けずに実装することを推す。

今は検査を通るプログラムが、`E02103` で拒まれるようになる。
`case mk 5 of { A n -> n }` のように、たまたま正しい値を返すプログラムも含む。
拒むプログラムは、入力しだいで誤った値を返すので、互換より検査を優先する。

ライブラリがコンストラクタの公開をやめると、使う側の `case` に `_` が要るようになる。
公開していないコンストラクタを足しただけでも、同じことが起きる。
Haskell では警告にとどまるが、Emet は網羅性をいつも誤りとするので、そろえる。

値の無い Haskell の型を `case v of {}` で調べることはできなくなる。
`Int` のような型と見分ける情報を mimoid から出せば許せるが、使う例が無いので、`_` を求める規則にそろえる。

## 参考文献

- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0146](0146-add-float-and-double-types.md)
- [ADR 0150](0150-check-or-and-record-pattern-exhaustiveness.md)
- [ADR 0153](0153-keep-haskell-types-distinct.md)
- `tett23/mimoid ADR 0179`（`docs/adr/0179-report-unexported-constructors-in-haskell-interface.md`）
- `tett23/mimoid ADR 0183`（`accepted-pending`、`docs/adr/0183-support-the-ghc-extensions-of-golem-and-peg-hs.md`）
- Haskell 2010 Language Report、5.2 節「Export Lists」: <https://www.haskell.org/onlinereport/haskell2010/haskellch5.html>
