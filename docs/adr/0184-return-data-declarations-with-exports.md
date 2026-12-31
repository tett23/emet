# ADR 0184: 公開関数の一覧と一緒に、公開データ型の宣言を返す

Status: accepted-pending

## 文脈

ホストは、読み込んだ Emet のプログラムの公開関数を `exports` の応答から知り、値を渡して呼ぶ。
応答は、引数と戻り値の型を構造で持つ。

しかし、その型を利用者が `data` で宣言していると、ホストは値を作れない。
応答には型の名前 `Grade` があるだけで、構築子の名前も欄の型も無いからである。

golem は、この情報を必要とする。
`golem root ADR 0583` は、利用者が宣言した公開の構築子から原稿の中で値を作り、関数に渡せると決めている。
以前は golem の中の Haskell の実装が構築子を調べていた。
今の golem は emet を呼び、構築子を知る方法が無いので、この決定を満たせない。

この ADR は、公開データ型の宣言をホストに返す応答の形を決める。

## 用語

- **入口**: ホストが読み込むときに指定する、プログラムの最初のモジュール。
- **モジュールの識別子**: `"package"`、`"package::one"`、`"golem::types"` のような、モジュールを指す文字列。値の `$data.module` に入る。
- **入口のパッケージ**: 入口のモジュールが属するパッケージ。識別子が `"package"` か、`"package::"` で始まるモジュールからなる。

## 調査した事項

基準は `main` のコミット `9a51fd4` である。
動きは、このコミットのソースに依存する小さな Rust のプログラムで `EmbedEngine::query_exports`、`document_symbols`、`call_function` を呼んで確かめた。

### 応答に無いもの

- `exports` の一覧は、型シグネチャの宣言だけから作る（[embed.rs の 1103 行め](https://github.com/tett23/emet/blob/9a51fd43ccb1f0401b3528c19f8de8fcb09e6f5e/src/embed.rs#L1103-L1170)）。
  `pub data Grade = Plainly | Rated Nat` と `pub mk :: Nat -> Grade` を持つファイルでは、一覧は `mk` 一つで、戻り値は `Con { name: "Grade", args: [] }` である。
- `document_symbols` は、`Grade` の下に `Plainly` と `Rated` を返す。
  `Rated` の `detail` は `None` で、欄の型 `Nat` は分からない。
- 型の構造は、型を宣言したモジュールの識別子を持たない。
  `import "./one.emet"` で取り込んだ `Grade` も、`Con { name: "Grade", args: [] }` になる。
  `A.Grade` と書いた型は `QualCon { module: ["A"], … }` になり、`A` は原稿に書いた修飾である。

### モジュールの識別子と入口

同じファイルの型でも、識別子は入口によって変わる。
入口が `src/two.emet` のとき、取り込んだ `src/one.emet` の `Grade` の値は `type_module: Some("package::one")` を持つ。
入口のモジュールで宣言した `Outer` の値は `Some("package")` を持つ。

golem は `.emet` のファイルごとに、そのファイルを入口にして読み込む。
そのため、二つのプログラムの間で同じ型かどうかは、識別子だけでは決められない。

### 渡した値の検査

`call_function` は、ホストが渡した `data` の値を宣言と照らさない。

- 宣言に無い構築子 `Nope` を持つ `Grade` の値も、関数はそのまま受け取って返した。
- `type_module` を `"package::nowhere"` にした値も、`"package"` の値と同じ結果になった。

型の合わない値を断るには、ホストが宣言を知っている必要がある。

## 比べた案

| 案 | 内容 | 判断 |
| --- | --- | --- |
| 1. `exports` の応答に足す | 同じ応答に、データ型の一覧と型の由来を足す | 採る |
| 2. 別の問い合わせを作る | 新しい種類 `data_types` と、対応する C ABI の関数を足す | 採らない |
| 3. ホストが今の問い合わせから組み立てる | `document_symbols` の結果か、ホストが自分で読んだ構文木を使う | 採らない |
| 4. 変えない | golem の側で、決定を取り下げる | 採らない |

案 2 は、ホストがいつも二つを組にして呼ぶことになる。
関数の型と宣言は、同じ検査の結果でなければ対応が取れない。

案 3 のうち `document_symbols` には、欄の型が無い。
構文木から組み立てると、ホストが取り込みと型の別名の解決をもう一つ持つことになる。

案 4 は、値を文字列や Symbol で渡し、`.emet` の中で `data` に替える書き方が今でもできるので、成り立つ。
ただし、golem の採択済みの決定を変えることになり、emet だけでは決められない。

## 実装すること

### データ型の一覧

`emet_program_exports_cbor` と、`emet_ide_query_cbor` の `exports` の応答に、配列 `data_types` を足す。
今ある `exports` と `diagnostics` は、下の `origin` を除いて変えない。

一覧に載せるのは、読み込んだモジュールのうち、入口のパッケージに属するものの、`private` でない `data` と `newtype` の宣言のすべてである。
依存パッケージと標準ライブラリの型、ホストが登録した型、Haskell から取り込んだ型は載せない。
並びは、モジュールの識別子の順、同じモジュールの中では宣言の順とする。
`exports` の問い合わせでも、入口は `files` の `emet.toml` が指すモジュールとし、`file` に何を指定しても同じ一覧を返す。
`files` の無い `source` だけの問い合わせでは、そのソースを入口とみなす。

一つの要素は、次の欄を持つ。

- `name`: 型の名前。
- `module`: モジュールの識別子。その型の値の `$data.module` と同じ文字列である。
- `file`: 宣言のあるファイル。ホストが `files` に渡したキーと同じ文字列である。
- `visibility` と `declaration_line`: `exports` の要素と同じ意味である。
- `params`: 型引数の名前の配列。
- `constructors`: 構築子の配列。宣言の順に並べる。

構築子は `name`、`fields`、`result` を持つ。
`fields` は欄の配列で、欄は `type`、`name`、`visibility` を持つ。
レコードの欄でなければ、`name` と `visibility` は `null` である。
`result` は構築子が作る値の型で、GADT（構築子ごとに結果の型を書く `data`）でも型引数の対応が分かる。

欄と結果の型は、`exports` の `params` と同じ型の構造で書く。
型の別名は、`exports` と同じく展開する。
型の検査が失敗して型を解決できないときは、`exports` と同じく構文から作る。

### 型の由来

型の構造の `con` と `qual_con` に、欄 `origin` を足す。
値は、その型を宣言したモジュールの識別子である。
言語に組み込みの型、ホストが登録した型、Haskell から取り込んだ型、解決できなかった型では `null` とする。

ホストは、`origin` と型の名前の組を `data_types` の `module` と `name` の組に当てて、宣言を引く。
引けない型は、入口のパッケージの公開データ型ではない。

### Rust の公開 API

`LoadedProgram::data_types()` が、読み込みのときに求めた一覧を返す。
`EmbedEngine::query_data_types` が、`query_exports` と同じ引数で一覧と診断を返す。
`LoadedProgram` の一覧は、[ADR 0180](0180-share-parsed-modules-between-entry-points.md) の公開関数の一覧と同じく、呼ばれるたびに検査し直さない。

仕様書の IDE の問い合わせと C ABI の項に、足した欄を書く。

## 実装しないこと

- ホストが渡した `data` の値を、emet が宣言と照らして検査すること。
- プログラムによらない、モジュールの識別子を作ること。ホストは `file` で同じ宣言かどうかを決める。
- 型クラス、エフェクト、型の別名の宣言を返すこと。
- `deriving` の内容を返すこと。

## 型とデータ構造

```rust
pub struct DataTypeInfo {
    pub name: String,
    pub module: String,
    pub file: String,
    pub visibility: String,
    pub declaration_line: usize,
    pub params: Vec<String>,
    pub constructors: Vec<ConstructorInfo>,
}

pub struct ConstructorInfo {
    pub name: String,
    pub fields: Vec<ConstructorFieldInfo>,
    pub result: TypeStruct,
}

pub struct ConstructorFieldInfo {
    pub name: Option<String>,
    pub visibility: Option<String>,
    pub ty: TypeStruct, // CBOR のキーは "type"
}
```

`TypeStruct::Con` と `TypeStruct::QualCon` に `origin: Option<String>` を足す。

`src/two.emet` が `src/one.emet` の `Grade` を取り込むとき、`data_types` の要素は次の形になる。

```json
{
  "name": "Grade", "module": "package::one", "file": "src/one.emet",
  "visibility": "pub", "declaration_line": 1, "params": [],
  "constructors": [
    { "name": "Plainly", "fields": [],
      "result": { "kind": "con", "name": "Grade", "args": [], "origin": "package::one" } },
    { "name": "Rated",
      "fields": [ { "name": null, "visibility": null,
        "type": { "kind": "con", "name": "Nat", "args": [], "origin": null } } ],
      "result": { "kind": "con", "name": "Grade", "args": [], "origin": "package::one" } }
  ]
}
```

## 不変条件

- I1: `data_types` は、入口のパッケージの読み込んだモジュールにある `private` でない `data` と `newtype` の宣言と、一対一に対応する。
- I2: 一覧の型の値を関数が返すとき、`$data` の `module`、`type`、`ctor` は、それぞれ要素の `module`、`name`、構築子の一つの `name` と等しく、`fields` の長さはその構築子の欄の数と等しい。
- I3: 型の構造の `origin` が入口のパッケージのモジュールを指し、その型が `private` でなければ、`origin` と名前の組に当たる要素がちょうど一つある。
- I4: 入口のパッケージの一つのファイルの宣言は、どの入口から読み込んでも、`module` と `origin` を除いて同じ要素になる。
- I5: `emet_program_exports_cbor` と `exports` の問い合わせは、同じ `files` に同じ `data_types` を返す。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `data` の無いプログラム | `data_types` は空の配列 | I1 |
| `pub data` が一つと、`private` の `data` が一つ | 要素は公開の一つ | I1 |
| 欄の無い構築子と、欄が一つの構築子 | `fields` は長さ 0 と 1 で、返る値の `fields` と合う | I2 |
| レコードの構築子 | 欄の `name` が宣言の順に並ぶ | I1, I2 |
| 二つのモジュールが同じ名前の型を宣言し、`A.Grade` と `B.Grade` を引数に取る | `origin` が異なり、別の要素を引ける | I3 |
| 公開関数が `private` の `data` を返す | `origin` はモジュールを指し、当たる要素は無い | I3 |
| 同じファイルを、入口として読むときと、取り込んで読むとき | `file`、構築子、欄が同じ | I4 |
| 同じ `files` で `file` だけを変えた二つの問い合わせ | 同じ `data_types` | I5 |

## 受けいれ条件

- A1: I1 から I5 のテストが通る。
- A2: `exports` の応答から `data_types` と `origin` を除くと、変更の前の応答と同じである。
- A3: 仕様書の C ABI と IDE の問い合わせの項に、`data_types` と `origin` がある。

## テスト設計

- `adr0184_i1_…`: 可視性、`newtype`、レコード、GADT、依存パッケージの型を混ぜたプログラムで、一覧を期待する一覧と比べる。
- `adr0184_i2_…`: 構築子ごとに、その値を返す関数を呼び、返った `$data` を一覧と照らす。
- `adr0184_i3_…`: 修飾した型と取り込んだ型の `origin` から要素を引く。
- `adr0184_i4_…`: 一つのファイルを二つの入口から読み、要素を比べる。
- `adr0184_i5_…`: C ABI の二つの口の応答を比べる。
- `adr0184_a2_…`: [ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md) のテストのプログラムで、足した欄を除いた応答を、変更の前の応答と比べる。

## トレードオフ

ホストは、一度の呼び出しで関数の型と宣言をそろえて受け取れる。
今の golem は、応答から名前で欄を引き、知らない欄を読まないので、足した欄があっても動きは変わらないと見込む。
emet を上げる前と後で golem の動きを比べることは、していない。

応答は、データ型を使わないホストにも大きくなる。
読み込みの時間への影響は測っていない。

`TypeStruct` に欄を足すので、Rust の API で `Con` か `QualCon` をすべての欄を書いて組み立てるか照合しているコードは、直す必要がある。

型の検査の結果から `origin` を求める方法は、まだ試していない。
今の型の表現 `Ty::Con` が持つのは名前だけなので、名前を宣言へ引き直す処理が要ると見込む。

golem は、この ADR の実装を含む emet に上げた後で、構築子の登録、型の写し方、返った値の写し方を直す。
その作業は `golem root ADR 0583` の範囲であり、この ADR では決めない。

## 参考文献

- [ADR 0033](0033-declaration-annotations-and-structured-ide-queries.md)。`exports` の問い合わせと型の構造。
- [ADR 0034](0034-c-abi-host-module-data-origin-and-explain.md)。値の `$data.module`。
- [ADR 0180](0180-share-parsed-modules-between-entry-points.md)。読み込んだプログラムの公開関数の一覧。
- [golem root ADR 0583](https://github.com/tett23/golem/blob/256b96ed2aedfc5024002b242d6701efe10ead2b/docs/adr/0583-type-closed-choices-and-style-symbols.md)。公開の構築子を原稿から使う決定。
