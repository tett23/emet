# ADR 0064: エフェクト行の要素にリテラルの引数を書く

Status: superseded [{"part":"実装すること","by":["docs/adr/0069-bare-effects-do-not-satisfy-type-variable-arguments.md"],"kind":"supplement","note":"引数なしの要素は型の変数を引数に持つ要求を満たさない"}]

## 文脈

`tett23/golem` の Emet は、関数が処理系に求めるもの（要求）を、シグネチャのエフェクト行に書く（`tett23/golem ADR 0161`）。
要求には文字列の引数を付けられる。
たとえば `String -> <file "data/words.tsv"> Inlines` は、関数がプロジェクトのルートからの相対パス `data/words.tsv` のファイルだけを読むことを表す。
Golem は、この引数を使って、読むファイルを読み込みの時点で見つけ、ないファイルを関数の呼び出しの前にエラーにする。

`tett23/golem ADR 0659` は、Golem の Emet を自前の Haskell の実装から tett23/emet の埋め込みに替える。
しかし、tett23/emet のエフェクト行の要素は、整数のほかのリテラルを引数に取れない。
そのため、Golem の `.emet` の要求を tett23/emet で表せない。

指示者は、文字列を引数に取る要求を tett23/emet に入れるよう求め、引数を文字列に限る必要はないとした。
この ADR は、エフェクト行の要素にリテラルの引数を書く構文と、その型検査と、ホストへの渡し方を決める。

この ADR では、語を次の意味で使う。

- エフェクト行: シグネチャの `<` と `>` で囲んだエフェクトの並び（[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)）。
- 要素: エフェクト行に並べた一つのエフェクト（`File`、`File "a"`）。
- リテラル: 文字列、文字、数（`Nat`、負の `Int`、`Rat`）、Symbol のリテラル。字句は式のリテラルと同じである。
- 引数つきの要素: 引数を一つ取る要素。引数は、リテラル、リテラルのタプル、依存関数の引数のどれかである（`File "a"`、`Http ("GET", "example.com", 443)`、`File path`）。
- 引数なしの要素: 引数を取らない要素（`File`）。
- ラベル: 型検査が要素を区別するときの鍵。

## 調査した事項

`9ce2f9a` の `src/syntax.rs` の `EffectRowExpr`（180 行）は、要素を `Vec<Spanned<TypeExpr>>` で持つ。
要素は型なので、`<State Int>` のような型の適用は書ける。
型の位置のリテラルは整数（`TypeExpr::IntLit`）だけで、文字列、文字、有理数、Symbol のリテラルは無い。
2 要素以上のタプルの型（`TypeExpr::Tuple`、373 行）は書ける（[仕様書](../specifications.md) 109 行）。

次の二つのソースを `emet lint` で解析し、どちらも 1 行 12 列で `E01009`「expected effect name or `| row_var` in `<...>`」になることを確かめた。

```
f :: <File "a.tsv"> String
f :: <file "a.tsv", http | e> String
```

使った実行ファイルは、指示者の作業コピー（`docs/adopt-adr-0044-0045`）でビルドしたものである。
`9ce2f9a` の `syntax.rs` のエフェクト行の解析（3575〜3676 行）にも、文字列のリテラルを受け付ける分岐は無い。
なお、英小文字の `file` は、エフェクト行の中では `|` の無いエフェクト行の変数として読まれ、型検査で `E04009` になる（`EffectRowExpr::bare_vars`、184 行）。

ホストの入出力は、組み込みのエフェクト `File`、`Dir`、`Net` などで表す（`src/effects.rs` 9〜11 行、[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)）。
`stdlib/File.emet` は、`effect File` の操作（1〜8 行）と、それを包む公開の関数 `read`、`write`、`exists`、`remove`、`readBytes`、`writeBytes`（10〜15 行）を持つ。
包む関数の型は、どれも引数なしの要素 `<File>` を持つ。
エフェクトの名前は英大文字で始める（[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)）。

型検査は、エフェクト行の中の重複を `E04003` で拒否する（`src/typesys.rs` 2787 行）。
依存関数の型 `(x :: T) -> U` は書ける（[ADR 0003](0003-type-system-hkt-dependent-refinements.md)）。
ただし、呼び出しの引数を、結果の型の中の `x` に代入する仕組みは、`typesys.rs` に見当たらない。

`ExportInfo` のエフェクトの一覧は文字列の列（`Vec<String>`、`src/embed.rs` 301 行）である。
各文字列は、要素を `format_type_expr_fallback` で書き出したものである（`embed.rs` 1046〜1048 行）。
実行時の許可は、エフェクトの名前の集合 `allowed_effects` で判定する（`src/eval.rs` 64 行）。

## 実装すること

### 構文

エフェクト行の要素に限り、英大文字で始まるエフェクトの名前の後に、リテラルを一つ書けるようにする。
複数の値を渡したいときは、2 要素以上のリテラルのタプルを一つの引数として書く（`Http ("GET", "example.com", 443)`）。
タプルは今の型のタプル（`TypeExpr::Tuple`）で表し、要素はリテラルに限る。
種類の違うリテラルを一つのタプルに混ぜてよい。
要素は今と同じく型の適用として表し、引数の位置にリテラルの型を置く。
整数は今の `TypeExpr::IntLit` を使い、ほかのリテラルには新しい型 `TypeExpr::Lit` を足す。
依存関数の引数を渡す要素（`File path`）は、今の構文のまま書ける。
シグネチャの依存関数の引数 `(path :: String)` と同じ名前の英小文字の引数は、型の変数ではなく、その依存関数の引数として読む。
それ以外の英小文字の引数（`<State s>` の `s`）は、今と同じく型の変数である。

```haskell
reading :: String -> <File "data/words.tsv"> String
twoFiles :: String -> <File "data/words.tsv", File "data/terms.tsv" | e> String
```

エフェクト行の外の型の位置（`Maybe "x"` など）の、整数でないリテラルは、構文エラー `E01009` とする。
整数のリテラルは、今と同じく型の位置に書ける。
引数を二つ以上並べた要素（`File "a" "b"`）は、構文エラー `E01009` とする。
リテラルでない要素を含むタプル（`File ("a", Int)`）も、構文エラー `E01009` とする。

Golem の英小文字の名前（`file "..."`）は、構文エラー `E01009` とする。
Golem の `.emet` は、tett23/emet の埋め込みに移るときに `File "..."` に書き換える。

構文は、実装する時点で main にある構文解析器に足す。
[ADR 0063](0063-parse-sources-with-peg-hs.md) が main に入っていれば `grammar/Emet.hpeg` と `src/cst.rs` に、入っていなければ `syntax.rs` に足す。
後者のとき、[ADR 0063](0063-parse-sources-with-peg-hs.md) の基準の版はこの構文を含む。
あわせて、整形器と LSP の `semanticTokens` を新しい要素に対応させる。

### 型とラベル

引数つきの要素のラベルは、名前と引数の組とする。
リテラルは値で比べる。数は Emet の数値の階層で比べ、`1` と `1.0` は等しい。
タプルの引数は、要素の値の並びとして比べる。
`Http ("GET", "a")` と `Http ("GET", "b")` は別のラベルである。
`File "a"` と `File "b"` は別のラベルであり、同じエフェクト行に並べられる。
同じラベルを二度書くと、今と同じ `E04003` になる。

### 要求の包含

呼び出し先の要求を呼び出し元のエフェクト行が満たすかの検査に、次の規則を足す。

- 引数なしの要素 `File` は、`File` と、引数つきの要素 `File "s"` のどちらの要求も満たす。
- 引数つきの要素 `File "s"` は、`File "s"` の要求だけを満たす。`File "t"`（`t` が `s` と違う）と `File` の要求は満たさない。
- 開いたエフェクト行の尾（`| e`）は、今と同じく残りの要求を受ける。

### 包む関数の型

`stdlib/File.emet` の包む関数は、パスの引数を依存関数の型で要素に渡す。

```haskell
pub read :: (path :: String) -> <File path> String
pub write :: (path :: String) -> String -> <File path> Unit
```

`exists`、`remove`、`readBytes`、`writeBytes` も同じ形にする。

型検査は、`<E x>`（`x` は依存関数の引数）を持つ関数の呼び出しの要求を、次のように決める。

- 引数がリテラル `"s"` の呼び出しは、`E "s"` を要求する。
- 引数が呼び出し元の依存関数の引数 `y` の呼び出しは、`E y` を要求する。
- それ以外の引数の呼び出しと、引数が足りない参照（関数の値として渡すなど）は、引数なしの `E` を要求する。

関数の本体で、操作 `perform E.op x ...` の最初の引数が依存関数の引数 `x` であるとき、その操作はエフェクト行の `E x` で満たされる。
それ以外の操作は、今と同じく引数なしの `E` を要求する。

### ホストへの渡し方

`ExportInfo` と C ABI のエフェクトの一覧は、今と同じく文字列の列とする。
引数つきの要素は `File "data/words.tsv"` や `Http ("GET", "example.com", 443)` の形の文字列になる。
引数なしの要素は今と同じく `File` になる。
そのため、ホストへの渡し方は今と互換を保つ。

実行時の許可（`allowed_effects`）は、引数を見ずに名前で判定する。
引数つきの要素だけを持つ関数が宣言にないパスで操作を行わないことは、上の型検査の規則で決まる。
操作は、エフェクト行の `E x`（`x` は操作の最初の引数）か、引数なしの `E` でしか満たされないためである（I8）。

## 実装しないこと

- 引数を二つ以上並べる要素。複数の値はタプルで渡す。
- 真偽値の引数。型の位置の `True` と `False` は型の名前と区別できないためである。
- 型の算術（`n + 1`）を要素の引数に書くこと。
- 依存関数の引数をタプルの要素に置くこと（`Http ("GET", host)`）。
- パスの正規化。`"a/../b"` と `"b"` は別の引数として扱う。
- 実行時にパスと宣言を照合する検査。
- Golem の英小文字の名前と、`|` の無いエフェクト行の変数（`e String`）。後者は [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) が `<|e>` に置き換えた。

## 型とデータ構造

`EffectRowExpr` は変えない。
`TypeExpr` にバリアントを一つと、その中身の型を足す。
既存のバリアントは変えないので、今の構文から作る値と、その `Debug` 表現は変わらない。

```rust
pub enum TypeExpr {
    // 既存のバリアントに足す。エフェクト行の要素の引数の位置にだけ現れる。
    Lit(TypeLit),
}

pub enum TypeLit {
    Str(String),
    Char(char),
    Rat(BigRat),   // 小数点か指数を持つ数 (src/numeric.rs の BigRat)
    Symbol(String),
}
```

## 不変条件

- I1: `<E "s1", ..., E "sn" | e>` の形のエフェクト行は、書いた順の引数つきの要素の並びと尾 `e` として解析される。
- I2: 呼び出し元のエフェクト行が引数なしの `E` を含むとき、`E "s"` を要求する呼び出しは型検査を通る。
- I3: 呼び出し元のエフェクト行が `E` の要素として `E "s"` だけを含み、尾を持たないとき、`E "t"`（`t` ≠ `s`）または引数なしの `E` を要求する呼び出しは型検査で拒否される。
- I4: `read` にリテラル `"s"` を渡す呼び出しは `File "s"` を、呼び出し元の依存関数の引数 `y` を渡す呼び出しは `File y` を、それ以外の引数を渡す呼び出しと関数の値としての参照は `File` を要求する。
- I5: `ExportInfo` と C ABI のエフェクトの一覧は、引数つきの要素を `E "s"` の形の文字列で、宣言に書いた順に含む。
- I6: エフェクト行の外の型の位置の整数でないリテラル、引数を二つ以上並べた要素、リテラルでない要素を含むタプルの引数は、`E01009` になる。
- I7: 英小文字の名前にリテラルを付けた要素（`<file "a">`）は、`E01009` になる。
- I8: エフェクト行に `E x` を持つ関数の本体で、`perform E.op y ...` は、`y` が `x` のときだけ `E x` で満たされ、それ以外のときは引数なしの `E` を要求する。
- I9: 同じラベルの要素を二度書いたエフェクト行は、`E04003` になる。
- I10: 同じ名前の二つの要素のラベルは、引数の値（タプルなら値の並び）が等しいときだけ等しい。数は数値の階層で比べる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `<File "">`（空の文字列） | 引数 `""` の要素一つ | I1 |
| `<File "a", File "b" \| e>` | 二つの要素と尾 `e` | I1 |
| `<File "a">` の関数から `read "a"` | 通る | I2, I4 |
| `<File "a">` の関数から `read "b"` | 拒否 | I3, I4 |
| `<File "a">` の関数から `read p`（`p` は依存関数でない引数） | 拒否 | I3, I4 |
| `<File>` の関数から `read "a"` | 通る | I2, I4 |
| `(p :: String) -> <File p> String` の関数から `read p` | 通る | I4 |
| `<File "a">` の関数から `map read xs` | 拒否 | I3, I4 |
| `<File "a">` を持つ公開関数の `ExportInfo` | `["File \"a\""]` | I5 |
| `f :: Maybe "x"`、`<File "a" "b">`、`<File ("a", Int)>` | `E01009` | I6 |
| `<Http ("GET", "a"), Http ("GET", "b")>` | 通る（別のラベル） | I10 |
| `<Port 1, Port 1.0>` | `E04003` | I9, I10 |
| `<Tag 'a', Tag :a, Tag "a">` | 通る（別のラベル） | I1, I10 |
| `<Http ("GET", "example.com", 443)>` | 種類の混ざったタプルの要素一つ | I1 |
| `<Http ("GET", "a"), Http ("GET", "a")>` | `E04003` | I9, I10 |
| `<file "a">` | `E01009` | I7 |
| `(p :: String) -> <File p> String` の本体の `perform File.read p` | 通る | I8 |
| `(p :: String) -> <File p> String` の本体の `perform File.read "q"` | 拒否 | I8 |
| `<File "a", File "a">` | `E04003` | I9 |
| `<File "a", File "b">` | 通る（別のラベル） | I1, I9 |

## 受けいれ条件

- A1: Golem の `.emet` の実例のうち `<file "...">` を使うものを `<File "...">` に書き換えると、tett23/emet で型検査を通る。実例は、Golem のリポジトリで `rg -l '<file "' -g '*.emet'` が返すファイルとする。
- A2: 仕様書と、英語と日本語の README で、引数つきの要素の書き方と包含の規則を確かめられる。

## テスト設計

- `adr0064_i1_parse_literal_argument_rows`: 境界の表の入力を解析し、要素の並びと尾を比べる。
- `adr0064_i2_i3_row_subsumption`: 引数の有無と一致の組み合わせで、型検査の結果を比べる。
- `adr0064_i4_dependent_file_requirement`: リテラル、依存関数の引数、そのほかの引数、関数の値で `read` の要求を比べる。
- `adr0064_i5_export_effect_arguments`: `ExportInfo` と C ABI の CBOR のエフェクトの一覧を比べる。
- `adr0064_i6_literal_outside_rows`: エフェクト行の外の整数でないリテラル、引数を二つ並べた要素、リテラルでない要素のタプルの診断を比べる。
- `adr0064_i10_literal_argument_labels`: リテラルの種類、数の表記、タプルの値の組み合わせで、ラベルの等しさと `E04003` の有無を比べる。
- `adr0064_i7_lowercase_effect_rejected`: 英小文字の名前にリテラルを付けた要素の診断を確かめる。
- `adr0064_i8_perform_matches_dependent_label`: 依存関数の引数と、そのほかの引数で `perform` の検査の結果を比べる。
- `adr0064_i9_duplicate_labels`: 同じラベルと別のラベルの組み合わせで、`E04003` の有無を比べる。
- A1 は、Golem の実例を書き換えて `emet lint` にかける手順で確かめる。A2 は仕様書と README を読んで確かめる。

## トレードオフ

要素に引数を一つだけ付け、複数の値はリテラルのタプルで渡す案を選んだ。
指示者の 2026-12-14 の決定に従い、今のタプルの型を使えば、引数を並べる新しい構文を足さずに済むためである。
その代わり、タプルの引数は依存関数の引数を要素に持てない。

依存関数の型で包む関数のパスを要素に渡す案を選んだ。
実行時の照合を置かずに、宣言にないパスの操作を型検査で拒否できるためである。
その代わり、型検査に、依存関数の引数を要素に代入する仕組みと、操作の最初の引数を要素と照らす規則を足す必要がある。
計算したパスを読む関数は、引数なしの `File` を宣言する必要がある。
Golem の関数がこれで足りるかは未確認であり、足りないときは実行時の照合を別の ADR で検討する。

構文を、実装する時点の main の構文解析器に足す案を選んだ。
Golem が要る機能を、[ADR 0063](0063-parse-sources-with-peg-hs.md) の実装の進み具合と関係なく入れられるためである。
その代わり、[ADR 0063](0063-parse-sources-with-peg-hs.md) より先に実装すると、同じ構文を `syntax.rs` と文法の両方に書くことになる。

Golem の英小文字の名前に合わせない案を選んだ。
[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) の、エフェクトの名前を英大文字で始める規則を保つためである。
その代わり、Golem の `.emet` を埋め込みに移すときに書き換えが要る。

## 参考文献

- `tett23/golem ADR 0161`「Emet の関数の要求と driver のハンドラ」（`tett23/golem` `0aa78bf5d` の `docs/adr/0161-emet-requirements-and-driver-handlers.md`）
- `tett23/golem ADR 0659`「Golem の Emet を tett23/emet の埋め込みに替え、Golem のライブラリを emet のソースの prelude で渡す」
- Daan Leijen, "Koka: Programming with Row-polymorphic Effect Types", MSFP 2014.
