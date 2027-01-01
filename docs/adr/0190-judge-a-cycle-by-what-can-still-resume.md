# ADR 0190: 中断した束縛の要求を、この先で再開しうるかで循環と判定する

Status: accepted-pending

## 文脈

`where` の 0 引数束縛の評価の途中で操作が起きると、評価の残りは `resume` として handler の節に渡る。
節が同じ束縛をもう一度要求したとき、評価器は、残りがまだ再開されうるなら循環（`E04102`）とし、捨てられていれば最初から評価する。
残りが捨てられたかは、[ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) により、継続への参照が残っているかで決まる。

しかし、参照が残っていても、`resume` をもう使わない場合がある。
次のプログラムの `g 1` では、節は `x > 0` の枝を選ぶので、`resume 2` を使わない。
それでも、木構造の評価器は `E04102` で止まる。

```haskell
effect Src { get :: Int -> Int }

g :: Int -> <Src> Int
g x = handle (n + 1) with { Src.get a -> x > 0 ? n + 0 : resume 2 }
  where { n = perform Src.get 1 }

pub main :: Int
main = handle g 1 with { Src.get a -> resume 55 }
```

止まるかどうかは、評価器がどの環境を持ち続けるかで変わる。
`n + 0` を `n` に変えると、同じプログラムは 55 を返す。
利用者は、この違いをソースから説明できない。

この ADR は、循環の判定を「この先の経路で `resume` を使いうるか」に変える。

## 用語

- 中断: 束縛か `lazy` の式の評価の途中で操作が起き、評価の残りが継続に移った状態。
- 枠: 評価器が継続に積む、後の計算の一段（`Frame`）。
- 見張り: 評価の結果を書く枠（`Frame::ForceThunk`）が持つ値（`ForceGuard`）。[ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) が決めた。
- 機械: 評価器の一つの実行（`Machine`）。組み込み関数が利用者の関数を呼ぶときは、別の機械を作ることがある。
- 残りの仕事: 機械の継続に積まれた枠と、今要求しているセルの式。

## 調査した事項

2027-01-01 に aarch64-apple-darwin で調べた。
行番号と「今」の結果は、`b6edebe` のものである。
`b6edebe` は main にマージ済みの [PR 267](https://github.com/tett23/emet/pull/267) の先端である。

### 原因

見張りが生きている `Busy` のセルを、評価を始めたスレッドが要求すると、`ResolvedThunk::start` はいつも循環を返す（`src/eval.rs` の 1041 行から 1043 行）。

節の環境には、`__resume` の名前で継続が入る（7639 行）。
演算子の左の被演算子や条件を待つ枠は、後の式のために環境の全体を持つ（`BinOpLhs`、`TernaryCond` など）。
後の式が `resume` を使わなくても、環境を通して継続への参照が残る。

PR 267 は、最後の被演算子を待つ枠から環境を外した（`Env::for_operands_from`、1251 行）。
このため `sel (x > 0 ? n : resume 2)` は 55 になったが、後の式が残る枠は直らない。

### 今の動きと試作

次の表は、上の `g` の節を変えて、`g 1` を動かした結果である。
`sel` は恒等関数、`add` は足し算、`call f a` は `f a`、`late (lazy a) b` は `b > 100 ? a : b` である。
`drops k` は `k` を使わずに `n + 0` を返す `where` の関数、`keeps k` は `n + k 2` を返す `where` の関数である。

| 節の式 | 今 | 試作 |
| --- | --- | --- |
| `x > 0 ? n : resume 2` | 55 | 55 |
| `sel (x > 0 ? n : resume 2)` | 55 | 55 |
| `x > 0 ? n + 0 : resume 2`、`x > 0 ? 0 + n : resume 2` | `E04102` | 55 |
| `x > 0 ? (n > 0 ? 55 : 0) : resume 2` | `E04102` | 55 |
| `add (x > 0 ? n : resume 2) 1`、`(x > 0 ? n : resume 2) + 1` | `E04102` | 56 |
| `x > 0 ? sum (map (\i -> i + n) [1, 2]) : resume 2` | `E04102` | 113 |
| `x > 0 ? call (\y -> y + 0) n : resume 2` | `E04102` | 55 |
| `drops (\y -> resume y)` | `E04102` | 55 |
| `n + (x > 0 ? 1 : resume 2)`、`resume n` | `E04102` | `E04102` |
| `call (\y -> resume y) n`、`late (resume 3) n`、`keeps resume` | `E04102` | `E04102` |
| `sum (map (\i -> i > 1 ? resume i : n + 0) [1, 2])` | `E04102` | `E04102` |

どちらの列も `emet test` で確かめた。
試作の列は、`emet::eval::compile_and_eval` でも同じになった。

### 二度の再開

外側の節が、同じ継続を二度再開する場合を確かめた。
外側の節は `Pick.pick a -> resume 1 + resume 2` である。

| 内側の節の式 | 今 | 試作 | 試作の値の理由 |
| --- | --- | --- | --- |
| `x > 0 ? perform Pick.pick 0 + n : resume 2` | `E04102` | 113 | 一度目は `1 + 55`、二度目は覚えた値を使う `2 + 55` |
| `perform Pick.pick 0 > 1 ? n : resume 2` | 5 | 5 | 一度目が再開して 3 を返し、二度目は覚えた 2 を使う |

外側の節を `resume 2 + resume 1` にすると、二つ目の式は、今も試作も `E04102` になる。
一度目で `n` を要求した時点では、外側の二度目の再開が内側の `resume 2` に進みうるためである。

### mimoid との一致

[mimoid ADR 0472](https://github.com/tett23/mimoid/blob/main/docs/adr/0472-evaluate-effectful-thunks-where-they-are-requested.md)（採択済みで、実装中）は、コンパイルしたコードで同じ判定をする。
そこに載っているプログラムのうち 21 個を試作で動かし、全てが ADR 0472 の「正しい値」と同じになった。
このうち 4 個（`suspended`、`cycle2`、`cc3`、`trclause`）は `E04102` になる。

ADR 0472 は、`HandlerKind::CaptureCont` の節だけは循環とせずに最初から評価する。
emet は、この種類の節を mimoid に渡さない（`src/compiler/mcore_ir.rs` の 4448 行からの `handler_kind_tag`）。
ラムダが `resume` を捕まえる節を mimoid がどう扱うかは、確かめていない。

### 速さ

命令の数は `/usr/bin/time -l` の `instructions retired` で測り、3 回の中央値を取った。
既定のビルドの `emet check` だけは、2 回の平均である。
「一単位」は、`emet` のクレートを `codegen-units=1` でビルドした版である。
初めの二つのプログラムは「計測のプログラム」にあり、`emet repl` で動かした。

| プログラム | 今 | 試作 | 今（一単位） | 試作（一単位） |
| --- | --- | --- | --- | --- |
| 関数呼び出し | 41.12 G | 41.25 G | 40.94 G | 40.77 G |
| handler | 39.40 G | 39.81 G | 39.52 G | 39.56 G |
| 空の `main` の `emet check` | 3.07 G | 3.27 G | 3.28 G | 3.28 G |

この三つでは、判定は一度も走らない。
`emet check` は評価器を動かさないが、既定のビルドでは 6% 増えた。
一単位のビルドでは増えないので、この差は、コードの量が変わり、コンパイラがクレートを別の所で分けたためと考える（推測）。

判定が走るプログラムは、今は `E04102` で止まる。
試作では、次の命令の数になった。
空の `main` を `emet repl` で動かすと 3.35 G なので、表はその分を引いた値を示す。

| プログラム | 判定の回数 | 命令の数（起動を除く） |
| --- | --- | --- |
| やり直し（浅い継続） | 6 万 | 2.41 G |
| 深いやり直し（深さ 2000） | 2000 | 0.29 G |
| 深いやり直し（深さ 4000） | 4000 | 1.06 G |

深さを 2 倍にすると、命令は約 3.7 倍になる。
判定のたびに継続の全ての枠を調べるので、深い再帰の各段で判定が走ると、費用は深さの二乗に近づく。

### 既存の試験

試作で、`cargo test --lib` の 165 個と、`tests/` の `adr0081`（7 個）、`adr0134`（11 個）、`adr0135`（10 個）、`adr0165`（7 個）、`adr0188`（6 個）、`adr0189`（6 個）を動かし、全て通った。
`adr0081` には、PR 267 の試験が入っている。
`where_lifetime_tests` は、`ResolvedThunk::start` を直接呼ぶ試験の呼び方だけを直し、期待する値は変えていない。
`tests/` の残りの試験と、clippy は動かしていない。

## 比べた案

| 案 | 普段の費用 | 正しさ | 判断 |
| --- | --- | --- | --- |
| 1. 後の式に `resume` が無いと静的に分かるとき、環境から `resume` を外して枠を作る | 節の中で枠とラムダを作るたびに、環境を作り直す | 直接書いた `resume` だけを扱える。`drops (\y -> resume y)` のように、別の名前で渡ると外せない | 採らない |
| 2. 見張りの生きたセルを要求したときだけ、残りの仕事が使う変数をたどり、評価の残りに届くかを調べる | 無い | 名前、ラムダ、`lazy`、データを通った `resume` も、二度の再開も扱える | 採る |
| 3. 2 と同じときに、継続の枠の環境だけを使う変数に絞り、参照カウントで判定し直す | 無い | `resume` を使わないラムダや、外側の継続の中の枠が、環境の全体を持ち続けるので、`E04102` が残る | 採らない |
| 4. 今の継続に結果を書く枠が無ければ、いつも最初から評価する | 無い | `n + resume 2` でも循環にならず、捨てていない評価が二つ並ぶ | 採らない |
| 5. 変えない | 無い | 答えが評価器の内部に依る。mimoid が同じ答えを返すには、評価器の枠の作りを真似る必要がある | 採らない |

案 2 のほかは試作していない。
表の「正しさ」は、設計から導いたものである。

案 1 の変形に、`resume` を入れる場所を書き換えできるようにし、使い終えたら空にする方式がある。
外側の節が同じ継続を二度再開すると、二度目も同じ場所を読むので、空になった `resume` に当たる。
環境は再開の間で共有されるので、書き換える方式は採れない。

## 実装すること

### 判定

見張りが生きている `Busy` のセルを、評価を始めたスレッドが要求したときに、次の順に判定する。

1. 見張りを作った機械が今の機械と違えば、`E04102` とする。
2. 今の継続に、その見張りを持つ `Frame::ForceThunk` があれば、`E04102` とする。
3. 残りの仕事から、次の節のとおりに値をたどる。その見張りを持つ `Frame::ForceThunk` に届けば、`E04102` とする。
4. 届かなければ、セルの式を最初から評価する。新しい見張りを作り、セルを新しい見張りの `Busy` に置き換える。

判定は、要求した段の枠が全て継続に積まれてから行う。
今の評価器には、要求の後で、その下に枠を差し込む場所がある（`make_tuple` など）。
このため、`force_or_continue` は要求を `Control::JudgeBusy` として返し、機械の次の段が判定する。

### たどりかた

たどり始めるのは、継続の全ての枠、要求しているセル、値の求まった CAF（一度だけ評価するトップレベルの束縛、[ADR 0134](0134-keep-explicit-lazy-thunks.md)）の値である。
式に出るトップレベルの名前は、それより先をたどらない。
たどる処理は、値も環境も書き換えない。

- 枠: 枠が持つ値をたどる。枠が環境を持つときは、まだ評価していない式が使う変数だけを、その環境で引いてたどる。
- 式の変数: パターン、`where`、節の引数が束縛した名前は除く。内側の節の `resume` は、その節のものなので除く。
- 関数とラムダ: 本体が使う変数を、捕まえた環境で引いてたどる。部分適用の引数もたどる。
- `lazy` と束縛のセル: 値が求まっていれば値をたどる。そうでなければ式が使う変数をたどる。
- 継続: 捕まえた枠と、handler の節をたどる。
- データ、リスト、組、`Map`、`Seq`、配列、書き換えできる参照: 中の値をたどる。

同じ継続、セル、データと、同じ環境の同じ関数は、一度だけたどる。
枠の種類と値の種類は、全てを `match` に並べる。
種類を足したときに、たどりかたを書かないとコンパイルが通らないようにするためである。

たどった枠と値の数を、評価のステップに足す。
[ADR 0165](0165-share-fields-of-evaluator-values.md) が要素をたどる処理をステップに数えるのと同じ理由による。

### PR 267 の変更を戻す

`Env::for_operands_from` とその呼び出しを消す。
判定がその場合を含むので、仕組みを一つにする。
PR 267 の試験は残す。

### 文書

`docs/specifications.md` の「評価戦略と TCO」の、見張りが生きているセルの要求を述べる文を、この ADR の決まりに直し、この ADR へのリンクを足す。

## 前の決定との関係

この ADR は、[ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) の次の部分を置き換える。

| [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) の箇所 | 変更 |
| --- | --- |
| 「実装すること」の、結果を書く枠が生きている継続に残っていれば評価中とみなす条件と、継続を走査せず参照カウントで判定するという文 | 参照カウントは、見張りが解放されていて循環ではない、と決める早い判定としてだけ使う。見張りが生きているときは走査する |
| 「実装すること」と「アルゴリズム」の 3 の、見張りが生きていて所有者が自分なら `E04102` とする決まり | 上の「判定」の 1 から 4 にする |
| 「実装しないこと」の、継続が生きている間に節の本体から要求したら `E04102` とする文 | 残りの仕事が再開しうるときだけ `E04102` とする |
| I2 | この ADR の I2 と I3 にする |
| 境界の表の「`GeneralCont` が継続を保持したまま、本体から同じサンクを要求」の行 | 「保持したまま」を「この先で再開しうるまま」と読む |

「生きている捕捉済みの継続」の定義、見張り、セルが式を手放さないこと、所有者、スレッドの間の待ちの手順、I1 と I3 から I7 は変わらない。

[形式モデル](../../formal/WhereThunkLifetime.tla)も変えない。
モデルの `Live` は、結果を書く枠が「まだ届く」ことを条件とし、届き方を決めていない。
モデルの、継続を捨てる動作は、この ADR では「残りの仕事から届かなくなる」ことに当たる。
この対応は読んで確かめたもので、TLC は動かし直していない。

## 実装しないこと

- 実行されない枝に書いた `resume` を見分けること。`n + (x > 0 ? 1 : resume 2)` は、`x` の値によらず `E04102` のままである。
- 別の機械が始めた評価の判定。今と同じく `E04102` とする。
- 組み込みの mSSA VM の変更。この VM は `perform` と `handle` を実行しない（`src/compiler/mssa.rs` の 929 行）。
- mimoid の変更。コンパイルしたコードの判定は、mimoid の ADR 0472 が決める。
- 一度求まった値を、再開ごとに分けること。

## 型とデータ構造

```rust
struct ForceGuard {
    cell: ThunkUpdate,
    machine: u64,                       // 見張りを作った機械
}

struct Machine<'a> { id: u64, /* 今のフィールド */ }

enum ThunkStart {
    Done(RuntimeVal),
    Cycle(Option<CycleSite>),           // 式の無いセル（ADR 0081 の Knot）
    Busy(BusyCell),                     // 見張りが生きている
    Eval(ThunkEval),
}

struct BusyCell { guard: Weak<ForceGuard>, site: Option<CycleSite> }

enum Control { JudgeBusy(Box<BusyRequest>), /* 今の種類 */ }
struct BusyRequest { thunk: ResolvedThunk, cell: BusyCell, tail: bool }

// src/eval/liveness.rs
trait Trace { fn trace(&self, search: &mut Search); }
struct Search {
    guard: *const ForceGuard,
    seen: HashSet<(usize, usize)>,      // たどったものと環境のアドレス
    work: Vec<RuntimeVal>,
    is_found: bool,
    steps: u64,
}
```

`BusyRequest` を `Box` に入れるのは、`Control` を大きくしないためである。

## 不変条件

- I1: 今の機械が始めた評価が中断し、残りの仕事がそれを再開しえないとき、そのセルの要求は、式を最初から評価した値を返す。
- I2: 残りの仕事が中断した評価を再開しうるとき、そのセルの要求は `E04102` になる。
- I3: 評価中のセルを、その評価の中から要求すると、別の機械を通った場合も `E04102` になる。
- I4: 判定は値、環境、継続を変えず、同じ継続の後の再開は、判定が無かったときと同じ値と環境を読む。
- I5: 判定がたどった枠と値の数は、評価のステップに入る。
- I6: 見張りが生きているセルを要求しないプログラムでは、値、ステップ数、トレースが変更の前と同じである。

「再開しうる」は、「たどりかた」で、その見張りを持つ `Frame::ForceThunk` に届くことをいう。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 選んだ枝の中の `n`、`n + 0`、`0 + n`、条件、引数、`case`、`map` の関数 | 最初から評価する | I1 |
| `resume` を受け取るが使わない関数（`drops`） | 最初から評価する | I1 |
| `n + resume 2`、`resume n`、`n + (x > 0 ? 1 : resume 2)` | `E04102` | I2 |
| `resume` を使うラムダ、`lazy`、組の要素、`where` の関数の引数が残る | `E04102` | I2 |
| 後の式の内側の節が、自分の `resume` を使う | 最初から評価する | I1 |
| トップレベルの束縛が、自分を使う `eq` を `elem` を通して呼ぶ | `E04102` | I3 |
| 外側の節が二度再開し、内側に `resume` の無い経路だけが残る | 二度とも値を返す | I1, I4 |
| 外側の節の二度目の再開が、中断した評価を再開しうる | `E04102` | I2, I4 |
| 深さ 100 と 200 の再帰の各段で判定が走る | ステップ数の比が 3 倍を超える | I5 |
| `handle` の無いプログラム、末尾で再開する節だけのプログラム | 変更の前と同じ | I6 |

## 受けいれ条件

- A1: 「今の動きと試作」と「二度の再開」の表の行が、木構造の評価器と `emet test` で「試作」の列のとおりになる。
- A2: [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md)、[ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md)、[ADR 0189](0189-evaluate-where-bindings-when-requested-in-compiled-code.md) の試験と、ほかの今ある試験が、期待値を変えずに通る。
- A3: 「速さ」の表の「関数呼び出し」と「handler」の命令の数が、`codegen-units=1` のビルドで、変更の前の 1.01 倍以下である。実装のときに一度だけ確かめ、結果をプルリクエストに書く。

## テスト設計

`tests/adr0190.rs` に次の試験を置く。
変更の前に、I1 の試験が `E04102` で失敗することを確かめる。

- `adr0190_i1_a_request_on_a_path_without_resume_starts_again`
- `adr0190_i2_a_request_before_a_resume_is_a_cycle`
- `adr0190_i1_i2_captured_resume_counts_while_it_can_be_used`
- `adr0190_i1_i2_i4_an_outer_clause_resumes_twice`
- `adr0190_i3_a_cycle_through_another_machine_is_found`
- `adr0190_i5_the_search_counts_as_steps`
- `adr0190_a1_emet_test_agrees`: `emet test` で表の代表の行を動かす。

I6 は、[ADR 0049](0049-break-local-where-reference-cycles.md) と [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md) の、値とステップ数とトレースを比べる試験が確かめる。

## トレードオフ

判定の費用は、継続の深さと、残りの仕事が持つデータの大きさに比例する。
深い再帰の各段で判定が走ると、二乗の費用がかかる。
今はその場合に `E04102` で止まるので、動いていたプログラムは遅くならない。
ステップに数えるので、上限の無い仕事にはならない。

枠と値の種類を足すたびに、たどりかたも書くことになる。
試作の `src/eval/liveness.rs` は 1131 行である。

判定は、別の機械の枠と、機械の外の Rust の変数が持つ値を見ない。
これらは「残りの仕事」に入らないので、そこだけに残った継続は再開しえないものとして扱う。
その継続を後で再開すると、中断した評価も続き、後に終わった評価の値がセルに残る。
この形になるプログラムは見つけていない。

判定は、名前の使い方で決まり、値では決まらない。
このため、実行されない枝の `resume` でも `E04102` になる。
値で決めるには、先の計算をしてみる必要があるので、採れない。

## 計測のプログラム

「速さ」の表の「関数呼び出し」と「handler」は、次の `main` を 8 回続けて動かす。

「関数呼び出し」:

```haskell
fib :: Int -> Int
fib n = n < 2 ? n : fib (n - 1) + fib (n - 2)
pair :: Int -> (Int, Int)
pair n = (n, n + 1)
fsts :: (Int, Int) -> Int
fsts (a, b) = a + b
loop :: Int -> Int -> Int
loop n acc = n == 0 ? acc : loop (n - 1) (acc + fsts (pair n))
pub main :: Int
main = fib 24 + loop 200000 0
```

「handler」:

```haskell
effect Src { get :: Int -> Int }
g :: Int -> <Src> Int
g x = 1 + (x > 0 ? n : 7) + (x > 1 ? n : 0)
  where { n = perform Src.get 3 }
loop :: Int -> Int -> Int
loop i acc = i == 0 ? acc : loop (i - 1) (acc + (handle g i with { Src.get a -> 1 + resume 5 }) + (handle g i with { Src.get a -> resume a }) + (handle g i with { Src.get _ -> 3 }))
pub main :: Int
main = loop 60000 0
```

「やり直し」は、次の `main` を 1 回動かす。
`g` は「文脈」のものである。

```haskell
loop :: Int -> Int -> Int
loop i acc = i == 0 ? acc : loop (i - 1) (acc + (handle g 1 with { Src.get a -> resume 55 }))
pub main :: Int
main = loop 60000 0
```

「深いやり直し」は、次の `main` を 1 回動かす。
深さ 4000 では、`2000` を `4000` に変える。

```haskell
deep :: Int -> Int
deep i = i == 0 ? 0 : (handle g 1 with { Src.get a -> resume 55 }) + deep (i - 1)
pub main :: Int
main = deep 2000
```

## 参考文献

- [ADR 0081: ハンドラが捨てた評価中のサンクを未評価に戻し、スレッド間の要求の手順を決める](0081-release-busy-thunks-dropped-by-handlers.md)
- [ADR 0165: 評価器の値の要素を共有する](0165-share-fields-of-evaluator-values.md)
- mimoid ADR 0472「エフェクトを起こすサンクを、要求した場所で評価する」（採択済みで、実装中、`tett23/mimoid`）
- emet PR 267: https://github.com/tett23/emet/pull/267
