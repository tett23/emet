# ADR 0166: 試験の値をスレッドへ渡すとき、関数が捕まえた環境を共有したまま写す

Status: accepted-pending {"depends":["docs/adr/0165-share-fields-of-evaluator-values.md"]}

## 文脈

`emet test` は、`TestTree` の値を `FrozenVal` に写し、別のスレッドで元の値に戻して、試験を動かす。
この ADR では、`FrozenVal` に写すことを凍結、元の値に戻すことを復元と呼ぶ。

次の試験は、`k` が `4` なので通るはずである。

```haskell
tests :: TestTree
tests = describe (snd2 pair == 1 ? "g" : "h") [it "tuple" check]
  where {
    k :: Nat
    k = 4
    f :: Unit -> Nat
    f () = k
    pair :: ((Unit -> Nat), Nat)
    pair = (f, 1)
    check :: Unit -> <Fail> Unit
    check () = assertEqual "k" 4 (call pair ())
  }
```

今の `emet test` は、この試験を ``unbound identifier `k` `` で失敗にする。
トップレベルに同じ名前の関数 `f () = 9` があると、それを代わりに呼び、`expected 4, got 9` で失敗にする。
期待の値が `9` なら、誤った関数を呼んだまま通る。

[ADR 0082](0082-freeze-unevaluated-where-bindings-in-test-closures.md) の I1 と I4 は、復元した束縛が凍結の前と同じ値になることを求める。
この ADR は、その決まりが成り立たない形を直す。

## 調査した事項

調査は 2026-12-23 に、main の `e982aee` のソースを読み、aarch64-apple-darwin で試作を動かして行った。
文脈の二つの失敗は、[ADR 0155](0155-select-class-instances-by-type.md) までを実装した版の `emet test` で確かめた。
入力と試作のパッチは、起案した作業ツリーの `.wip/emet-0166/` にある。

### 原因

`freeze_env` は、関数が捕まえた環境の層を、関数ごとに写す。
写している途中の層に戻ると、終わらなくなるので、そこから先の層を省く（`src/eval.rs:20529`）。

文脈の例では、`check` の環境を写す途中で `pair` の値を写し、その中の `f` が同じ環境を捕まえている。
`f` の層は省かれ、`captured_layers` が空になる。
復元は、層が空の関数を、トップレベルの関数の参照として扱う（`src/eval.rs:20700`）。
モジュールに同じ名前の関数があればそれを使い、無ければ、環境の無い関数を作る。

### 起きる条件

次の二つがそろうと起きる。

- 局所の `where` の束縛が、同じ `where` の関数を値の中に持つ。
- その束縛を、凍結の前に評価している。評価していない束縛は、式のまま写されるので、正しく復元される。

凍結を使うのは、試験の木、試験の関数、性質の試験の引数と結果、それらの前後に動かす処理である。
ライブラリーの利用者が、公開の関数 `eval_module_binding_frozen` と `invoke_frozen_callable` を使うときも通る。
`emet build` の実行ファイル、`emet repl`、doctest の評価は、凍結を使わない。
試験でない普通のプログラムを `emet` のコマンドで動かすときに、この誤りが起きる形は見つからなかった。

### 同じ環境を捕まえた二つの関数

今の凍結は、同じ環境を捕まえた二つの関数に、別々の層を作る。
復元した後は、評価していない束縛を、関数ごとに一度ずつ評価する。
[ADR 0082](0082-freeze-unevaluated-where-bindings-in-test-closures.md) の I3 は、一つの復元の中で高々一度だけ評価すると決めている。
`Trace.trace "k"` を行う `k` を、二つの関数から使う試験では、今の main は `k` を 2 回評価した。

### `lazy` の値

[ADR 0134](0134-keep-explicit-lazy-thunks.md) の `lazy` で作った値を、今の凍結は、評価済みなら中の値に、未評価なら `Unit` に写す。
リストの未評価の尾は、そこでリストを終わりにする。

評価済みの `lazy` の値は、自分に戻ることがある。
`where` の束縛 `ones = S 1 (lazy ones)` を捕まえた関数を凍結すると、今の main はスタックを使い切って異常終了した。
次の `pair` では、`mk` の引数の層が、`lazy` の値を通って自分に戻る。

```haskell
mk :: ((Unit -> Nat), Nat) -> ((Unit -> Nat), Nat)
mk p = (\() -> snd2 p, 4)
-- where の束縛
pair = mk (lazy pair)
```

未評価の `lazy` の値を引数に捕まえた関数は、今の main では `Unit` を受け取る。
`later (lazy (two 2))` を本体とする試験は、`values are not comparable` で失敗した。

### 循環した環境の寿命

評価器は、束縛の値が自分の環境を捕まえると、`Rc` の循環を作り、その環境を解放しない。
[ADR 0049](0049-break-local-where-reference-cycles.md) は、この循環の回収を保証しないと決めている。
`pair` の形の関数を 8 回、凍結を通さずに評価すると、8 個の環境が全て残った。

復元した環境も、同じ理由で残る。
5000 要素のリストを捕まえた循環を、復元の後に初めて評価する性質の試験を 1000 回動かすと、今の main の最大のメモリーは 978 MB になった。
循環が無い同じ形の試験は、試作で 208 MB だった。
この 208 MB は、試験を 1 回だけ動かしたときと同じである。

### 試作

[ADR 0165](0165-share-fields-of-evaluator-values.md) の試作の上に、「実装すること」を入れた。
ただし、`Map` などの入れ物の中の `lazy` の値をセルにすることは、下の「入れ物の中の、自分に戻る値」で別に確かめた。
次の表は、`emet test` を、最適化しないビルドで動かした結果である。

| 確かめたこと | 今の main | 試作 |
| --- | --- | --- |
| 文脈の例 | `unbound identifier` | 通る |
| 文脈の例に、同じ名前のトップレベルの関数を足す | 別の関数を呼ぶ | 通る |
| `pair = mk (lazy pair)` を、試験から使う | 通る | 通る |
| `ones = S 1 (lazy ones)` を、試験から使う | 異常終了 | 通る |
| 未評価の `lazy` の値を引数に捕まえた試験 | 失敗 | 失敗（「実装しないこと」） |
| 復元の後に評価した循環を持つ、性質の試験 1000 回の最大のメモリー | 978 MB | 209 MB |
| 循環した環境を返す `mapGen` の、1000 回の最大のメモリー | 979 MB | 966 MB |

`mapGen` の計測に残るメモリーは、評価器が動いている間に作った循環である。
凍結した形も循環させた前の試作では、同じ計測が 1690 MB になった。

`eval::` の単体の試験は、34 件が全て通った。
この中に、[ADR 0049](0049-break-local-where-reference-cycles.md) の漏れの試験 `adr0049_a1_release_local_frames` と、「テスト設計」の試験を含む。ただし、`adr0166_a1_emet_test` と、入れ物、可変の配列、`lazy` の値を通る循環の片づけの試験は含まない。
二つの関数から使う `k` の評価は 1 回になり、誤りで止まった場合と、可変の参照を通る循環でも、復元した環境は残らなかった。
ステップ数を比べる試験の一つの値は、[ADR 0165](0165-share-fields-of-evaluator-values.md) が決めた数え方に合わせて、61 から 63 に直した。
`FrozenVal` の形を見る試験は、新しい形に合わせて直した。
ほかの試験は動かしていない。

### 入れ物の中の、自分に戻る値

試験の木、試験の結果、生成器の結果は、凍結の前に最後まで評価される。
タプル、データ、リストだけを通って自分に戻る値は、この評価がステップを数えるので、凍結に届く前に上限で止まる（コードを読んだ判断）。

しかし、この評価は `Map` などの入れ物の中へ降りない。
そのため、`Map.singleton 1 ones` を返す `mapGen` は、`ones` の `lazy` の値を先に評価しておくと、凍結でスタックを使い切った。
今の main と、`lazy` の値を関数の先だけでセルにした試作の、どちらも異常終了した。
入れ物の中でもセルにする版では、この試験は通り、`eval::` の単体の試験も全て通った。
可変の配列を通る循環と、`pair = mk (lazy pair)` の循環でも、復元した環境は残らなかった。
この版は、この ADR の精読のときに作ったもので、試作のパッチには入っていない。

### クラスの証拠

評価器は、制約のある関数を呼ぶとき、型変数に入る型（証拠）を環境の層に置く。
今の凍結は、この層を写さない。
`Tag a =>` の関数の中のクロージャで、引数の無いクラスのメソッド `blank :: a` を使う試験は、今の main でも試作でも `could not resolve instance for class method` で失敗した。
値の名前でインスタンスを選べる `tag x` は、どちらでも通った。

## 実装すること

### 環境とセルを、一つの表に凍結する

1. 一回の凍結は、環境の層とセルを並べた表（`FrozenArena`）を一つ作る。セルは、評価済みの `lazy` の値、可変の参照、可変の配列である。
2. 関数が捕まえた環境と、セルは、表の番号（`FrozenRef`）で持つ。層の外側の層も、番号で持つ。
3. 層とセルを、元のアドレスで覚え、二度目からは同じ番号を使う。元の値は、凍結が終わるまで保持する。
4. 番号を先に決め、中身は後で作る。値の中の関数が同じ環境を捕まえていても、決めた番号を使えるので、層を省かない。
5. 表の外の値は、表を `Arc` で持つ。表の中の値は、番号だけを持ち、表を持たない。表が自分を持たないので、`Arc` の循環はできず、外の値が無くなれば表も解放される。
6. [ADR 0165](0165-share-fields-of-evaluator-values.md) の、変換した並びを覚える仕組みは、表の外と中で分ける。同じ並びを共有すると、表が自分を持つからである。
7. 評価の証拠の層（`EnvNode::Evidence`）と、プログラム全体の層は、今と同じく写さない。

評価済みの `lazy` の値をセルにするのは、次のどれかを通って届く値だけである。

- 関数の引数か、環境
- 可変の参照か、可変の配列
- `Map`、`Set`、`IntMap`、`Seq`、配列

それより外の値は、今と同じく、中の値に写す。
試験の木と生成器を読む処理が、タプル、データ、リストの形を直接調べるからである。
同じ所を通って届くリストの、評価済みの `lazy` の尾も、セルにする。

モジュールの `where` の層は、今と同じく、モジュールの関数を写さない。
復元した関数は、モジュールの名前の環境から、それらの関数を引く。
使わなくなる `FrozenVal::SelfWhereRef` は消す。

### 環境とセルを、一度だけ復元する

1. 一回の復元の間、表と番号で覚え、一つの層から一つの環境だけを作る。セルも同じにする。
2. 局所の `where` の評価済みの束縛と、表のセルは、仮の値を入れて作り、環境を作った後で値を入れる。
3. モジュールの `where` の層も、同じく後で値を入れる。
4. 関数の引数の層は、値を先に復元してから作る。この層の値が同じ層に戻る道は、必ず 2 と 3 のセルか層を通るので、復元は終わる。
5. 復元で作ったセルと層は、作った時に片づけの一覧に入れる。復元の途中で panic しても、それまでに作ったものを片づけるためである。

### 復元した環境を片づける

試験の関数を一つ動かし終え、結果を凍結したら、復元で作った次のものを空にする。

- 局所の `where` の束縛のセル。復元したときに未評価だったものも含む。
- 評価済みの `lazy` の値のセル
- モジュールの `where` の層
- 可変の参照と、可変の配列

空にする処理は、復元した値を持つ型の `Drop` に書く。
評価が誤りで止まったときと、panic したときにも、動くようにするためである。
空にしないと、循環した環境が、性質の試験の一回ごとに残る。
結果は凍結した後なので、空にしても変わらない。
復元した値は、試験の関数の外へ渡さない。トップレベルの値を一度だけ評価して覚える表も、試験の関数を一つ動かすたびに作り直すので、空にした値を後の試験が読むことはない。

### 層を省いた並びを覚えない決まりを外す

[ADR 0165](0165-share-fields-of-evaluator-values.md) は、層を省いた並びを覚えないと決めている。
この ADR の後は、層を省かないので、変換の結果は、変換を始めた場所で変わらない。
この決まりと、層を省いた回数の数えは要らなくなるので、外す。
環境を捕まえた関数を葉に持つ値も、共有を保ったまま写せる。

### ほかの ADR との順

[ADR 0165](0165-share-fields-of-evaluator-values.md) の後に実装する。
次の ADR とは、どちらを先に実装してもよい。

- [ADR 0147](0147-compare-structured-values-natively.md): 比較の残りの組を継続に置く。継続は凍結しないので、凍結の形に関わらない。
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md) と [ADR 0156](0156-use-standard-class-instances-everywhere.md): 証拠を使う呼び出しを増やす。凍結が証拠を写さないことは変わらないので、上の `blank` と同じ失敗が増えうる（推測）。証拠を写すかどうかは、それらの実装で、制約のある関数の中のクロージャを試験に渡して確かめて決める。

### 前の決定との関係

採択するときは、次の変更を、前の ADR のステータスに記録する。

| ADR | 変える部分 | 種類 |
| --- | --- | --- |
| [ADR 0165](0165-share-fields-of-evaluator-values.md) | 「要素を共有する」の 5 のうち、層を省いた並びを覚えない決まり。「実装しないこと」のうち、`unbound identifier` の誤りを直さない項目と、層を省いた並びの共有を保たない項目 | 置換 |
| [ADR 0082](0082-freeze-unevaluated-where-bindings-in-test-closures.md) | 「型とデータ構造」の `captured_layers`。「実装しないこと」のうち、モジュールの `where` の層の凍結を変えない点 | 置換 |
| [ADR 0049](0049-break-local-where-reference-cycles.md) | 「実装しないこと」の、循環の回収を保証しない点。復元で作った環境だけは片づける | 補足 |

### 仕様書

[仕様](../specifications.md)の「直接評価器の局所 `where` フレーム」の項目に、環境を共有して写すことと、動かした後に片づけることを書く。

## 実装しないこと

- 評価器が動いている間に作る、循環した環境の回収。性質の試験で、生成器の関数が循環した環境を作ると、一回ごとに残る。量は今と変わらない。
- 未評価の `lazy` の値を写すこと。今と同じく、値は `Unit` になり、リストの尾はそこで終わる。写すには、元の式が要る。評価器は変換した後の式だけを持ち、遅延する引数を取る関数の引数にも同じ形を使うので、全ての呼び出しの引数に元の式を残すことになる。
- 関数が捕まえた、クラスの証拠を写すこと。今も写していないので、証拠が無いと選べないメソッドを試験のクロージャで使うと、今と同じく失敗する。
- リストや `Map` などの共有を保つこと。[ADR 0165](0165-share-fields-of-evaluator-values.md) と同じく、対象にしない。
- 評価の途中の束縛と、継続の凍結。今と同じく `Unit` にする。

## 型とデータ構造

```rust
/// 一回の凍結の、層とセルの表。凍結の終わりに一度だけ中身を入れる。
struct FrozenArena(OnceLock<FrozenSlots>);

struct FrozenSlots {
    frames: Vec<FrozenFrame>,
    cells: Vec<FrozenCell>,
}

struct FrozenFrame {
    /// 層の外で使う名前を持つモジュール。
    module: Option<String>,
    layer: FrozenLayer,
    /// 外側の層の番号。
    parent: Option<usize>,
}

enum FrozenCell {
    Lazy(FrozenVal),
    Ref(FrozenVal),
    Array { lo: FrozenVal, hi: FrozenVal, elems: Vec<FrozenVal> },
}

/// 表の層かセルを指す。表の中の値では、`arena` は `None` である。
pub struct FrozenRef {
    arena: Option<Arc<FrozenArena>>,
    index: usize,
}

pub enum FrozenLayer {
    Bindings(BTreeMap<String, FrozenVal>),
    /// モジュールの `where` の層。関数は含まない。
    Module(BTreeMap<String, FrozenVal>),
    Local(Vec<(String, FrozenLocal)>),
}

/// `lazy` の尾を持つリストの部分。
pub enum FrozenPiece {
    Item(FrozenVal),
    Tail(FrozenRef),
}

// FrozenVal の変更
//     PartialFn の captured_layers を、env: Option<FrozenRef> に変える。
//     MutRefVal と MutArrayVal を消し、Cell(FrozenRef) を足す。
//     LazyList(Vec<FrozenPiece>) を足す。
```

`FrozenRef` の `Debug` は、番号だけを示す。
自分に戻る環境の中身を示すと、終わらないからである。

## 不変条件

- `I1`: 凍結と復元の後に、捕まえた束縛を引くか、その中の関数を呼ぶと、凍結しない評価と同じ値になる。「実装しないこと」に書いた、未評価の `lazy` の値、クラスの証拠、評価の途中の束縛、継続は除く。
- `I2`: 一つの `FrozenVal` の復元の中で、同じ環境を捕まえた関数は、復元した後も同じ環境を捕まえる。
- `I3`: 凍結と復元は、値が、関数、可変の参照、可変の配列、`Map` などの入れ物のどれかを通って自分に戻る場合も終わる。
- `I4`: 試験の関数を一つ動かし終えた後に、復元のために作った環境は残らない。評価の途中に新しく作った環境は、これに含まない。
- `I5`: 凍結した値を破棄すると、その表も解放される。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 環境を捕まえない関数 | 今と同じ | I1 |
| 文脈の例 | 通る | I1, I3 |
| 文脈の例に、トップレベルの `f () = 9` を足す | 通る | I1 |
| `pair` を、`where` の中の関数と、外のトップレベルの関数から使う | どちらも通る | I1 |
| `Trace` を行う評価していない束縛を、一つの試験が二つの関数から使う | 一度だけ記録する | I2 |
| 同じ束縛を、二つの試験が使う | 試験ごとに一度ずつ記録する | I2 |
| 可変の参照に、その参照を捕まえた関数を入れる | 終わり、同じ値になる | I1, I3 |
| `pair = mk (lazy pair)` の `pair` を、試験から使う | 通る | I1, I3 |
| 評価済みの `ones = S 1 (lazy ones)` を入れた `Map` を、`mapGen` で返す | 通る | I3 |
| `ones = S 1 (lazy ones)` と、`xs = 1 : lazy (3 : lazy xs)` を、試験から使う | 通る | I1, I3 |
| 循環した束縛を、凍結の前に評価した関数を 4 回動かす | 復元した環境は残らない | I4 |
| 循環した束縛を、復元の後に初めて評価する関数を 4 回動かす | 復元した環境は残らない | I4 |
| 上の二つの関数が、誤りで止まる | 復元した環境は残らない | I4 |
| `pair = mk (lazy pair)` を使う関数を 4 回動かす | 復元した環境は残らない | I4 |
| 可変の参照か可変の配列に、それを捕まえた関数を入れて復元し、片づける | 復元した環境は残らない | I4 |
| 循環した環境を持つ凍結した値を破棄する | 表が解放される | I5 |

## 受けいれ条件

- `A1`: 文脈の二つの例が、`emet test` で通る。
- `A2`: 今ある試験が全て通る。`FrozenVal` の形を見る試験は、新しい形に合わせて直してよい。
- `A3`: [ADR 0049](0049-break-local-where-reference-cycles.md) の漏れの試験と、[ADR 0082](0082-freeze-unevaluated-where-bindings-in-test-closures.md) の試験は、[ADR 0165](0165-share-fields-of-evaluator-values.md) を実装した後の期待の値を変えずに通る。
- `A4`: 循環した束縛を復元の後に初めて評価し、5000 要素のリストを捕まえる性質の試験を 1000 回動かす。最大のメモリーが、1 回動かすときより 64 MB を超えて増えない。
- `A5`: 5000 要素のリストを捕まえた循環した環境を返す `mapGen` を 1000 回使う。最大のメモリーが、変更前の 1.1 倍以下である。

## テスト設計

`src/eval/where_lifetime_tests.rs` に置く。
凍結した試験を別のスレッドで動かす `run_frozen_tests` と、環境を弱い参照で数える仕組みが、そこにあるからである。

- `adr0166_i1_function_called_inside_its_scope`
- `adr0166_i1_top_level_function_of_the_same_name`
- `adr0166_i2_two_functions_share_a_restored_frame`
- `adr0166_i1_i3_evaluated_lazy_values`: 引数、データ、リストの三つの形を調べる。
- `adr0166_i3_evaluated_lazy_value_in_a_map`
- `adr0166_i3_i4_mutable_cells_to_their_own_scope`: 可変の参照と可変の配列を調べる。
- `adr0166_i4_cycles_are_released`: 凍結の前に評価する場合と、復元の後に評価する場合を、それぞれ誤りで止まる場合も含めて調べる。`lazy` の値を通る循環も調べる。表の解放（`I5`）も調べる。
- `adr0166_a1_emet_test`: `tests/adr0166.rs` に置き、`emet test` で文脈の例を動かす。

`A4` と `A5` は、実装のときに手元で測り、`docs/benchmarks/` に記録する。

## トレードオフ

### 省いた所に印を付け、復元で埋める

層を省いた所に、どの層へ戻るかの番号を残し、復元で、作っている途中の環境につなぐ案がある。
凍結した形が木のままで、表が要らない利点がある。

しかし、番号の指す層は、その層を復元している間にしか無い。
同じ `pair` を外からも使うと、外では番号をつなぐ相手が無い。
このため、[ADR 0165](0165-share-fields-of-evaluator-values.md) の、層を省いた並びを覚えない決まりが残る。
同じ環境を捕まえた二つの関数が、別々の環境になることも直らない。
環境を共有する形は、三つとも一つの仕組みで直すので、こちらを選ぶ。

### 層を `Arc` で直接つなぐ

表を作らず、層を `Arc` でつなぐ案がある。
型は小さくなるが、循環した環境を凍結すると `Arc` の循環ができ、プロセスが終わるまで解放されない。
試験の木は一度だけ凍結するが、`mapGen` と `bindGen` の結果は、性質の試験の標本ごとに凍結する。
上の計測の 1690 MB は、この案の試作の値である。
このため、番号で指す表を選ぶ。

### 公開の型が変わる

`FrozenVal` は公開の型なので、`captured_layers`、`MutRefVal`、`MutArrayVal`、`SelfWhereRef` を使うプログラムと、全ての種類を並べて場合分けするプログラムは直す必要がある。
`FrozenRef` の中身は公開しないので、環境の層と、可変の参照と配列の中身は、評価器の外から読むことも作ることもできなくなる。
`eval_module_binding_frozen`、`invoke_frozen_callable`、`show_frozen_val` の引数と結果の型は変わらない。
このリポジトリで、評価器の外からこれらを読む所は、単体の試験のほかに無い。

## 参考文献

- [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)
- [ADR 0049](0049-break-local-where-reference-cycles.md)
- [ADR 0082](0082-freeze-unevaluated-where-bindings-in-test-closures.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [ADR 0144](0144-lower-int-and-nat-to-exact-integers.md)
- [ADR 0147](0147-compare-structured-values-natively.md)
- [ADR 0156](0156-use-standard-class-instances-everywhere.md)
- [ADR 0165](0165-share-fields-of-evaluator-values.md)
