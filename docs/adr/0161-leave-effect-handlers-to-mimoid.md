# ADR 0161: エフェクトハンドラの変換を mimoid に任せ、操作をエフェクトの名前で見分ける

Status: superseded [{"part":"操作の名前にエフェクトの名前を付ける","by":["docs/adr/0181-infer-and-check-propagated-effects.md"],"kind":"supplement","note":"操作名に加え、型引数とリテラル引数を含むエフェクトの同一性を別に伝える"}]

## 文脈

次のプログラムは、評価器では `14` になる。
ネイティブの実行形式は `6092318393` を出し、wasm は不正なモジュールになる。

```emet
effect Count { tick :: Int -> Int }

body :: () -> <Count> Int
body _ = 7 + perform tick 1

run :: Int -> Int
run k = handle body () with { return x -> x + k; tick n -> resume (n + 1) }

pub main :: Int
main = run 5
```

誤った値を出すときも、診断は出ない。

[ADR 0088](0088-evidence-passing-effects-and-perceus-reuse.md) は、emet の最適化の前に、エフェクトを関数の表を渡す形に変える処理を入れ、結果が評価器と一致することを I1 で定めた。
この例は I1 に反する。

mimoid も、同じ変換を持つ（[mimoid ADR 0093](https://github.com/tett23/mimoid/blob/main/docs/adr/0093-mcore-generalized-evidence-passing.md)）。
この ADR は、emet の側の変換をなくし、全ての `handle` を mimoid に渡すと決める。
別のエフェクトの同じ名前の操作を取り違える不具合も、ここで直す。

## 調査した事項

調査は 2026-12-23 に、emet `f69c45c`、mimoid main の `7f84605`、`aarch64-apple-darwin` で行った。
wasm は `wasm32-wasip1` の出力を wasmtime で動かした。
「試作」は、この ADR の「決定」と、[mimoid ADR 0232](https://github.com/tett23/mimoid/blob/main/docs/adr/0232-run-nested-effect-handlers-correctly.md) の試作の直しを加えたものである。

### 用語

- 表への変換: `src/compiler/mcore/evidence.rs` の処理。エフェクトを起こす関数の先頭に引数 `__ev` を足し、`perform` を、`__ev` から節の関数を引いて呼ぶ式に変える。
- 節: `handle` が一つの操作を受けたときに動かす式。
- 末尾の再開の節: 本体が `resume e` だけの節。
- mSSA VM: コンパイルの途中の形を直接動かす、試験のための実行器（`compile_and_run_compiled`、`exec_ssa_program`）。製品のビルドは、mimoid で行う（`src/compiler/mod.rs` の 436〜456 行）。

### 表への変換の誤り

原因は次の三つである。

1. 表を受け取る関数を、呼び出し元と関わりなく決める。呼び出し元に表が無いと、引数を足さずに呼ぶ。呼ばれた関数は、一つ目の引数を表として読む。文脈の例である。
2. 残す `handle` の中の `perform` と呼び出しにも、外側の表を使う。内側の節が飛ばされる。
3. 操作を、名前だけで見分ける。`CoreHandler`（`src/compiler/mcore.rs` の 245〜250 行）は、エフェクトの名前を持たない。評価器は、エフェクトと操作の名前の両方を比べる（`src/eval.rs` の 488〜494 行）。

三つ目は、mimoid に渡す `mcore-ir` の `Perform` と `Handler` の `op` にも残る。
変換をやめるだけでは直らない。

次の例は、上の原因で誤る。
値は、節を手で追って求め、評価器の値と一致した。

| 名前 | プログラム | 正しい値 | 今のネイティブ | 変換をやめただけ | 試作（ネイティブと wasm） |
| --- | --- | --- | --- | --- | --- |
| 関数の中で受ける | `tick n -> (resume n) + 1` の `handle` が `body ()` を囲み、外側が `say n -> resume (n * 10)`。`body _ = perform tick 1 + perform say 2`、`return x -> x + 5` | `27` | 異常終了 | `27` | `27` |
| 二つの `handle` | 上の `body` の中身を、内側の `handle` に直接書き、`return x -> x` にする | `22` | 異常終了 | コンパイルの失敗 | `22` |
| 同名の操作 | `perform A.get 1 + perform B.get 1`。内側が `B.get n -> resume (n + 100)`、外側が `A.get n -> resume (n + 10)` | `112` | `202` | `202` | `112` |
| 節が外側の操作を起こす | 内側から `say n -> (resume n) + 1`、`tick n -> resume (perform say n)`、`say n -> resume (n * 10)`。本体は `perform tick 1 + perform say 2` | `13` | `30` | `13` | `13` |
| `return` の節が起こす | 内側が `return x -> x + perform tick 1000` と `tick n -> (resume (n + 100)) + 1`、外側が `tick n -> resume (n + 1)`。本体は `perform tick 1` | `1103` | `1003` | コンパイルの失敗 | `1103` |
| 同じ操作の二重 | 内側が `tick n -> (resume (n + 100)) + 1`、外側が `tick n -> resume (n + 1)`。本体は、`tick 1` を起こす関数の呼び出し | `102` | `2` | `102` | `102` |
| 渡された関数を呼ぶ | `notes action = handle action () with { return _ -> 0; note n -> n + 10 * resume () }` に、`note 1` を起こす関数を渡す | `1` | 異常終了 | `1` | `1` |

最後の行は、wasm でも不正なモジュールになる。
`note` を起こす関数は、`go _ = noted 1` のように、別の関数をはさんで呼ぶ。
emet の `--no-opt` では表への変換が働かないので、正しい値になる。

「コンパイルの失敗」の二つは mimoid の不具合で、mimoid ADR 0232 が直す。

### 無作為のプログラムでの比較

三つまでの関数と、最大で 12 個の `handle` を持つプログラムを無作為に作り、評価器、ネイティブ、wasm の値を比べた。
正しい値は、エフェクトの定義をそのまま式にした、別の Python の解釈器で求めた。

| 組 | 数 | 評価器 | 今のネイティブ | 今の wasm | 試作（ネイティブと wasm） |
| --- | --- | --- | --- | --- | --- |
| 同じ変数の名前を何度も使う | 299 | 299 | 142 | 141 | 299 |
| 変数の名前が全て違う | 399 | 399 | 179 | 178 | 399 |
| `case` の枝と `map` | 397 | 397 | 103 | 102 | 397 |

今のネイティブは、三つの組の合わせて 68 本で、診断を出さずに誤った値を出した。
残りは、異常終了かコンパイルの失敗である。
試作は、ほかの組も合わせた 6485 本の全てで正しかった。
三段の入れ子を総当たりした 1080 本では、今のネイティブは 207 本で正しく、162 本で誤った値を出した。
試作は 1080 本の全てで正しかった。
評価器も、表の三つの組の 1095 本と、総当たりの 1080 本と、上の表の七つの例と、手で追った別の 11 例の全てで正しかった。

### 速さと大きさ

表への変換がある今と、変換の無い試作を、CPU 時間の 9 回の最小で比べた。
どのプログラムも末尾の再開の節だけを使い、表への変換が最も効くはずの形である。

| プログラム | ネイティブ（今 → 試作） | wasm（今 → 試作） | wasm の大きさ（今 → 試作） |
| --- | --- | --- | --- |
| `adr0088` の `Ask` のループを 300 万回 | 40.8 → 18.9 ms | 88.2 → 53.1 ms | 4974 → 4702 バイト |
| `Int` を渡して返す操作のループを 300 万回 | 26.9 → 18.8 ms | 90.8 → 54.0 ms | 5079 → 4820 バイト |
| 二つの `handle` と二つの操作を 200 万回 | 41.5 → 26.1 ms | 152.7 → 67.1 ms | 5368 → 5138 バイト |
| `adr0088` の `State` と `Ask` を 100 万段 | 212.1 → 183.3 ms | どちらもスタックを使い切る | 10250 → 10118 バイト |

遅くなったプログラムは無かった。
ネイティブの実行形式の大きさは、どれも 49943 バイトで同じだった。

### 使われかた

- 標準ライブラリと `examples/` に、`handle` を使う emet のコードは無い。`stdlib/Effect.emet` は、エフェクトを宣言するだけである。
- golem は、書籍の見本の `samples/emet-book/examples/ch08/` で `handle` を使う。八つのうち二つは、今も試作も正しい値になる。残りの六つは、今も試作もビルドできない。複数回の再開、保護されたホストのエフェクト、呼ばれない `pub` の関数、ネイティブに無い組み込みの関数が理由で、どれもこの ADR の範囲の外である。

## 決定

### 表への変換をなくす

`optimize_mcore` は、`handle`、`perform`、`resume` を変えずに残す。
`mcore-ir` に、書いたとおりの `handle` を出し、mimoid が下げる。

mSSA VM は、`handle` と `perform` を今と同じ `E04001` にする。
これまでは、表への変換で `handle` が消えたプログラムだけが動いていた。
VM は試験のための実行器なので、エフェクトを足さない。

`--emit mcore-ir` と `--dump-mssa` を一緒に指定すると、emet は VM と同じ mSSA を作って表示する（`src/compiler/mod.rs:1011`）。
`handle` か `perform` が残るプログラムでは、この mSSA を作らない。
`.mcor` は今と同じく書き、終了コードも 0 にする。
mSSA を表示できないことと、`--emit exe` か `--emit wasm` で mimoid の mSSA を表示できることを、標準エラーに一行で出す。

### 操作の名前にエフェクトの名前を付ける

`CoreHandler` に、エフェクトの名前を足す。
節にエフェクトの名前が無いときは、その操作を持つただ一つのエフェクトの名前を使う。

`mcore-ir` の `op` は、`<エフェクト>.<操作>` にする。
`perform A.get 1` と、節 `A.get n -> …` は、どちらも `A.get` になる。
エフェクトの名前が同じなら、宣言したモジュールが違っても同じ操作とする。
評価器と同じである。

ホストのエフェクトの操作は、宣言どおりの名前のままにする。
この名前は、ABI の `host_effects` の表を通して、ホストに見えるためである。
利用者のエフェクトの操作は必ず `.` を含むので、ホストの操作と重ならない。
二つのホストのエフェクトが同じ名前の操作を持つときだけ、ホストの操作の名前にもエフェクトの名前を付ける。

### 前の決定の置き換え

この ADR は、[ADR 0088](0088-evidence-passing-effects-and-perceus-reuse.md) の次の部分を置き換える。

- 「実装すること」の 1（代数的エフェクトの Generalized Evidence Passing）。[mimoid ADR 0093](https://github.com/tett23/mimoid/blob/main/docs/adr/0093-mcore-generalized-evidence-passing.md) の変換が、同じ役を持つ。
- A1 と、テスト設計の `adr0088_i1` と `adr0088_i3` が、`evidence_passed_funcs` と `tail_resumptive_direct_calls` を確かめる部分。

[ADR 0088](0088-evidence-passing-effects-and-perceus-reuse.md) の I1（評価器との一致）、I2、I3 の速さの条件、「実装すること」の 2（Perceus）は残る。

## 実装すること

[mimoid ADR 0232](https://github.com/tett23/mimoid/blob/main/docs/adr/0232-run-nested-effect-handlers-correctly.md) の実装が先に要る。

1 から 7 は、一つのプルリクエストで行う。
`rev` だけを上げると、emet の変換の誤りが残り、変換だけを消すと、古い mimoid が入れ子の `handle` を下げられない。

1. mimoid の `rev` を、ADR 0232 を含む版に上げる。今の `rev` を文字列で持つファイルも、同じ版に変える。`f69c45c` では、`tests/` の 15 個（`adr0027.rs`、`adr0038.rs`、`adr0113.rs`、`adr0116.rs`、`adr0117.rs`、`adr0119.rs`、`adr0120.rs`、`adr0121.rs`、`adr0123.rs`、`adr0124.rs`、`adr0126.rs`、`adr0127.rs`、`adr0128.rs`、`adr0131.rs`、`adr0133.rs`）と、二つの README、`docs/specifications.md` である。ルートと `fuzz/` の `Cargo.lock` も更新する。実装のときに、`git grep` で一覧を取り直す。間に入った mimoid のほかの変更も一緒に入るので、その一覧をプルリクエストに書く。
2. `src/compiler/mcore/evidence.rs`（1357 行）と、`OptimizationStats` の `evidence_passed_funcs`、`tail_resumptive_direct_calls` を消す。
3. `src/compiler/mcore.rs` の `CoreHandler` に `effect` を足し、`src/compiler/mcore_ir.rs` で `op` の名前を付ける。
4. `tests/adr0088.rs` の `adr0088_i1` と `adr0088_i3` を、mSSA VM の代わりにネイティブで動かし、数を確かめる部分を消す。`tests/adr0017.rs` の `adr0017_i1` が見る操作の名前を、`failWith` から `Abort.failWith` へ、`emit` から `Yield.emit` へ変える。
5. `src/compiler/mod.rs` の `--emit mcore-ir` の `--dump-mssa` を、「決定」のとおりに変える。
6. `docs/specifications.md` と二つの README の Evidence Passing の記述を、mimoid が下げることに合わせて直す。仕様書には、操作の名前の決まりと、`handle` を含むプログラムが mSSA VM で動かないことと、`--dump-mssa` の扱いも書く。
7. 「テスト設計」の試験を足す。

## 実装しないこと

- 一つの経路で二回以上再開する節。今と同じコンパイルエラーのままにする。
- 呼ばれず、エフェクトを外へ出す `pub` の関数を含むプログラムのビルド。今と同じ `unhandled algebraic effect operation` のコンパイルエラーのままにする。
- mSSA VM での `handle` の実行。
- `demote_escaped_tail_resumptive_handlers`（`src/compiler/mcore_ir.rs`）の変更。クロージャから起きうる操作の節の種類を `GeneralCont` に変える処理で、今のまま残す。そのような操作のループは、今と同じく mimoid の返す経路になり、`perform` ごとにヒープを確保する。

## 利用者に見える変化

- 誤った値、異常終了、不正な wasm になっていたエフェクトのプログラムが、評価器と同じ値になる。
- 末尾の再開のループが速くなる。
- `--emit mcore-ir` に `--dump-mssa` を付けても、`handle` か `perform` を含むプログラムでは mSSA を表示しない。今は、末尾の再開だけのプログラムで表示できる。`--emit exe` と `--emit wasm` の `--dump-mssa` は、mimoid の mSSA を表示し、今と変わらない。
- `--dump-mcore` と `--emit mcore-ir` の出力に `handle` が残り、操作の名前が `A.get` の形になる。

## 不変条件

- I1: 一つの経路で多くても一回だけ再開する節を持つプログラムは、評価器、ネイティブ、wasm で同じ値になる。
- I2: `mcore-ir` の中で、二つの操作の `op` が同じなのは、エフェクトと操作の名前の両方が同じときだけである。
- I3: ホストの操作の `op` は、同じ名前の操作を持つ別のホストのエフェクトが無ければ、宣言どおりの名前である。
- I4: エフェクトを使わないプログラムの `mcore-ir` は、今と同じである。
- I5: `--dump-mssa` の有無は、`--emit mcore-ir` が書く `.mcor` と終了コードを変えない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 文脈の例 | `14` | I1 |
| 文脈の例で、節を `tick n -> (resume n) + 1`、`tick n -> n + 40` に変える | `14`、`41` | I1 |
| 「表への変換の誤り」の表の七つの行 | 「正しい値」の列の値 | I1, I2 |
| 「関数の中で受ける」の行で、全ての宣言に `pub` を付ける | `27` | I1 |
| `run` の引数を `List Int` にし、長さを足す | 評価器の値 | I1 |
| 二つのモジュールが同じ名前のエフェクト `E` を宣言し、片方の `handle` の中で、もう片方が渡した関数が `E.op` を起こす | 評価器の値 | I1, I2 |
| ホストのエフェクトの `getNum` だけを使う | `op` が `getNum` | I3 |
| ホストのエフェクトの `getNum` と、利用者のエフェクトの `getNum` を両方使う | ホストの `op` は `getNum` のままで、それぞれが正しい相手に届く | I2, I3 |
| エフェクトの無いプログラム | 変更の前と同じ `.mcor` | I4 |
| 文脈の例を `--emit mcore-ir --dump-mssa` でビルドする | 終了コード 0。`.mcor` は `--dump-mssa` の無いときと同じで、標準エラーに案内が一行出る | I5 |

## 受けいれ条件

- A1: 新しい試験が、CI の `aarch64-apple-darwin`、`x86_64-unknown-linux-gnu`、`wasm32-wasip1` で通る。
- A2: 「実装すること」の 4 で変える三つの試験と、1 で `rev` の期待値を変える試験のほかは、既存の試験が期待値を変えずに通る。試作では、`handle` か `perform` を使う既存の試験のうち、落ちたのはこの三つと、mimoid をローカルのパスに置き換えたために落ちる試験（`rev` を固定で確かめる試験と、mimoid の警告も数える `adr0038` の二つ）と、手元に `libpeghs` が無いために落ちる三つだけだった。
- A3: 「速さと大きさ」の表のプログラムで、CPU 時間と wasm の大きさが、変更の前の 1.1 倍を超えない。

## テスト設計

新しい試験は `tests/adr0161.rs` に置く。

- `adr0161_i1_examples`: 表の行。値は、手で追った定数と比べる。評価器が正しいことも、同じ定数で確かめる。
- `adr0161_i2_i3_operation_names`: `.mcor` を読み、`op` の名前を見る。
- `adr0161_i4_programs_without_effects`: エフェクトの無いプログラムの `.mcor` を、変更の前に取ったものと比べる。
- `adr0161_i5_dump_mssa_keeps_the_archive`: `--dump-mssa` の有無で、`.mcor` と終了コードを比べる。
- `adr0161_i1_random_programs`: 固定のシード値で作る 300 本。評価器、ネイティブ、wasm の値を比べる。

無作為の試験は、次の形を必ず作る。

- 一つの関数の中の、`handle` の入れ子。
- 同じ操作の二重の `handle`。
- 同じ名前の操作を持つ二つのエフェクト。
- 節と `return` の節の中の `perform`。
- エフェクトを起こす関数を受け取る関数と、`map`。同じ関数に、エフェクトを起こさない関数も渡す。
- `pub` の関数と、`pub` でない関数。
- `case` の枝で、再開するかを選ぶ節。
- 節、`case`、関数の引数での、同じ変数の名前の再利用。

全ての節の本体は、末尾の再開、末尾でない再開、再開しない、から選ぶ。
作ったプログラムが、上の形をそれぞれ 10 本以上含むことも、試験の中で確かめる。

wasm の部分は、[ADR 0162](0162-run-wasm-tests-with-wasmtime-in-ci.md) の決まりで動かす。

## トレードオフ

- エフェクトの正しさが、mimoid の実装だけに依る。二つの変換を保つより、直す場所は少ない。
- mSSA VM で、エフェクトのプログラムを動かせなくなる。今も、末尾でない再開は動かない。
- 操作の名前が長くなる。名前は mimoid が番号に変えるので、実行形式には残らない。

選ばなかった案は、次のとおりである。

- 表への変換を残し、表を渡せる呼び出しだけを変える案。正しくする条件が多く、それでも残す `handle` は mimoid に任せるので、mimoid の直しも要る。測った全ての例で、変換が無い方が速い。
- 関数を、表を受け取るものと受け取らないものの二つに複製する案。コードが増え、残す `handle` の境で表を切り替える規則も要る。
- 呼び出し元に表が無いときに、空の表を渡す案。残す `handle` に届かず、`perform` が節を見つけられない。
- ホストの操作の名前にも、いつもエフェクトの名前を付ける案。ABI の `host_effects` の名前が変わり、既存のホストが壊れる。

## 参考文献

- [ADR 0088: 代数的エフェクトの Evidence Passing 変換と Perceus 再利用最適化](0088-evidence-passing-effects-and-perceus-reuse.md)
- [ADR 0162: ほかの ADR の wasm の試験を CI で動かし、`wasmtime` が無ければ失敗させる](0162-run-wasm-tests-with-wasmtime-in-ci.md)
- [mimoid ADR 0093](https://github.com/tett23/mimoid/blob/main/docs/adr/0093-mcore-generalized-evidence-passing.md)
- [mimoid ADR 0232](https://github.com/tett23/mimoid/blob/main/docs/adr/0232-run-nested-effect-handlers-correctly.md)
