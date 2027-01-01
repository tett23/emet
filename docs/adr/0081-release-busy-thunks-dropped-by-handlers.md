# ADR 0081: ハンドラが捨てた評価中のサンクを未評価に戻し、スレッド間の要求の手順を決める

Status: superseded [{"part":"「実装すること」の、結果を書く枠が生きている継続に残っていれば評価中とみなす条件と、継続を走査せず参照カウントで判定する文","by":["docs/adr/0190-judge-a-cycle-by-what-can-still-resume.md"],"kind":"replace"},{"part":"「実装すること」と「アルゴリズム」の 3 の、見張りが生きていて所有者が自分なら E04102 とする決まり","by":["docs/adr/0190-judge-a-cycle-by-what-can-still-resume.md"],"kind":"replace"},{"part":"「実装しないこと」の、継続が生きている間に節の本体から要求したら E04102 とする文","by":["docs/adr/0190-judge-a-cycle-by-what-can-still-resume.md"],"kind":"replace"},{"part":"不変条件の I2","by":["docs/adr/0190-judge-a-cycle-by-what-can-still-resume.md"],"kind":"replace"},{"part":"境界の表の、GeneralCont が継続を保持したまま本体から同じサンクを要求する行","by":["docs/adr/0190-judge-a-cycle-by-what-can-still-resume.md"],"kind":"replace"}]

## 文脈

Emet の Rust 評価器は、`where` の 0 引数束縛と `lazy` の式を、メモ化セルで一度だけ評価する。
[評価器](../../src/eval.rs)の `ThunkState` は `Pending`、`Busy`、`Done` の三つの状態を持ち、`where` のセルと `lazy` のセルの両方に使われる。
セルは評価を始めると `Busy` に移り、継続に積んだ `Frame::ForceThunk` が値を受け取ると `Done` に移る（`where` のセルの所有関係は [ADR 0049](0049-break-local-where-reference-cycles.md) が決めた）。
[仕様](../specifications.md)は評価中の自己循環を即座に停止エラーとすると定め、評価器は `Busy` のセルをもう一度要求されると `E04102` を返す。

しかし、`Busy` から抜ける道は `Frame::ForceThunk` が値を受け取ることだけである。
`perform` は、最も内側のハンドラより上の継続を捕捉済みの継続に移す。
早期脱出のハンドラ（`Abortive`）はそれを捨て、一般のハンドラ（`GeneralCont`）は `resume` を呼ばずに捨てることがある。
末尾で再開するハンドラ（`TailResumptive`）は、捕捉したフレームを `Frame::TailResumptiveResume` に保ったまま再開の引数を評価し、その後で同じフレームを積み直すので、フレームを捨てない。
捨てた継続に `Frame::ForceThunk` があると、そのセルを `Done` に書くフレームはどこにも残らないが、セルは `Busy` のまま残る。
以後の要求は、存在しない循環を `E04102` として報告する。

さらに、評価器は将来、複数のスレッドで動かすことを見込んでいる。
複数のスレッドが同じセルを共有すると、別のスレッドが評価中のセルを要求する場合が生じる。
このとき `E04102` を返すと、循環のない評価が実行の順序しだいで失敗し、待つだけにすると、互いの評価を待つスレッドが永久に止まり得る。
そのため、この ADR は、偽の循環エラーを直す仕組みを、一つのスレッドだけを前提にしない形で決める。

## 調査した事項

次のモジュールで、中断した `where` のサンクを二度目のハンドラの下でもう一度要求すると、`E04102` が出た。
二度目の要求は、捨てた評価と別に `x` を最初から評価し、`abort` を二度目のハンドラが受けて 1 を返すべきである。

```text
effect Abort {
  abort :: String -> a
}

pub stuck :: Int
stuck = (handle x with {
    return v -> v
    abort _ -> 0
  }) + (handle x with {
    return v -> v
    abort _ -> 1
  })
  where {
    x :: <Abort> Int
    x = perform abort "zero"
  }
```

```text
$ printf 'import Probe\nProbe.stuck\n:quit\n' | emet repl --import-root .
error[E04102]: cyclic evaluation detected in `where` or `lazy` thunk
  --> <eval>:1:1
```

出力は、main のコミット `8952746` を `cargo build --bin emet` でビルドし、`LIBPEGHS` に libpeghs 0.1.0-rc10 を指定して得た（2026-12-14）。

同じモジュールで、`x` を一つのハンドラの下で一度だけ要求する例は 1 を返した。
`where` の束縛を `y = lazy (perform abort "zero")` にした例も、同じく `E04102` を返した。

[評価器](../../src/eval.rs)の `ResolvedThunk::start` はセルを `Busy` に置き換え、`force_or_continue` は `Busy` を見ると `E04102` を返す。
`Frame::ForceThunk` の処理だけが `ThunkUpdate::complete` でセルを `Done` に書く。
`step_match_op_clauses` は、`HandlerKind::Abortive` の節で捕捉した `captured_frames` を継続にせずに捨てる。
このため、捨てたフレームが書くはずだったセルは `Busy` のまま残る。

[形式モデル](../../formal/WhereThunkLifetime.tla)で、`Release = FALSE`（現在の評価器）として TLC (tla2tools v1.7.4、[ADR 0067](0067-pin-tla2tools-to-immutable-v1.7.4-release.md)) を動かすと、不変条件 `BusyHasWriter` が 4 状態目で破れた。
反例は、ハンドラを積む、`x` を要求する、`abort` で継続を捨てる、の順であり、上のモジュールと同じ手順である。
`NoSpuriousCycle` だけを検査すると、5 状態目で `x` を再び要求して偽の循環エラーに至った。
`Release = TRUE` とした同じモデル（セル 2 個、継続の深さ 5、捕捉済みの継続 2 個、再開 2 回）は、4427 状態を調べて違反を見つけなかった。

[Lean の証明](../../formal/WhereThunkLifetime.lean)は Lean 4.7.0 で `sorry` なしに通った。
`current_abort_breaks_inv` は、現在の評価器が中断で不変条件を破ることを示し、`step_preserves_inv` は、下の設計がどの手順でも不変条件を保つことを、継続の深さと再開の回数を限らずに示す。
`add_wait_keeps_acyclic` は、待ち始める前に待ちの連鎖を確かめる下の手順が、スレッドの数を限らずに、待ちの循環を作らないことを示す。

[スレッドのモデル](../../formal/WhereThunkThreads.tla)は、スレッドごとの継続と捕捉済みの継続、セルを要求したスレッド（所有者）と、別のスレッドによる待ちを表す。
スレッド 2 個、セル 2 個、継続の深さ 3、再開 1 回で TLC を動かすと、`DetectWaitCycle = TRUE`（下の手順）は 64718 状態を調べて、不変条件の違反もデッドロックも見つけなかった。
継続の深さを 2 にしてスレッドを 3 個にした同じモデルも、1729808 状態を調べて違反を見つけなかった。
待ちの連鎖を確かめない `DetectWaitCycle = FALSE` では、TLC は 5 状態目でデッドロックを見つけた。
反例は、スレッド t1 が y を、t2 が x を評価している間に、t1 が x を待ち、t2 が y を待つ順である。

## 実装すること

この ADR では、`Rc<CapturedCont>` が一つ以上残っている捕捉済みの継続を「生きている捕捉済みの継続」と呼ぶ。
`Busy` のセルが評価中であるとみなす条件を、「そのセルの結果を書く `Frame::ForceThunk` が、いずれかのスレッドの今の継続か生きている捕捉済みの継続に残っている」に変える。
条件を満たさない `Busy` のセルは、`Pending` と同じに扱い、要求されたら式を最初から評価する。

この条件は、評価のたびに継続を走査せず、参照カウントで判定する。
評価を始めるとき、評価器は小さな見張りの値を `Arc` で作り、`Frame::ForceThunk` に強参照を、セルに弱参照 (`sync::Weak`) を持たせる。
見張りとセルは、複数のスレッドから共有できるように `Arc` と `Mutex` で持ち、`Rc` と `RefCell` を使わない。
`resume_captured_cont` は捕捉済みの継続のフレームを複製して積むので、継続を捕捉、複製、再開しても、フレームは同じ見張りを共有する。
フレームが全て捨てられると見張りは解放され、セルの弱参照は `upgrade` に失敗する。

`Busy` のセルは、評価を始め直すために式の仕様を手放さずに持つ。
`where` のセル (`EvalWhereThunkSpec`) と `lazy` のセル (`LazyExpr`) の両方に同じ扱いを入れる。
`EvalWhereThunkSpec` は環境を持たないので、[ADR 0049](0049-break-local-where-reference-cycles.md) I1 の、未評価のセルから所属フレームへの強参照が 0 本である性質は変わらない。
`LazyExpr` は定義環境を持つが、今も `Pending` の間はその環境を保持しているので、`Busy` の間も保持し続けることで新しい所有の辺は増えない。

`Busy` のセルは、評価を始めたスレッド（所有者）を記録する。
見張りが生きている `Busy` のセルを所有者が要求したときは、評価中か中断中の評価が自分にあるので、`E04102` とする。
別のスレッドが要求したときは、`E04102` にせず、そのセルが `Done` になるか、見張りが解放されるまで待つ。
ただし、待ち始める前に、所有者が待っているセルの所有者、というように待ちの連鎖をたどり、自分に戻るときは待たずに `E04102` とする。
この連鎖は、一つのスレッドの中で同じ二つのセルが互いを要求する循環を、スレッドをまたいで表したものである。
待ちの連鎖をたどって待ちを登録する処理は、全てのスレッドで共有する一つの `Mutex` の下で行う。
見張りが解放されたときと、セルが `Done` になったときは、そのセルを待つスレッドを起こす。

今の評価器は一つのスレッドで動くので、別のスレッドの所有者は現れず、待つ処理は動かない。
この ADR は、所有者の記録と見張りの判定を実装し、待つ処理と待ちの連鎖の確かめは、評価器を複数のスレッドで動かす ADR がこの手順のとおりに実装する。

## 実装しないこと

`Done` のセルの値は変えない。
一般のハンドラが同じ継続を二度再開し、二つの再開がそれぞれセルを `Done` に書くときの、後の値で上書きする今の振る舞いは変えない。
捕捉済みの継続がまだ生きている間に、ハンドラの本体から同じセルを要求したときは、中断中の評価があるので、今と同じく `E04102` とする。
mimoid の生成コード、モジュール環境、[ADR 0049](0049-break-local-where-reference-cycles.md) の所有関係は変えない。
評価器の全体 (`Env`、`RuntimeVal`、`CapturedCont` など) を `Arc` に移し、複数のスレッドで動かすことは、この ADR では行わない。
捕捉済みの継続は、捕捉したスレッドだけが再開すると前提し、別のスレッドへ渡すことは決めない。

## 型とデータ構造

```text
ThunkState<P> = Pending(P)
               | Busy { spec: P, owner: ThreadId, guard: sync::Weak<ForceGuard> }
               | Done(RuntimeVal)
MemoCell<P> = Arc<MemoCellInner<P>>
MemoCellInner<P> = { state: Mutex<ThunkState<P>>, ready: Condvar }
Frame::ForceThunk { update: ThunkUpdate, guard: Arc<ForceGuard>, saved_hint_len, tail }
ForceGuard = { cell: 起こす先のセルへの参照 }   -- Drop でそのセルを待つスレッドを起こす
WaitGraph = Mutex<BTreeMap<ThreadId, (セル, 所有者 ThreadId)>>   -- 全スレッドで一つ
```

`ResolvedThunk::start` は、`Busy` の `guard.upgrade()` が失敗したら、`spec` から評価を始め直し、新しい見張りと自分を所有者にしてセルを `Busy` に置き換える。
見張りからセルへの参照は、セルから見張りへの参照が弱参照なので、強参照の循環を作らない。
凍結は、見張りが解放された `Busy` を `Pending` と同じに扱い、見張りが生きている `Busy` を今と同じく `FrozenVal::Unit` とする。
凍結の結果は今と同じく、どちらも `FrozenVal::Unit` になる。

## アルゴリズム

セルの要求は次の順に判定する。

1. `Done(v)` なら `v` を返す。
2. `Pending(p)`、または見張りが解放された `Busy` なら、新しい見張り `g` を作り、セルを `Busy { spec: p, owner: 自分, guard: downgrade(g) }` にして、`g` を持つ `Frame::ForceThunk` を積み、`p` の式を評価する。
3. 見張りが生きている `Busy` で、所有者が自分なら `E04102` を返す。
4. 見張りが生きている `Busy` で、所有者が別のスレッドなら、`WaitGraph` の `Mutex` を取り、所有者から待ちの連鎖をたどる。連鎖が自分に戻れば `E04102` を返す。戻らなければ、自分の待ちを登録して `Condvar` で待ち、起きたら登録を消して 1 から判定し直す。

1 から 3 の判定と状態の書き換えは、セルの `Mutex` を取ったまま行う。
4 の待ちの登録も、セルの `Mutex` を取ったまま `WaitGraph` の `Mutex` を取って行い、`Condvar` で待つときにセルの `Mutex` を放す。
ロックは常にセル、`WaitGraph` の順に取り、`WaitGraph` を持ったままセルのロックを取らないので、ロックどうしは循環しない。
見張りが解放されるときとセルが `Done` になるときは、まず `WaitGraph` からそのセルを待つ辺を消し、次にセルの `Condvar` で待つスレッドを起こす。
そのため、連鎖をたどる時点の `WaitGraph` には、起こされる途中の待ちが残らず、終わった評価を待つ辺で偽の循環を見つけない。

`Frame::ForceThunk` が値を受け取ると、セルを `Done` に書き、フレームと一緒に見張りの強参照を捨てる。

## 不変条件

- I1: 見張りが生きている `Busy` のセルには、そのセルの結果を書く `Frame::ForceThunk` が、今の継続か生きている捕捉済みの継続にある。
- I2: `E04102` は、I1 のフレームがあるセルを要求したときだけ出る。
- I3: 結果を書くフレームが全て捨てられたセルを要求すると、式を最初から評価し、その結果を `Done` に書く。
- I4: `Done` のセルは `Pending` と `Busy` に戻らない。
- I5: ハンドラが継続を捨てない入力では、値、効果の順序、評価ステップ数、トレース、診断と凍結結果が変更前と一致する。
- I6: 同じセルの結果を書くフレームを持つスレッドは、どの時点でも高々一つであり、それはセルの所有者である。
- I7: スレッドの待ちの関係は循環しない。別のスレッドが所有するセルの要求が `E04102` になるのは、待つと循環ができるときだけである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| ハンドラなしで `where` のサンクを二度要求 | 評価は一度、二度目はメモ化の値 | I4, I5 |
| `Abortive` で中断したサンクを別のハンドラの下で再び要求 | 再評価し、二度目のハンドラの値 | I1, I2, I3 |
| `GeneralCont` が `resume` せずに継続を捨てた後、再び要求 | 再評価する | I1, I3 |
| `GeneralCont` が継続を保持したまま、本体から同じサンクを要求 | `E04102` | I1, I2 |
| 同じ継続を二度再開 | 二度とも値を返し、二度目の値で `Done` を上書きし、`Pending` と `Busy` には戻らない | I4 |
| `x = y`、`y = x` の真の循環 | `E04102` | I2 |
| `lazy` の式で上の中断と再要求 | `where` と同じ結果 | I1, I2, I3 |
| スレッド B が評価中のセルをスレッド A が要求 | A は待ち、B の値を受け取る | I6, I7 |
| B が評価中のセルを A が待つ間に、B が中断で継続を捨てる | A が起きて評価を始め直す | I3, I6 |
| A が x を、B が y を評価中に、A が y を待ち、B が x を要求 | B は待たずに `E04102` | I7 |

## 受けいれ条件

- A1: 調査した事項のモジュールの `stuck` が 1 を返す。
- A2: Formal のワークフローの `lean` と `tlc` のジョブが、`formal/WhereThunkLifetime.lean`、`formal/WhereThunkLifetime.tla`（`Release = TRUE`）と `formal/WhereThunkThreads.tla`（`DetectWaitCycle = TRUE`）を検査して通る。

## テスト設計

最初に `adr0081_a1_abort_then_force_again` を `tests/` に加え、変更前に `E04102` で失敗することを確かめる。
`adr0081_i1_i3_dropped_general_cont` は `resume` しない一般のハンドラで同じ手順を確かめ、`adr0081_i1_i2_suspended_cont` は継続を保持したまま要求して `E04102` を確かめる。
`adr0081_i4_multi_shot_resume` は同じ継続を二度再開し、`adr0081_i2_true_cycle` は相互参照のサンクが今と同じ `E04102` を返すことを確かめる。
`adr0081_i1_i3_lazy_expr` は `lazy` の式で中断と再要求を確かめる。
`adr0081_i6_owner_recorded` は、評価中のセルの所有者が評価を始めたスレッドであることを確かめる。
待つ処理は今の評価器では動かないので、I6 と I7 のスレッド間の振る舞いは形式モデルで確かめ、複数のスレッドで動かす ADR がこの表の下の三行を自動のテストにする。
`adr0081_i5_observations` は、[ADR 0049](0049-break-local-where-reference-cycles.md) の `adr0049_i4_observations` と同じ入力で、値、ステップ数、トレースと凍結結果を照合する。

形式検証は `formal/WhereThunkLifetime.tla`、`formal/WhereThunkLifetime.cfg`、`formal/WhereThunkThreads.tla`、`formal/WhereThunkThreads.cfg`、`formal/WhereThunkLifetime.lean` を同じ PR でコミットする。
[Formal のワークフロー](../../.github/workflows/formal.yml)は `formal/*.lean` と `formal/*.tla` を全て検査するので、ワークフローは変えない。
TLA+ の一つのスレッドのモデルは `Release = TRUE` で `TypeOK`、`BusyHasWriter`、`NoSpuriousCycle`、`DoneIsFinal` を検査する。
スレッドのモデルは、スレッド 2 個、セル 2 個、継続の深さ 3、再開 1 回の `DetectWaitCycle = TRUE` で `TypeOK`、`SingleWriter`、`NoConcurrentEvaluation`、`NoSelfWait`、`DoneIsFinal` と、TLC の既定のデッドロックの検査を行う。
Lean の `step_preserves_inv` は、中断のたびに見張りを失ったセルを `Pending` に戻す手順を、`release` として一度に適用する。
実装は解放を要求と凍結の時点まで遅らせる。
`Busy` を観測するのは要求、凍結と `map_done` の時点であり、要求は見張りを確かめ、凍結と `map_done` は `Pending` と `Busy` を同じに扱うので、どちらも同じ結果を返す。

## トレードオフ

評価を始めるたびに見張りの `Arc` を一つ割り当て、セルに弱参照を一つ持たせる。
`Arc` と `Mutex` は、`Rc` と `RefCell` より参照カウントとロックの分だけ遅いが、セルを要求するたびに一度ずつであり、評価器を複数のスレッドで動かすときに作り直さずに済む。
この割り当ては、継続を走査して生きたフレームを探す方法と違い、継続の深さによらない。
一方、`Busy` が式の仕様を持ち続けるため、評価中のセルは今より大きくなる。

## 参考文献

- [ADR 0049](0049-break-local-where-reference-cycles.md)
- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)
- [ADR 0067](0067-pin-tla2tools-to-immutable-v1.7.4-release.md)
- [形式モデル (TLA+)](../../formal/WhereThunkLifetime.tla)
- [スレッドのモデル (TLA+)](../../formal/WhereThunkThreads.tla)
- [形式証明 (Lean)](../../formal/WhereThunkLifetime.lean)
