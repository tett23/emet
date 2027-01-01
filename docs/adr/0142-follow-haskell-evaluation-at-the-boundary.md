# ADR 0142: Haskell の値と引数を、Haskell の評価戦略のまま境界で受け渡す

Status: superseded [{"part":"境界の値の変換を遅らせる規則","by":["docs/adr/0153-keep-haskell-types-distinct.md"],"kind":"replace","note":"暗黙の変換が無くなるので要らない。評価の時点の規則は残し、全ての Haskell の型に当てはめる"},{"part":"不変条件の I6 のうち、`where` の 0 引数束縛を持つプログラムの出力","by":["docs/adr/0189-evaluate-where-bindings-when-requested-in-compiled-code.md"],"kind":"replace"}]

## 文脈

Haskell は遅延評価の言語なので、import した関数は、終わりの無いリストや、評価すると失敗するフィールドを持つ値を返せる。
Emet は正格評価の言語で、`lazy` を書いた場所だけを遅延させる（[ADR 0001](0001-language-core-syntax-and-evaluation.md)、[ADR 0134](0134-keep-explicit-lazy-thunks.md)）。
[ADR 0103](0103-import-haskell-modules-via-mimoid.md) の「実装すること」4 は、Haskell の値を Emet が消費する地点だけで評価すると定める。

今の実装では、この約束は、Haskell の関数の呼び出しを、別の Haskell の関数の引数に直接書いたときだけ成り立つ。
途中の値に名前を付けると、同じ計算が終わらなくなる。

この ADR は、Haskell で書いたコードを Haskell の評価戦略に従わせ、境界で評価を早めないことを決める。
Emet の利用者は、import に何も書き足さずに、Haskell の遅延した値を使える。
Emet で書いた式の評価は、[ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0137](0137-defer-lazy-parameters-in-mcore.md) の規則のままである。

## 調査した事項

調査は 2026-12-22 に、[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) と同じバイナリで、aarch64-apple-darwin のネイティブに対して行った。
Haskell の側は、`rep x = x : rep x`、`tk` は `take`、`consH x xs = x : xs`、`konst a _ = a`、`boom _ = error "boom"`、`mkPair n = (n, rep n)` である。
`sumList` は Emet で書いた合計の関数である。

| Emet の式 | 結果 |
| --- | --- |
| `sumList (tk 5 (rep 1))` | `5` |
| `sumList (tk 5 b)`、`where { b = rep 1 }` | 30 秒で終わらず打ち切り |
| `case mkPair 3 of { (a, _) -> a }` | 10 秒で終わらず打ち切り |
| `konst 7 (boom 0)` | `7` |
| `konst 7 b`、`where { b = boom 0 }` | `7` |
| `konst 7 (loop 0)`（Emet の `loop` は止まらない） | 30 秒で終わらず打ち切り |
| `sumList (tk 3 x)`、`where { x = consH 1 x }` | ビルドが `E09008: unbound variable 'x' in cyclic binding` で失敗 |

1 行目と 2 行目の違いは、`src/compiler/mcore.rs` の `lower_app_chain`（3936 行から 3964 行）から来る。
この関数は、Haskell の関数の引数に Haskell の関数の呼び出しが直接書かれているときだけ、内側の呼び出しをサンク（評価を後回しにした値）のまま渡す。
ほかの場合、結果は `conv_hs_to_emet`（`src/haskell_import.rs:3276`）と `ensure_list_hs_to_emet`（同 3735 行）が、先頭から最後まで一度に変換する。

Emet から Haskell へ渡す値は、`conv_emet_to_hs` と `ensure_list_emet_to_hs`（同 3806 行）が、フィールドの変換をサンクに包む。
したがって、この向きの変換は、Haskell が使った分だけ進む。

[ADR 0134](0134-keep-explicit-lazy-thunks.md) の実装（`tett23/emet` の PR 197 の `3f1b6f9`、未マージ）は、`lazy` のサンクが届きうる関数の本体で、値を要求する箇所を `Force`（サンクを評価する命令）で囲む。
この仕組みは、Emet の構築子のフィールドにサンクを置くことを許す。

## 実装すること

### Haskell から受け取る値

Haskell の関数の呼び出しを Emet が評価すると、結果を最も外側のコンストラクタまで評価する。
コンストラクタのフィールドは評価せず、サンクのまま Emet に渡す。
サンクは、Emet が値を要求したときに最も外側のコンストラクタまで評価し、結果を覚える。
その中のフィールドも、同じくサンクのままである。
この規則は、リスト、タプル、`Maybe`、`Either`、[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) が変換するデータ型に当てはまる。
結果の型が型変数か中を見ない型のときも、結果を最も外側まで評価する。
フィールドの型が型変数か中を見ない型のときは、フィールドをサンクのまま渡し、中身を変換しない。
各フィールドの変換は、フィールドの評価と同じサンクの中で行う。
引数の無い値（`primes :: [Int]` など）は、最初に要求されたときに同じ規則で評価し、結果を覚える。

Haskell の側が正格と定めたフィールド（`!Int` など）と、Haskell がすでに評価した部分は、評価済みの値として受け取る。
`ByteString` と `Text` の中身は、要求されたときに全体を変換する。

### Haskell へ渡す引数

Haskell の関数の引数は、[ADR 0137](0137-defer-lazy-parameters-in-mcore.md) の、呼び出し先が `lazy` と宣言した引数と同じに扱う。
引数の式は呼び出しの前に評価せず、Haskell がその引数を使ったときに評価する。
引数の式が Haskell の呼び出しか、Emet の式か、名前かによって、振る舞いは変わらない。
`konst 7 (loop 0)` は、`loop` が Emet の関数でも `7` になる。

エフェクトを起こしうる式は例外とし、呼び出しの前に評価する。
Haskell がいつ引数を使うかは Haskell のコードを読まないと分からず、エフェクトの順序が決まらなくなるためである。
型検査器が推論したエフェクト行が空の式だけを遅延させる。
エフェクト行に変数が残る式は、エフェクトを起こしうる式とみなす。

この規則は、呼び出す Haskell の関数の名前が変換の時点で決まる呼び出しに当てはめる。
一部の引数だけを渡す呼び出しでは、渡した引数に当てはめる。
`g = konst 7` の後の `g (loop 0)` や、Haskell が返した関数の値の呼び出しでは、呼び出し先が決まらないので、引数を呼び出しの前に最も外側まで評価する。
この線は [ADR 0137](0137-defer-lazy-parameters-in-mcore.md) と同じである。
こうした呼び出しで引数を遅延させたいときは、`g (lazy (loop 0))` と書く。

名前が指す値がまだ評価されていないときは、評価せずにそのまま渡す。
循環する束縛の名前は、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の実装が参照のたびに `Force` で囲むので、その参照ごとサンクで包む。
リテラルと、必ず終わって失敗しない小さな式は、境界の変換も失敗しないときに限り、サンクを作らず、先に評価して渡してよい。

### Haskell が Emet の関数を呼ぶとき

Emet の関数やラムダ式を Haskell に渡し、Haskell がそれを呼ぶときは、Emet の関数の規則に従う。
`lazy` と宣言していない引数は、最も外側まで評価してから本体に入る。
結果は、Haskell が要求するまで計算しない。
したがって、`foldr` に当たる Haskell の関数に Emet のラムダ式と終わりの無いリストを渡すと、ラムダ式が 2 番目の引数を使わなくても終わらない。
Haskell のモジュールが import した Emet の関数にも、同じ規則を当てはめる。

### Emet が値を要求する箇所

Haskell から来たサンクを Emet が評価するのは、[ADR 0134](0134-keep-explicit-lazy-thunks.md) が要求と定めた箇所と、同じ ADR の「正格評価の範囲を明確にする」が定める、式を最も外側まで評価する箇所だけである。

| Emet のコード | 評価する範囲 |
| --- | --- |
| `case r of { h : t -> … }` | `r` の最も外側。`h` と `t` は使うまで評価しない |
| `case r of { 0 : _ -> … }` | `r` の最も外側と、先頭の要素 |
| Emet の正格な関数の引数に `r` を渡す | `r` の最も外側 |
| Emet の構築子のフィールドに `r` を置く | `r` の最も外側 |
| 算術と比較の演算子 | 被演算子の値。リストやデータ型の `==` は、違いが見つかるまで先頭から |
| 出力、ホストへの返却 | 全体 |

PR 197 の実装は、Emet の関数の引数と構築子のフィールドの位置では、サンクを評価しない。
この ADR は、この二つの位置に、Haskell から来た値を最も外側まで評価する命令を足す。
引数やフィールドに `lazy e` と直接書いたサンクは評価しない。

`ByteString.pack` や `ByteString.concat` のような、コンパイラが後から作る補助関数は、リストのセルと要素がサンクでないことを前提にしている（PR 197 の `src/compiler/byte_text_lowering.rs:685-698`）。
Haskell から来たリストを渡すときは、呼び出しの前に、リストの全てのセルと要素を評価する。

標準ライブラリの関数のうち、リストを最後までたどるもの（`length`、`map` など）は、終わりの無いリストを渡すと終わらない。
これは [ADR 0134](0134-keep-explicit-lazy-thunks.md) と同じである。

### 例外が表に出る時点

Haskell の `error` や不完全なパターンによる失敗は、失敗する部分を Emet か Haskell が要求した時点で起きる。
要求しなければ、起きない。
失敗した後の終わり方は、`tett23/mimoid ADR 0167` が決める。

### 循環

Haskell の中だけで作られた循環（`xs = 1 : xs` など）は、そのまま受け取れる。
Emet は、要求した分だけを読む。
Haskell の中の、値を作れない循環（`let x = x in x`）は、要求した時点で `tett23/mimoid ADR 0161` の循環の報告で止まる。
Haskell のソースの名前と位置を報告に含めることは、この ADR では求めない。

Emet の束縛が Haskell の関数を通って自分に戻る循環は、[ADR 0135](0135-diagnose-non-productive-cycles.md) の静的な検査では辺を作らない。
Haskell の関数の引数は遅延するので、`x = consH 1 x` は値を作れるためである。
ただし、上の規則で呼び出しの前に評価する引数からは、辺を作る。
`x = inc x` のように値を作れないものは、実行時の循環の検出で止まる。
引数を `lazy` と見なす判定は、[ADR 0137](0137-defer-lazy-parameters-in-mcore.md) の、静的な検査と mCore への変換が共に使う一つの関数に足す。
この関数には、呼び出し先に加えて、引数の式のエフェクト行も渡す。

### Haskell へ戻る値

Haskell から受け取った値を Haskell に渡し直すとき、Emet が要求しなかった部分は、評価しないまま渡す。
渡し直した後に一つのサンクを評価する回数は、合わせて高々一回である。

往復するたびに、変換のサンクは一段ずつ重なる。
`insert` のような関数を Emet から繰り返し呼び、結果の木を渡し直すと、触れなかった部分木に段が増え続ける。
重なった段は、その部分を評価するときに一度に片付く。
段を増やしたくない利用者は、Haskell のモジュールでデータ型のコンストラクタを公開しない。
その型は中を見ない型になり、変換なしで往復する。

### 直接書いた呼び出しの扱い

`lower_app_chain` の、直接書いた Haskell の呼び出しだけをサンクのまま渡す処理は消す。
上の規則が、すべての引数に同じ振る舞いを与える。

### 前の決定との関係

この ADR は、[ADR 0103](0103-import-haskell-modules-via-mimoid.md) の「実装すること」4 を、上の規則で具体的に定める。
[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) が決めた変換のうち、値を最後まで評価して作り直す点を置き換える。
[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) が拒む型と参照の範囲は変えない。
[ADR 0135](0135-diagnose-non-productive-cycles.md) の「静的な検査」の、関数適用の引数を正格な位置とする点に、Haskell の関数の引数を除く例外を足す。
[ADR 0137](0137-defer-lazy-parameters-in-mcore.md) の「対象の呼び出し」と不変条件 I4、I5 に、Haskell の関数の引数を `lazy` と宣言した引数とみなす例外を足す。
採択するとき、それぞれのステータスに記録する。

## 実装しないこと

- Emet で書いた式の正格評価を変えること。
- 終わらない計算を検査で見つけること。
- import や型に、遅延を示す印を足すこと。
- 境界で最後まで評価するための印。最後まで評価したい利用者は、Haskell の側で `seq` などを使うか、Emet の側で値をたどる。
- 木構造の評価器と mSSA VM で Haskell の関数を動かすこと。
- Emet と Haskell の値の表現をそろえて、変換をなくすこと。整数の表現は [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)（提案中）の後は違うので、`Int` を含む型では変換がなくならない。
- 往復で重なった変換のサンクを、実行時に打ち消すこと。

## 型とデータ構造

新しいデータ型は足さない。
[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) の変換が作るフィールドを、`CycleMode::Blackhole` の `LetThunk` で包む。

`LowerCtx::keeps_lazy_thunks` は、Haskell の関数を参照するプログラムでも真にする。
`force_demanded_values_in` は、`lazy` のサンクに加えて、次の三つを、サンクを含みうる値の出どころとして扱う。

- Haskell のラッパーの結果
- Haskell に公開した Emet の関数の引数
- Haskell に渡したクロージャの引数

Haskell を import しないプログラムのコードは変わらない。

ネイティブと wasm の埋め込み API の `forbid_lazy` は、サンクを持つプログラムを `E09014` で拒む。
Haskell を import するプログラムで `forbid_lazy` を使えるかは、確かめていない。

## 不変条件

- I1: Haskell の関数の結果のうち、Emet も Haskell も要求しなかった部分は評価されない。
- I2: 呼び出す関数の名前が決まる呼び出しの引数に、式を直接書くか、式に付けた名前を書くかによって、結果、終了するかどうか、失敗するかどうかは変わらない。
- I3: 名前で呼び出した Haskell の関数が使わなかった引数の式は、エフェクトを起こしうる式を除いて評価されない。
- I4: 一つのサンクは、境界を何度越えても、高々一回評価される。
- I5: Haskell の値か Haskell の関数の引数を通る循環のうち、値を作れないものは、循環の報告で止まる。
- I6: Haskell を import しないプログラムの、ネイティブと wasm の出力は、この ADR の前とバイト単位で同じである。
- I7: Haskell が Emet の関数を呼ぶと、`lazy` と宣言していない引数は、本体の前に最も外側まで評価される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `sumList (tk 5 (rep 1))` | `5` | I1, I2 |
| `sumList (tk 5 b)`、`where { b = rep 1 }` | `5` | I1, I2 |
| Emet で書いた `take` を `rep 1` に使い、5 要素を合計する | `5` | I1 |
| `case mkPair 3 of { (a, _) -> a }` | `3` | I1 |
| `(1, error "boom")` を返す関数の結果の、1 番目だけを使う | `1` | I1 |
| 同じ結果の、2 番目も使う | 例外で停止 | I1 |
| `konst 7 (boom 0)` と `konst 7 b` | どちらも `7` | I2, I3 |
| `konst 7 (loop 0)` | `7` | I3 |
| 使わない引数にエフェクトを起こす式を渡す | エフェクトが 1 回起きる | I3 |
| `sumList (tk 3 x)`、`where { x = consH 1 x }` | `3` | I1, I3 |
| `g (loop 0)`、`where { g = konst 7 }` | 終わらない（制限時間で確かめる） | I3 の対象外 |
| `g (lazy (loop 0))`、`where { g = konst 7 }` | `7` | I1 |
| エフェクト行に変数が残る関数の中で、使わない引数にその関数の値の呼び出しを渡す | 呼び出しの前に 1 回評価 | I3 |
| 引数を使わない Emet の正格な関数に、失敗するフィールドを渡す | 例外で停止 | I1 |
| Haskell の `foldr` に Emet の `\x acc -> x` と `[1, 2, 3]` を渡す | `1` | I7 |
| 引数を使わない Emet のラムダ式を、Haskell が `error` の値で呼ぶ | 例外で停止 | I7 |
| Haskell から import した Emet の関数が、Haskell の遅延したリストを照合する | 期待した値 | I1, I7 |
| Haskell が返した `[65, 66, 67]` を `ByteString.pack` に渡し、長さを求める | `3` | I1 |
| `x = inc x` | 循環の報告で停止 | I5 |
| Haskell の `let xs = 1 : xs in xs` の先頭 3 要素を Emet で合計する | `3` | I1 |
| 一つ前の値を 2 回足す計算を、境界を越えながら 60 段重ねる | `2^60`。制限時間の中で終わる | I4 |
| `insert` を 10 万回繰り返して木を作り、最後に全体を数える | 期待した数。スタックあふれなし | I4 |
| Haskell を import しない既存の試験のプログラム | 前と同じバイト列 | I6 |

## 受けいれ条件

- A1: `tests/adr0142.rs` が I1 から I7 を、aarch64-apple-darwin のネイティブと wasm32-wasip1 で確かめる。終わらない恐れのある試験には、制限時間を付ける。
- A2: 既存の Haskell の import の試験が通る。`adr0103_i3_transparent_thunk_lazy_list_termination` は変えずに通る。
- A3: [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の peg-hs の試験の実行時間を、変更の前後で測って PR に書く。

## テスト設計

`tests/adr0142.rs` に次の試験を置く。

- `adr0142_i1_undemanded_parts_are_not_evaluated`
- `adr0142_i2_naming_a_call_does_not_change_the_result`
- `adr0142_i3_unused_haskell_arguments_are_not_evaluated`
- `adr0142_i4_thunks_are_evaluated_once_across_the_boundary`
- `adr0142_i5_non_productive_cycles_through_haskell_stop`
- `adr0142_i6_programs_without_haskell_are_unchanged`
- `adr0142_i7_haskell_calls_emet_functions_strictly`

I4 の試験は、サンクが結果を覚えなければ `2^60` 回の計算になる式を使い、制限時間の中で終わることで確かめる。

## 実装の順序

次の実装が main に入った後に始める。

- [ADR 0134](0134-keep-explicit-lazy-thunks.md)、[ADR 0135](0135-diagnose-non-productive-cycles.md)、[ADR 0137](0137-defer-lazy-parameters-in-mcore.md)、[ADR 0141](0141-convert-or-reject-haskell-boundary-types.md)
- トップレベルの束縛を一度だけ評価するための `tett23/mimoid ADR 0162`

[ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) との順序は問わない。
後から実装する側が、`Int` のフィールドの変換を、サンクの中で行うように合わせる。

## トレードオフ

Haskell の呼び出しの式は、Emet の式の中にあっても、引数の評価の時点が Emet の関数と違う。
同じ形の式 `f (loop 0)` が、`f` が Haskell の関数なら終わり、Emet の関数なら終わらない。
呼び出し先の宣言が引数の評価を決めるのは [ADR 0137](0137-defer-lazy-parameters-in-mcore.md) と同じなので、Emet の規則に新しい種類の例外は増えない。

引数を呼び出しの前に最も外側まで評価する案は、Emet の式の見た目と評価が一致する。
しかし、今 `7` を返す `konst 7 (boom 0)` が失敗するようになり、Haskell のコードの意味が呼び出し元によって変わるので、採らない。

失敗が、呼び出しの場所から離れた、値を使う場所で起きるようになる。
Haskell のプログラムと同じ性質だが、Emet の利用者には原因を追いにくい。

呼び出し先の名前が決まらない呼び出しでは、同じ Haskell の関数でも引数が先に評価される。
関数の値に引数ごとの遅延の情報を持たせれば解消するが、mimoid の値の表現を変えるので、この ADR では行わない。

変換のサンクが重なる問題は残る。
毎回最後まで変換する [ADR 0141](0141-convert-or-reject-haskell-boundary-types.md) の方法なら重ならないが、終わりの無い値を扱えず、触れない部分にも往復のたびに大きさに比例した時間がかかる。

Haskell の値を読む Emet のコードには、サンクかを調べる命令が増える。
Haskell を import しないプログラムには増えない。

## 参考文献

- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0103](0103-import-haskell-modules-via-mimoid.md)
- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [ADR 0135](0135-diagnose-non-productive-cycles.md)
- [ADR 0137](0137-defer-lazy-parameters-in-mcore.md)
- [ADR 0141](0141-convert-or-reject-haskell-boundary-types.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)（提案中）
- `tett23/mimoid ADR 0162`（`docs/adr/0162-caf-global-thunk-cells.md`）
- `tett23/mimoid ADR 0161`（`docs/adr/0161-report-cyclic-thunk-with-frontend-origin.md`）
- `tett23/mimoid ADR 0167`（提案中、`docs/adr/0167-report-uncaught-exceptions.md`）
- `tett23/emet` `4d3ab5a`: `src/compiler/mcore.rs:3936-3964`、`src/haskell_import.rs:3276,3735,3806`
- `tett23/emet` `3f1b6f9`（PR 197）: `src/compiler/mcore/lazy.rs`
