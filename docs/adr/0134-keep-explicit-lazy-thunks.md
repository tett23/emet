# ADR 0134: 明示した `lazy` のサンクを、置いた場所で保ち、全バックエンドの結果をそろえる

Status: superseded [{"part":"不変条件の I1 のうち、フィールドか引数に書いた `where` の 0 引数束縛の評価の時点","by":["docs/adr/0188-evaluate-where-bindings-in-fields-and-arguments.md"],"kind":"replace"}]

## 文脈

Emet は関数引数、演算子の被演算子、構築子のフィールドを正格に評価し、`where` の 0 引数束縛と `lazy` を付けた対象だけを call-by-need で評価する（[ADR 0001](0001-language-core-syntax-and-evaluation.md) I2）。
[仕様](../specifications.md)の「評価モデル、実行段階移行、および形式検証」の節は、`lazy` を付けた引数、束縛、式を初回必要時に一度だけ評価すると定め、評価中の自己循環を `E04102` とする。
この ADR は、その既定を変えない。プログラマーが書いた評価戦略のとおりに評価できることを優先し、`lazy` を書いた場所だけを遅延させる。

しかし、今の実装は明示した `lazy` を仕様どおりに扱っていない。
木構造の評価器は `xs = 1 : lazy xs` のリストの尾のサンクを `:` の評価の前に評価し、`E04102` で止まる。
コンパイルした `lazy e` は作った直後に評価され、`k 7 (lazy (boom 0))` はネイティブで止まらない。
一方、mimoid の AOT は `where` の自己参照を循環リストとして扱うため、同じソースがバックエンドごとに違う結果になる。
トップレベルの 0 引数束縛の評価方法は、どの文書にも書かれていない。

この ADR は、`lazy e` のサンクを置いた場所で保つことと、トップレベルの 0 引数束縛を CAF にすることを決める。
木構造の評価器、組み込みの mSSA VM、mimoid によるネイティブ、wasm の四つを、この意味にそろえる。

## 調査した事項

調査は 2026-12-21 に、emet の main `36e0147` のリリースビルド、peg-hs `758ba17`、mimoid `d05d60e8` で行った。
木構造の評価器は `emet test` で動かし、標準ライブラリの `take 3` で結果を確かめた。
ネイティブ（aarch64-apple-darwin、mimoid AOT）と wasm32-wasip1（wasmtime 50）では、要素を `1` の代わりに `2` とし、自作の `tk`（take）と `sm`（sum）で `sm (tk 3 xs)` を出力させた。期待する値は 6 である。

| ソース | 木構造の評価器 | ネイティブ | wasm |
| --- | --- | --- | --- |
| `where { xs = 1 : xs }` | `E04102` "cyclic evaluation detected in `where` or `lazy` thunk" | 6（正しい） | 6（正しい） |
| `where { lazy xs = 1 : xs }` | `E04102` | 6 | 6 |
| `where { xs = 1 : lazy xs }` | `E04102` | 6 | 6 |
| トップレベル `xs = 1 : xs` | "non-tail call depth limit exceeded" | 停止しない（10 秒で終了、rc 142） | トラップ（"failed to invoke command default"） |
| トップレベル `xs = 1 : lazy xs` | テストの時間切れ 15000 ms | 停止しない（15 秒で終了、rc 142。標準の `sum` と `take` で確かめた） | トラップ（同上） |
| 対照 `res = [1,1,1,1]`（ネイティブと wasm は `sm (tk 3 [2,3,4,5])`） | 成功 | 9（正しい） | 9（正しい） |
| `k a b = a; boom n = boom (n + 1); main = k 7 (lazy (boom 0))` | 7 | 停止しない（10 秒で終了） | 未確認 |

木構造の評価器でリストに循環を作れない理由は、値の表現にある。
`src/eval.rs:545` の `ListCellInner::Cons(RuntimeVal, Rc<ListCell>)` は、尾にサンクも自分への逆参照も置けない。
`src/eval.rs:7024-7029` の `Frame::BinOpRhs` はサンクの右辺を `eval_binop` の前に評価し、`src/eval.rs:18242-18244` の `BinOp::Cons` は右辺に `RuntimeVal::List` を要求する。
トップレベルの 0 引数関数は、`src/eval.rs:5333-5336` の `resolve_global_by_name` が参照のたびに呼び直し、メモ化も循環の検出もしない。

mcore への変換は、次の四点で木構造の評価器と異なる形を作る。

- `src/compiler/mcore.rs:3093-3099` は、トップレベルの 0 引数束縛を参照ごとに `CoreExpr::App { args: [] }` にする（CAF にしない）。
- `src/compiler/mcore.rs:2201-2224` は、`where` の 0 引数束縛を `CycleMode::StrictCycleError` の `LetThunk` にし、前方参照か相互参照を持つ二つ以上のサンクだけを `LetRec` にする。
- `src/compiler/mcore.rs:3302-3309` は、`Expr::Lazy(inner)` を `LetThunk { body: Force(Var t) }` にするため、作った直後に評価する。
- 束縛の `is_lazy`（`src/syntax.rs:341`）は、`src/compiler/` の下で一度も読まれない（`rg` で 0 件）。

組み込みの mSSA VM は循環を表せない。
`src/compiler/mssa.rs:1425-1439` の force は `Busy` と `Uninit` のどちらでも `E04102` を返す。
`src/compiler/mssa.rs:1723-1726` の `Prim` は全引数を評価し、`src/compiler/mssa.rs:2253-2259` の `Cons` は `Vec`（`VmVal::List`）を伸ばすだけで、サンクの尾を持たない。
`src/compiler/mssa.rs:376-379` は `LetRec` を `E09009` で拒む。

mimoid AOT が `where` の自己参照に成功する理由は、mimoid の変換にある。
mimoid `d05d60e` の `crates/mimoid-ir/src/mssa/lower.rs:2610-2674` と `2866-2873` の `try_lower_cyclic_thunk` は、`LetThunk` の値が自分の名前を含み、かつ `MakeCon` か `Closure` であるとき、セルを先に確保して名前を束縛し、`StoreField` でフィールドを埋める。
それ以外の `StrictCycleError` は、変換時のエラー "unbound variable '{name}' in cyclic binding" になる。

既存の試験は整数の循環だけを確かめている。
該当するのは `tests/adr0006.rs:167-170` の `x = x + 1`、`tests/adr0081.rs:122-133`、`tests/adr0041.rs:435-449`、`src/eval/where_lifetime_tests.rs:160-174` であり、自己参照するデータの束縛の試験はない。
なお、[ADR 0001](0001-language-core-syntax-and-evaluation.md) は全ての式を暗黙に遅延評価する Haskell 流の方式を退けている。

調査の途中で、ネイティブと wasm の標準ライブラリの `take`、`drop`、`sum` が有限のリストでも誤った値を返すことも観測した。
`length (take 3 [2,2,2,2])` は空か 0 を出力し、`sum [1,2,4]` は 0 を出力した。

## 実装すること

### `lazy e` のサンクを保つ

`lazy e` の式は、call-by-need のサンクを値とする。
サンクは、置いた場所でサンクのまま保つ。
置く場所は、構築子のフィールド（`1 : lazy xs`、データ構築子、タプル、レコード、リストリテラルの要素）、関数引数、名前への束縛である。
サンクは一度だけ評価してメモ化し、評価中（`Busy`）の再要求は `E04102` とする（[ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) の手順に従う）。

サンクは、値が要求されたときに評価する。
要求とは、そのサンクへのパターン照合、演算子の被演算子、`case` の対象、出力、ホストへの返却、等値の比較である。

### 正格評価の範囲を明確にする

正格評価は、式をその最も外側の値まで評価することと明確にする。
式自身がサンクに評価されるときは、そのサンクも評価する。
しかし、すでに `lazy` のサンクを持つフィールドの中までは評価しない。
この明確化は、`lazy` の尾を持つリストを関数に渡したときに、尾を評価させないために要る。
正格評価を緩めるものではなく、`lazy` をどこにも書かないプログラムの振る舞いは今と同じである。

### 束縛に付けた `lazy` とフィールドの `lazy` の違い

束縛に付けた `lazy`（`lazy xs = 1 : xs`）は、束縛そのものの評価だけを遅らせる。
右辺の `:` の尾の `xs` は正格に評価されるため、この束縛は `E04102` のままである。
`lazy` の無い `xs = 1 : xs` も `E04102` のままであり、[ADR 0135](0135-diagnose-non-productive-cycles.md) がコンパイル時に `lazy` を足す提案とともに指摘する予定である。

### 生産的でない循環

構築子を一つも作らないうちに自分を再び要求する束縛は、全てのバックエンドで実行時の `E04102` とする。
例は `xs = lazy xs`、`xs = 1 : xs`、`lazy xs = 1 : xs`、`x = x + 1` である。
これらは、サンクの評価中に同じサンクを要求するため、`Busy` の検出で止まる。

### ストリームの書き方

標準ライブラリの `zipWith` は結果を正格に作るため、`fibs = 0 : 1 : lazy (zipWith (+) fibs (tail fibs))` は生産的にならない。
利用者は、再帰するフィールドに `lazy` を書いた関数で生産的なストリームを作る。
例は `nats n = n : lazy (nats (n + 1))` と `zipWithL f (x : xs) (y : ys) = f x y : lazy (zipWithL f xs ys)` である。

### トップレベルの 0 引数束縛

トップレベルの 0 引数束縛は、プログラムの実行ごとに一度だけ評価してメモ化する CAF にする。
評価中の再要求は、`where` のサンクと同じく `E04102` とする。
木構造の評価器の `resolve_global_by_name` と、mcore で参照ごとに `CoreExpr::App { args: [] }` を出す変換の両方を変える。

### 各バックエンド

四つのバックエンドは同じ意味を実装し、拒否の診断は足さない。

- 木構造の評価器: リストのセルの尾と構築子のフィールドがサンクを持てるようにする（`src/eval.rs:545`）。`Frame::BinOpRhs`（`src/eval.rs:7024-7029`）は、`:` の右辺が `lazy` で作ったサンクのときは評価しない。`Drop` は再帰しない形を保つ。
- mcore への変換: `Expr::Lazy` を `LetThunk { body: Force(Var t) }` にする変換（`src/compiler/mcore.rs:3302-3309`）をやめ、サンクの変数をそのまま値として出す。
- mSSA VM: `VmVal::List` の `Vec` の表現を、尾にサンクを持てる cons セル（または同等の表現）に変える。
- mimoid: 構築子のフィールドにサンクを保ち、要求時に評価する必要がある。mimoid の内部がこれを満たすかは確かめていない（推測。mimoid 側の ADR が要る見込み）。

## 実装しないこと

[ADR 0001](0001-language-core-syntax-and-evaluation.md) の正格評価の既定は変えない。暗黙に遅延する構築子のフィールドは入れない。
標準ライブラリのリスト関数を `lazy` に対応させて生産的にすることは、別の ADR で扱いうる。
`lazy e` のエフェクト行は既存の型付けに従い、この ADR では決めない。仕様の評価モデルの節には、`lazy` と効果の関係の記述が見当たらなかった。
生産的なストリームを生産的でない形で使う場合（無限リストの `length` など）は検出しない。
ネイティブと wasm の標準ライブラリの `take`、`drop`、`sum` の誤りは、別の ADR で扱う。
深いサンクの連鎖の評価の仕組みは、別に起案中の emet [ADR 0133](0133-mimoid-thunk-yield-strictlen-sync.md) と mimoid [ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) に任せる。

## 型とデータ構造

木構造の評価器の表現は、例えば次の形を想定する（推測であり、実装時に最小の変更を選ぶ）。

```text
ListCellInner = Nil | Cons(RuntimeVal, ListTail)
ListTail      = Cell(Rc<ListCell>) | Lazy(Rc<ThunkCell>)
ThunkCell     = Pending(expr, env) | Busy | Done(RuntimeVal)
```

mSSA VM の値は、例えば `VmVal::Cons(VmVal, VmVal)` と `VmVal::Nil` に分け、尾にサンクを置けるようにする（推測）。

## 不変条件

- I1: `lazy` を含まないプログラムのうち、変更前の木構造の評価器が値か診断を返して終わるものは、変更後の四つのバックエンドで同じ値か同じ診断のコードを返す。
- I2: 要求されなかった `lazy` のサンクは評価されない。
- I3: 一つの `lazy` のサンクは、一つの実行で高々一回評価される。
- I4: `lazy` のフィールドで書いた生産的なストリームに対し、四つのバックエンドの `take n` は同じ先頭 n 要素を返す。
- I5: 生産的でない循環は、四つのバックエンドで `E04102` になり、停止しないことも深さの上限に達することもない。
- I6: トップレベルの 0 引数束縛の右辺は、一つの実行で高々一回評価される。
- I7: `lazy` の尾を持つリストを関数に渡しても、関数が尾を要求しない限り尾は評価されない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `where { xs = 1 : lazy xs }` で `take 3 xs` | `[1,1,1]` | I3, I4 |
| トップレベル `xs = 1 : lazy xs` で `take 3 xs` | `[1,1,1]` | I4, I6 |
| `xs = 1 : lazy ys; ys = 2 : lazy xs` で `take 4 xs` | `[1,2,1,2]` | I3, I4 |
| `take 3 (nats 0)` | `[0,1,2]` | I2, I4 |
| `fibs = 0 : 1 : lazy (zipWithL (+) fibs (tail fibs))` で `take 10 fibs` | `[0,1,1,2,3,5,8,13,21,34]` | I3, I4 |
| `head (1 : lazy (boom 0))` | 1 | I2 |
| `xs = lazy xs` | `E04102` | I5 |
| `xs = 1 : xs` | `E04102` | I1, I5 |
| `lazy xs = 1 : xs` | `E04102` | I5 |
| `x = x + 1` | `E04102` | I1, I5 |
| トップレベルの 0 引数束縛を二回参照 | 評価は一回（内部の計数で確かめる） | I6 |
| `k 7 (lazy (boom 0))` | 7 | I2 |
| `f (1 : lazy (boom 0))`、`f (x : _) = x` | 1 | I7 |
| 既存の整数の循環の試験 | 変更なしに通る | I1, I5 |

## 受けいれ条件

- A1: 境界の表の全ての入力について、木構造の評価器、mSSA VM、ネイティブ、wasm の結果か診断のコードを並べる差分試験があり、全てが一致する。
- A2: 調査の表のうち `lazy` を尾に書いた行と `k 7 (lazy (boom 0))` が、四つのバックエンドで 10 秒以内に期待の値を返す。
- A3: 既存の整数の循環の試験（`tests/adr0006.rs`、`tests/adr0081.rs`、`tests/adr0041.rs`、`src/eval/where_lifetime_tests.rs`）が変更なしに通る。
- A4: [仕様](../specifications.md)の評価モデルの節と `README.md`、`README.ja.md` に、`lazy` のサンクを置いた場所で保つこと、正格評価の範囲、束縛の `lazy` とフィールドの `lazy` の違い、トップレベルの CAF を書き、この ADR へリンクする。

## テスト設計

木構造の評価器の試験は `tests/adr0134.rs` に置く。
`adr0134_i1_no_lazy_behaviour_unchanged`、`adr0134_i2_unforced_lazy_field`、`adr0134_i3_lazy_thunk_memoized_once`、`adr0134_i4_lazy_streams`、`adr0134_i5_non_productive_cycles_are_e04102`、`adr0134_i6_top_level_caf_evaluated_once`、`adr0134_i7_lazy_tail_survives_function_call` を作る。
I3 と I6 は、サンクの評価回数を内部の計数で確かめる。

mSSA VM と mcore の試験は、`adr0134_i4_mssa_cons_cell_holds_thunk_tail` と `adr0134_i2_mcore_lazy_not_forced_on_creation` とする。

差分試験 `adr0134_a1_backend_agreement` は、境界の表の各入力を四つのバックエンドで動かし、結果か診断のコードを比べる。
ネイティブと wasm は各実行に 10 秒の時間制限を付け（`adr0134_a2_terminates_within_limit`）、標準ライブラリの誤りを避けるため自作の `tk` と `sm` を使う。

## トレードオフ

`lazy` を書いた場所だけでサンクを作るため、割り当ての費用は書いた箇所に限られ、`lazy` の無いプログラムの性能は変わらない（推測）。
一方、生産的なストリームには利用者が `lazy` を書く必要があり、標準ライブラリの `map` や `zipWith` はそのままでは生産的にならない。

この ADR で、ネイティブと wasm の振る舞いが一つ変わる。今は値を返す `where { xs = 1 : xs }` が、木構造の評価器と同じく `E04102` になる。`lazy` を書かない式を循環構造にしないためである。

退けた案の一つは、構築子のフィールドを暗黙に遅延させる方式である。
この方式では `zipWith` などがそのまま生産的になるが、プログラマーが書いた評価戦略と実際の評価がずれるため、退けた。

退けたもう一つの案は、OCaml の `let rec` のように、構築子で守られた再帰の値束縛だけを循環構造として許す方式である。
この方式では `lazy` が無くても `xs = 1 : xs` が通るが、`lazy` を書かない式が暗黙に循環構造になり、やはり書いた戦略と評価がずれる。
また、生成し続けるストリームを書けない。

## 参考文献

- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md)
- [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md)
- [仕様](../specifications.md)
