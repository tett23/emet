# ADR 0141: Haskell との境界の値を実際の型で変換し、渡せない型は検査で拒む

Status: superseded-pending [{"part":"実装すること","by":["docs/adr/0142-follow-haskell-evaluation-at-the-boundary.md"],"kind":"replace","note":"値を最後まで評価して作り直す変換を、要求されたときに評価する変換に置き換える"},{"part":null,"by":["docs/adr/0153-keep-haskell-types-distinct.md"],"kind":"replace","note":"実装せずに、Haskell の型を別の型とする決定に置き換える"}]

## 文脈

Emet は、`emet.toml` の依存に `lang = "haskell"` を書いた `.hs` モジュールを import して、ネイティブと wasm で動かせる（[ADR 0103](0103-import-haskell-modules-via-mimoid.md)、[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)、[ADR 0112](0112-haskell-stdlib-namespace.md)）。
Emet の値と Haskell の値はメモリ上の形が違うため、境界のラッパーが型に従って値を作り直す。
境界を越えられない型（`IO`、`ST`、`Int#` など）は、Emet が参照したときに `E03006` で拒む（[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)）。

しかし、境界の変換には、型を最後まで見ていない箇所がある。
型引数を持つデータ型、自分を含むデータ型、`Double` を使うと、`emet check` とビルドは成功し、実行すると誤った値を出すか、何も言わずに終わる。
型クラス制約を持つ関数を使うと、`emet check` は成功し、ビルドが Emet のソースの位置を持たないエラーで失敗する。

この ADR は、境界を越える値を実際の型に従って変換することと、変換できない型を `emet check` で拒むことを決める。
Haskell を import した Emet のプログラムは、`Double` と `Float` を除いて、検査を通れば正しい値を出すか、Haskell の側の失敗で止まり、誤った値を出さない。
止まった理由を示す方法は、`tett23/mimoid ADR 0167`（提案中）が決める。

## 調査した事項

調査は 2026-12-22 に行った。
バイナリは emet `e8d33d3` のリリースビルドである。
`src/` の内容は main `4d3ab5a` と同じで、`Cargo.toml` が固定する mimoid の版だけが違う（バイナリは `d05d60e8`、main は `24c4433`）。
対象は aarch64-apple-darwin のネイティブで、Haskell のモジュール `M` を依存 `h` として import した。

| Haskell の定義 | Emet での使い方 | `emet check` とビルド | 実行の結果 |
| --- | --- | --- | --- |
| `inc :: Int -> Int` | `inc 41` | 成功 | `42`（正しい） |
| `[Int]` を受け取る関数と返す関数 | 双方向に渡す | 成功 | 期待した値 |
| Emet のラムダ式を受け取る高階関数 | `map` と `foldr` に当たる関数 | 成功 | 期待した値 |
| `data Box a = Box a` と `mk :: Int -> Box [Int]` | `mk 3` の中のリスト `[3, 4]` を合計する | 成功 | `0`（期待は `7`） |
| `data Tree = Leaf \| Node Tree Int Tree` を返す `insert` | Emet で節を数える | 成功 | 出力なし、終了コード `1`（期待は `1` の出力） |
| 同じ `Tree` を受け取る `total` | Emet で作った木を渡す | 成功 | 出力なし、終了コード `1`（期待は `3` の出力） |
| `data Rose = Rose Int Forest` と `data Forest = FNil \| FCons Rose Forest` を返す関数 | Emet で全ての `Int` を合計する | 成功 | `2`（期待は `7`） |
| `half :: Double -> Double` と `isHalf :: Double -> Int` | `isHalf (half 1)` | 成功 | `0`（期待は `1`） |
| `same :: Eq a => a -> a -> Bool` | `same 'a' 'a'` | 検査は成功、ビルドは `E09008: unknown function '__hs_wrap__h__same'`（位置は `<mimoid>:1:1`） | なし |

原因は、`src/haskell_import.rs` の次の箇所にある（行番号は main `4d3ab5a`）。

1. データ型の変換（3465 行と 3680 行）は、宣言から作った `field_tys` だけを使い、`HsBoundaryTy::Data` の `args` を見ない。`Box [Int]` のフィールドの型は型変数のままなので、`HsBoundaryTy::Poly` として変換せずに渡る。
2. `transparent_data`（3719 行）は、自分を直接に含むデータ型に `None` を返す。その型の値は、変換せずに渡る。上の表の `Rose` は、中にある `Forest` が自分を含むので、`Forest` の部分が変換されない。
3. `hs_ty_to_emet` は `Double` と `Float` を Emet の `Rat` に対応させる（2070 行）。Haskell の値は浮動小数点数で、Emet の値はそうではない。
4. `build_compiled_dep_from_parts` は、制約の無い関数にだけラッパーを作る（2747 行）が、制約のある関数も同じラッパーの名前で登録する。

`Rat` については、Haskell を使わない Emet のプログラムでも、`1 / 2` を含むネイティブのビルドは `E09002: exact rational literal 1/2 cannot be represented in mcore-ir v1` で失敗した。
今の Emet には浮動小数点数の型が無く、`Rat` をネイティブで表す方法も無い。

## 実装すること

### 型引数を入れた変換

データ型の変換は、コンストラクタのフィールドの型に、実際の型引数を入れてから行う。
`Box [Int]` のフィールドの型は、型変数ではなく `[Int]` になる。
Haskell から Emet への変換と、Emet から Haskell への変換の両方に当てはめる。
データ型の定義は、修飾した名前だけで探す。今の `transparent_data` は短い名前の一致も受けいれるので、別のモジュールの同じ名前の型と取り違えうる。

### 再帰するデータ型の変換

コンストラクタを公開したデータ型は、自分を含む型も、互いに含み合う型も変換する。
変換は、リストと同じく、型引数を入れた型ごとに一つの補助関数を作り、再帰する場所ではその関数を呼ぶ。

### 型変数と、中を見ない型の扱い

型変数の値は、今と同じく変換せず、Emet の形のまま Haskell に渡し、そのまま受け取る。
制約の無い Haskell の関数は、型変数の値の中を見られないので、これで正しい。

コンストラクタを公開しないデータ型と、Haskell の標準ライブラリのデータ型（`is_opaque_hs_std_type`。`Map` など）は、今と同じく中身を変換せずに渡す。
この二つをまとめて、中を見ない型と呼ぶ。

中を見ない型の値の中身は、いつも Haskell の形とする。
`Map Int [Int]` の中のリストは、どの関数が作った値でも、Haskell の形のリストである。
具体的な型の関数だけで値を渡し合う限り、Emet は中身に触れないので、型引数が何であってもこの決まりは守られる。

この決まりを破りうるのは、中を見ない型の型引数に自分の型変数を持つ、制約の無い関数である。
`elems :: Map k a -> [a]` は、Haskell の形の要素を、型変数の値として Emet に出す。
`singleton :: k -> a -> Map k a` は、Emet の形の値を、型変数の値として `Map` に入れる。
型変数の値は変換されないので、`a` が `List Int` のとき、どちらも形を取り違える。

そこで、こうした型変数に入る型を、参照ごとに調べる。
対象の型変数は、関数の型に現れるデータ型のうちコンストラクタを公開したものをフィールドの型まで展開したときに、中を見ない型の型引数の中に現れるものとする。
その型変数に入る型は、Emet と Haskell で同じ形の型に限る。
同じ形の型は、Emet の `Int`、`Nat`、`Bool`、`Char`、`()` と、中を見ない型である。
ほかの型か、Emet の関数の型変数が入る参照は拒む。
Emet の関数の型変数を拒むのは、その関数の呼び出し元が `List Int` を入れうるためである。

### 境界を越えられない型の追加

次の型を、[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) の境界を越えられない型に加える。

- 型クラス制約を持つ関数の型。
- 型構築子を引数に取るデータ型（`data T f = T (f Int)` など）。Emet の型との対応を決めていない。
- 型引数を変えながら再帰するデータ型（`data Nest a = E | N a (Nest [a])` など）。必要な補助関数の数が有限にならないことがある。

最後の型は、データ型の宣言だけで判定する。
互いに含み合うデータ型の組の中で、フィールドに現れる同じ組のデータ型の型引数が、そのデータ型の宣言の型変数の並びと違うときに拒む。
`Box (Box [Int])` のように、使う側で型引数が入れ子になるだけの型は拒まない。

これらの型の扱いは [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) と同じである。
Emet が名前を指定した import または修飾した参照で使ったときだけ `E03006` を出し、使わなければ同じモジュールのほかの関数はそのまま使える。
`import h::*` は拒む関数を取り込まないので、その後の修飾しない参照は、今と同じ `E02102` になる。
メッセージは、関数の名前、理由、回避の方法を含む。
理由は次の文とする。

| 型 | メッセージの理由と help |
| --- | --- |
| 型クラス制約 | `class constraint Eq a is not supported at the Emet boundary`。help は `export a wrapper with a concrete type from the Haskell module` |
| 中を見ない型の型変数に入る型 | `type variable a of elems is List Int here, but it is stored inside opaque Haskell type Data.Map.Map`。help は `export a function with a concrete type from the Haskell module` |
| 型構築子の引数 | `data type M.T takes a type constructor`。help は型クラス制約と同じ |
| 型引数が変わる再帰 | `data type M.Nest recurses at a different type argument`。help は型クラス制約と同じ |

### 前の決定との関係

[ADR 0103](0103-import-haskell-modules-via-mimoid.md) の「実装すること」3 は、型クラス制約を持つ関数も Emet から呼べるとする。
その部分は、型クラス制約を持つ関数の呼び出しを別の ADR で決めて実装するまで、この ADR が拒否に置き換える。
この ADR を採択するとき、[ADR 0103](0103-import-haskell-modules-via-mimoid.md) のステータスにこの部分の置き換えを記録する。

## 実装しないこと

- 型クラス制約を持つ関数の呼び出し。別の ADR で決める。
- 遅延した値の扱いと、終わらない値の変換。別の ADR で決める。
- `Double` と `Float` の対応。Emet にこの二つの型を加える別の ADR で決める。それまで、上の表の `isHalf` の誤りは残る。
- `IO` の関数の呼び出し。[ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) の拒否を保つ。
- `Integer` と `Word8` などの桁あふれの扱い。mimoid はこれらを `Int` の別名とするので、境界では区別できない。

## 型とデータ構造

```rust
// src/haskell_import.rs
pub struct HaskellCtorBridge {
    // 既存のフィールド。データ型の i 番目の型変数を HsBoundaryTy::Param(i) で表す。
    pub field_tys: Vec<HsBoundaryTy>,
}

pub enum HsBoundaryTy {
    // 既存の変種に加える。宣言のフィールドの型にだけ現れ、Data の args の i 番目で置き換える。
    Param(u32),
}
```

データ型の補助関数の表は、向き、データ型の修飾名、型引数の組をキーにする。

## 不変条件

- I1: コンストラクタを公開したデータ型の値は、型引数がどの境界の型でも、境界を越えた後に、越える前と同じコンストラクタと、同じ値のフィールドを持つ。
- I2: 自分を含むデータ型と互いに含み合うデータ型の有限の値は、I1 を満たす。
- I3: 「境界を越えられない型の追加」の型を持つ公開関数を、Emet が名前を指定した import か修飾した参照で使うと、`emet check` が、参照の位置と関数の名前を持つ `E03006` を返す。
- I4: I3 の関数を公開するモジュールでも、Emet がその関数を参照しなければ、検査、ビルド、実行は成功する。
- I5: `emet check` を通ったプログラムのビルドは、Haskell の公開関数のラッパーが無いことを理由に失敗しない。
- I6: `emet check` を通ったプログラムでは、中を見ない型の値の中身はいつも Haskell の形である。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Leaf` を境界で往復させる | `Leaf` | I2 |
| `mk 3 :: Box [Int]` の中のリストを Emet で合計する | `7` | I1 |
| Emet で作った `Box [3, 4]` を Haskell で合計する | `7` | I1 |
| `Box (Box [Int])` を Haskell から受け取り合計する | 期待した値 | I1 |
| 別の二つのモジュールが同じ名前の違うデータ型を公開し、両方を受け取る | それぞれ期待した値 | I1 |
| `insert 3 Leaf` の節を Emet で数える | `1` | I2 |
| Emet で作った `Node (Node Leaf 1 Leaf) 2 Leaf` を `total` に渡す | `3` | I2 |
| `Rose` と `Forest` の値を双方向に渡して合計する | 期待した値 | I2 |
| 深さが 10 万の片側に偏った `Tree` を受け取り数える | `100000` | I2 |
| 要素が 100 万個のリストを受け取り数える | `1000000` | I2 |
| `import h::{same}`（`Eq a =>`） | `E03006`、help に具体的な型のラッパー | I3 |
| `Nest Int` を返す関数を import する | `E03006` | I3 |
| `T []`（`data T f = T (f Int)`）を返す関数を import する | `E03006` | I3 |
| `Map Int Int` を返す関数を import する | 成功 | I4 |
| `Map Int [Int]` を返す関数を import し、`Map Int [Int] -> Int` の関数に渡す | 期待した値 | I4, I6 |
| `Set Text` のフィールドを持つ公開データ型を受け取り、Haskell の関数に返す | 期待した値 | I1, I6 |
| `elems` を `Map Int [Int]` に使う | `E03006`、help に具体的な型の関数 | I3, I6 |
| `singleton` に `List Int` を値として渡す | `E03006` | I3, I6 |
| Emet の関数 `f :: Map k a -> List a` の中で `elems` を使う | `E03006` | I3, I6 |
| `elems` を `Map Int Int` に使う | 期待したリスト | I6 |
| `import h::*` の後に `same 1 1` と書く | `E02102` | I4 |
| `same` と `inc` を公開するモジュールから `import h::{inc}` | 検査と実行に成功 | I4 |
| 同じモジュールから `import h::*` として `inc` だけを使う | 検査と実行に成功 | I4, I5 |

## 受けいれ条件

- A1: `tests/adr0141.rs` が I1 から I6 を、aarch64-apple-darwin のネイティブと wasm32-wasip1 で確かめる。
- A2: 既存の Haskell の import の試験（`tests/adr0103.rs`、`tests/adr0110.rs` から `tests/adr0133.rs`）が通る。型クラス制約を持つ関数を参照する試験があれば、具体的な型のラッパーを使うように直す。
- A3: [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の peg-hs の試験が通り、実行時間の変化を PR に書く。再帰するデータ型の変換が増えるためである。

## テスト設計

`tests/adr0141.rs` に次の試験を置く。

- `adr0141_i1_instantiated_data_fields_convert_both_ways`
- `adr0141_i2_recursive_and_mutually_recursive_data_roundtrip`
- `adr0141_i3_reject_ineligible_types`
- `adr0141_i4_unreferenced_ineligible_export_is_allowed`
- `adr0141_i5_check_success_implies_wrapper_exists`
- `adr0141_i6_opaque_contents_stay_in_haskell_form`

I1 と I2 の試験は、Haskell の側で計算した値と Emet の側で計算した値を比べる。
変換が間違っていても双方が同じ誤りをしないように、期待する値も定数で書く。

## トレードオフ

再帰するデータ型を変換すると、値が境界を越えるたびに、大きさに比例した時間がかかる。
変換しない場合は一定の時間で渡せるが、Emet がコンストラクタを照合すると今のように壊れる。
Emet が中を見ない型は、Haskell のモジュールがコンストラクタを公開しなければ、今と同じく一定の時間で渡せる。

Emet のプログラムがコンストラクタを参照するかで変換を切り替える案もある。
この案では、別のモジュールがコンストラクタを一つ使うだけで、離れた場所の評価の範囲と速さが変わる。
振る舞いを Haskell のモジュールの公開のしかただけから読み取れるように、この案は採らない。

中を見ない型の型引数そのものを、同じ形の型に限る案もあった。
この案は宣言だけを見れば判定できるが、`Map Text Int` を型に含む関数をすべて拒む。
peg-hs（`758ba17`）では、`Set Expected` をフィールドに持つ `ParseError` と `SyntaxError`、`Set Text` をフィールドに持つ `Analysis` が、これに当たる。
Emet からの構文解析がほとんど書けなくなるので、この案は採らない。

型変数に入る型を参照ごとに調べるには、型検査器が、参照ごとに型変数に入った型を記録する必要がある。
代わりに、拒むのは、中を見ない型の中身を Emet へ取り出すか Emet から入れる、多相な関数の参照だけになる。
この参照も、呼び出しの型に合わせた変換を作れば通せる。
ただし、Emet の多相な関数の中では型が決まらず、一部の参照しか救えないので、この ADR では行わない。

## 参考文献

- [ADR 0103](0103-import-haskell-modules-via-mimoid.md)
- [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)
- [ADR 0112](0112-haskell-stdlib-namespace.md)
- [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)
- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- `tett23/mimoid ADR 0167`（提案中、`docs/adr/0167-report-uncaught-exceptions.md`）
- `tett23/peg-hs` `758ba17`: `packages/peg-runtime/src/Peg/Runtime/Internal.hs:198-201,224`、`packages/peg-grammar/src/Peg/Grammar/Check.hs:68-76`
- `tett23/emet` `4d3ab5a`: `src/haskell_import.rs:2070,2747,3465,3680,3719`
