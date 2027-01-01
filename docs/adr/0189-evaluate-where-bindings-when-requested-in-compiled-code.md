# ADR 0189: コンパイルしたコードでも、`where` の 0 引数束縛を使うときに一度だけ評価する

Status: accepted-pending

## 文脈

`where` の 0 引数束縛（以下、束縛）は、使うときに一度だけ評価し、使わなければ評価しない。
これは [ADR 0001](0001-language-core-syntax-and-evaluation.md) の I2 と[仕様](../specifications.md)の「評価モデル、実行段階移行、および形式検証」が定める決まりである。

しかし、ネイティブと wasm は、この決まりを守っていない。
次のプログラムの `f 1` は 7 になるはずである。
木構造の評価器は 7 を返し、ネイティブと wasm は既定のビルドでも 0 除算で止まる。

```haskell
f :: Int -> Int
f x
  | x > 5 = n
  | x > 0 = 7
  | otherwise = n * n
  where { n = div 1 0 }
```

失敗しないプログラムでも、答えが変わる。
束縛が `perform` を使うと、選ばれない枝の `perform` が実行され、handler の値が関数の答えになることがある（「調査した事項」の「エフェクト」）。

この ADR は、コンパイルしたコードを [ADR 0001](0001-language-core-syntax-and-evaluation.md) I2 に合わせる方法を決める。

## 決まりとの関係

評価の時点の決まりは、どれも直さない。
[ADR 0001](0001-language-core-syntax-and-evaluation.md) は、束縛と `lazy` を並べて、遅延評価の対象に挙げている。
「実装すること」の 5 は 0 引数束縛の遅延メモ化を定め、「実装しないこと」は「遅延評価は `where` の 0 引数束縛と `lazy` キーワードを明示した対象に限る」と書く。

[ADR 0134](0134-keep-explicit-lazy-thunks.md) の「`lazy` を書いた場所だけを遅延させる」は、これと食い違うように読める。
しかし、[ADR 0134](0134-keep-explicit-lazy-thunks.md) は、同じ節の初めで束縛を call-by-need の対象に数え、その既定を変えないと書いている。
このため、この ADR は、後の文を、引数やフィールドのような正格な場所に置く値についての文と読む。
これは解釈であり、[ADR 0134](0134-keep-explicit-lazy-thunks.md) に明文は無い。

束縛は、利用者には「使うときに一度だけ評価する」と説明する。
`lazy e` との違いは、未評価の値がプログラムから見える場所にある。

| 書き方 | 評価する時点 | 未評価の値が見える場所 |
| --- | --- | --- |
| `lazy e` | 値の中身が要るとき | 変数、引数、フィールド、関数の結果 |
| 束縛の名前 | 名前を使うとき | 無い（[ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md) を採択した場合） |

[ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md)（提案中、`0188-evaluate-where-bindings-in-fields-and-arguments.md`）は、束縛の名前をフィールドか引数に書くことを「使う」に数える。
このため、未評価の値は `lazy` を書いた場所にだけ見える。
この ADR のサンク（後で評価するための値）は、時点を守るための実装の手段であり、関数とラムダが束縛を捕まえるときに内部で渡すだけである。
`lazy n = …` と書いた束縛も、ほかの束縛と同じに扱う。

変えるのは、コンパイルの出力についての決まりである。
次の三つの ADR は、対象のプログラムの出力か、作る関数の本体を、その ADR の直前と同じにすると定める。

- [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) I6（Haskell を import しないプログラム）
- [ADR 0154](0154-pass-dictionaries-for-growing-types.md) I4 と A5（増える型変数の無いプログラム）
- [ADR 0155](0155-select-class-instances-by-type.md) I7（文脈を持つインスタンスなどを使わないプログラム）

束縛を持つプログラムでは、出力と本体がこの ADR で変わる。
採択するときに、三つの ADR のステータスの行に、束縛を持つプログラムについてこの部分を本 ADR が置き換えると書く。

## 調査した事項

2027-01-01 に aarch64-apple-darwin で調べた。
「今」は emet `ab7e8e1`、「試作」は、それに「実装すること」の emet の変更を入れた版で、mimoid は変えていない。
どちらも mimoid は `fb775e0` である。

### 原因

emet は、循環しない束縛を、`CycleMode::StrictCycleError` の `LetThunk` か `LetRec` にして mimoid へ渡す（`src/compiler/mcore.rs:2783` と `2795`）。
mimoid の `lower_let_thunk_binding`（`crates/mimoid-ir/src/mssa/lower.rs:2971`）は、`Blackhole` の `LetThunk` だけをサンクにし、ほかの値をその場で評価する。

不具合は、最適化によって隠れることがある。
mimoid の `sink_conditional_thunks`（`crates/mimoid-ir/src/mcore/thunk.rs`）は、束縛を使う枝が一つのとき、束縛をその枝の中へ移す。
束縛を使わない、または一つの枝だけで使うプログラムは、このために既定のビルドで正しく動く。
`--no-opt` では、使わない束縛も評価する。

組み込みの mSSA VM は、`StrictCycleError` もサンクにする（`src/compiler/mssa.rs` の `AllocThunk`）。

### 束縛を使わない呼び出し

束縛を `n = div 1 0` とし、`n` を使わない呼び出しの結果を比べた。
「失敗」は 0 除算での停止である。

| `x = 1` での本体 | 木構造の評価器 | 今（既定） | 今（`--no-opt`） | 試作（両方） |
| --- | --- | --- | --- | --- |
| `n` をどこにも書かない | 7 | 7 | 失敗 | 7 |
| `x > 0 ? 7 : n` | 7 | 7 | 失敗 | 7 |
| 上の `f`（二つのガードで使う） | 7 | 失敗 | 失敗 | 7 |
| `x > 5 ? n : (x > 0 ? 7 : n * 2)` | 7 | 失敗 | 失敗 | 7 |
| `(x > 0 \|\| n > 0) ? 7 : 8` | 7 | 失敗 | 失敗 | 7 |
| `1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)` | 8 | 失敗 | 失敗 | 8 |
| `hd [7, lazy n]` | 7 | 失敗 | 失敗 | 7 |
| `n` を使う `where` の関数を、使わない引数で呼ぶ | 7 | 7 | 失敗 | 7 |

`x > 0 ? 7 : n` と、`n` を書かない例のほかは、wasm（wasmtime）でも試作が木構造の評価器と同じ値を返した。

束縛の循環と混ざる場合も確かめた。
`c = f 0 > 3 ? c : 2` と `n = div 1 0` を同じ `where` に置き、`x > 5 ? c + n : (x > 0 ? 7 : n * 2)` の `f 1` を動かすと、今は失敗し、試作は 7 を返した。

### エフェクト

次の `f` と `g` を、`resume` しないで 3 を返す handler で動かした。
`h` は、外側の handler が `resume 5` を返す中で `1 + h 1` を動かした。

```haskell
f x = x > 5 ? n : (x > 0 ? 7 : n * 2)
  where { n = perform Src.get 1 }

g x = 1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)
  where { n = perform Src.get 1 }

h x = handle (n + 1) with { Src.get a -> resume 50 }
  where { n = perform Src.get 1 }
```

| 呼び出し | 木構造の評価器 | 今 | 試作 |
| --- | --- | --- | --- |
| `f 1` | 7 | 3 | 7 |
| `g 1` | 8 | 3 | 3 |
| `1 + h 1` | 52 | 7 | 7 |

`g` と `h` は、emet の変更だけでは直らない。
mimoid の `bounce_transform_expr`（`crates/mimoid-ir/src/mcore/effects.rs:5973`）は、値が `perform` を使う `LetThunk` を、本体より先に実行する形へ変える。
このため、`h` の `perform` を、内側ではなく外側の handler が受ける。
`f` は、emet が束縛を枝の中へ移すので、この変換の影響を受けない。

### 速さ

束縛を含む関数を 300 万回呼ぶプログラムを、ネイティブの既定のビルドで 3 回ずつ動かした。
数値は実行した命令の数（G）で、同じ版の 3 回の差は 0.1% 以内だった。
プログラムは「速さの計測のプログラム」の節に置く。
「遅延だけ」はすべての束縛をサンクにした版、「遅延と判定」はそれに「実装すること」の 4 を足した版である。

| 束縛の使い方 | 今 | 遅延だけ | 遅延と判定 | 試作（枝へ移す案も足す） |
| --- | --- | --- | --- | --- |
| 二つの束縛を、三つのガードで使い分ける | 1.09 | 2.75 | 2.75 | 1.10 |
| 三つの束縛を、必ず使う | 1.20 | 1.99 | 1.20 | 1.20 |
| 重い束縛を、三回に二回だけ使う | 5.66 | 4.63 | 4.63 | 4.01 |
| 重い束縛を、`where` の関数の中の一つの枝で使う | 5.81 | 6.53 | 6.53 | 6.53 |

試作で遅くなったのは、最後の行だけである（12% 増）。
この形では、束縛を枝へ移せず、サンクを `where` の関数へ渡す。

束縛は引数のパターン変数を参照できない（[ADR 0001](0001-language-core-syntax-and-evaluation.md)）。
このため、束縛の値は定数、ほかの束縛、関数呼び出し、`perform` からなる。

### 既存のテスト

emet のテスト全件を、試作を main `e28b64a` に当てて動かした。
1,174 件のうち 1,164 件が通り、10 件が失敗した。
失敗した 10 件のうち、この ADR で変わる結果は 3 件である。

| 失敗した試験 | 件数 | 理由 | 変更なしの版 |
| --- | --- | --- | --- |
| `adr0142_i6…`、`adr0154_i4_a5…`、`adr0155_i7…` | 3 | 変換の結果を、記録と比べる | 通る |
| `tests/adr0062.rs`、`adr0072.rs`、`adr0075.rs` の試験 | 4 | 手元に libpeghs が無い | 同じく失敗する |
| `adr0037_a1…`、`adr0038_a1…`、`adr0039_i5…` | 3 | 試作のコードへの clippy の警告 | 未計測 |

最後の 3 件は、試作の警告を直した後に通った。

### golem への影響

golem の組版は、この不具合の影響を受けない。
組版は、Emet の関数を `emet_call_cbor`（`src/ffi.rs`）から木構造の評価器で実行し、mimoid を使わないためである。
golem がコンパイルしたコードを作る場所は、利用者が打つ `golem emet compile` だけである（golem `3dbb6a435` の `modules/golem-cli/app/Main.hs:765`）。
golem のリポジトリにある `extensions/*.wasm` は Rust から作られ、Emet のコードを含まない。

この ADR の変更は `src/compiler/` の中だけなので、組版の時間と命令数は変わらない（推測）。
ユーザーマニュアルの組版では測っていない。
代わりに、木構造の評価器を使う golem の `.emet` のテスト 892 件を、変更の有無で 2 回ずつ動かした。
どちらも全件が通り、ユーザー時間は、変更なしが 58.3 秒と 49.5 秒、変更ありが 48.8 秒と 51.2 秒だった。

## 比べた案

| 案 | 正しさ | 速さ | 判断 |
| --- | --- | --- | --- |
| 1. 必ず使うと分かる束縛のほかを、サンクにする | 表のうちエフェクトのほかは全て正しい | 二つ以上のガードで使い分けると 2.5 倍 | 単独では採らない |
| 2. 束縛の計算を、使う枝の中へ必ず移す | 枝を抜けた後でもう一度使う形、ラムダ、`where` の関数へ渡す形を表せない | サンクが要らない | 単独では採らない |
| 3. 2 を先に行い、移せない束縛に 1 を使う | 1 と同じ。`perform` を使う束縛の一部も直る | 一つの形で 12% 増、ほかは同じか減る | 採る |
| 4. mimoid の `StrictCycleError` をサンクに変える | 参照を評価する `Force` が emet の出力に無いので、emet の変更も要る | 1 と同じ | 採らない |
| 5. 束縛をトップレベルの CAF へ移す | 評価の回数が、呼び出しごとに一度からプログラムで一度に変わる | 未計測 | 採らない |

案 2 だけでは、`1 + (x > 0 ? 7 : n) + (x > 0 ? 0 : n)` の `n` を置く場所が無い。
両方の枝に置くと、二つの枝を通る呼び出しで二度評価する。

案 5 は、[ADR 0001](0001-language-core-syntax-and-evaluation.md) の「呼び出し単位」を変え、大きな値をプログラムの終わりまで残す。

## 実装すること

`mCore` への変換（`src/compiler/mcore.rs`、`src/compiler/mcore/lazy.rs`）を、次のように変える。

1. 束縛を `CycleMode::BlackholeAt` のサンクにする。束縛の名前への参照は、変換のときに `Force` で囲む。`where` の関数とラムダが捕まえる束縛は、囲まずにサンクのまま渡す。右辺がラムダの束縛は、今の形のままにする。
2. 循環の無い `where` では、束縛を、参照する相手が先に来る順に並べた `LetThunk` にする。循環する束縛を含む `where` と、Haskell の遅延引数が指す束縛を含む `where` では、すべての束縛を一つの `LetRec` に置き、次の 3 は行わない。
3. `LetThunk` の束縛を、使う枝の中へ移す。`If` と `Case` の条件が束縛を使わず、条件にエフェクトも無いときに、使う枝だけへ移す。使う枝が二つ以上あるときは、右辺の節（`CoreExpr` の節）の数が 24 以下なら枝ごとに写す。
4. 先に必ず使うと分かる束縛は、サンクにせず、その場で評価する。「先に」とは、失敗、エフェクト、関数呼び出し、ほかのサンクの評価のどれよりも前という意味である。この判定は、`lazy` のための `Force` を入れた後（`force_demanded_values_in` の後）に行う。引数に `lazy` のサンクが入りうるプログラムで、引数の評価を「失敗しない」と数えないためである。

3 で条件のエフェクトを除くのは、handler が `resume` を二度呼ぶと、条件の後が二度実行されるためである。
束縛を枝の中に置くと、再開のたびに評価してしまう（推測。`resume` を二度呼ぶプログラムは、調べた例ではネイティブへビルドできなかった）。

節の数の上限 24 は、試作で置いた値である。
上限を変えたときの大きさと速さは測っていない。

mimoid は、次の二か所を変える。
変え方は mimoid の ADR で決め、emet はその版へ上げる。

- **エフェクト**：`crates/mimoid-ir/src/mcore/effects.rs` の `bounce_transform_expr` で、`perform` を使う `LetThunk` を、最初の `Force` の位置で、そこで有効な handler の下で実行し、結果を覚える形にする。
- **失敗の扱い**：`crates/mimoid-ir/src/mcore/purity.rs:199` は、変数の `Force` を、失敗しない値とみなす。`k 7 (1 > 0 ? n : 0)` の引数が、このために消えると考えられる（推測）。サンクかもしれない変数の `Force` を `PartialPure` にする。

[ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md) を先に実装する。
どちらを先に入れても木構造の評価器とコンパイルしたコードは衝突しないが、「使う」の意味を [ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md) が決めるためである。

[ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md) の「移行」は、ネイティブと wasm でも遅らせるには `lazy (div 1 0)` のように式を直接書くと定める。
この ADR を入れると、`lazy n` でも遅れるので、その書き方は要らなくなる。

仕様の「評価モデル、実行段階移行、および形式検証」の `mCore` の説明を、この変換に合わせて直す。
`README.md` と `README.ja.md` の評価の説明に食い違いがあれば、同じ変更で直す。

## 実装しないこと

- 木構造の評価器の変更と、mSSA VM のコードの変更。VM も同じ `mCore` を実行するので、VM の入力は変わる。
- `lazy e`、循環する束縛が `E04102` になること、トップレベルの 0 引数束縛の変更。
- 束縛に関わらない失敗を、最適化が消すことをやめさせること。
- 束縛を呼び出しをまたいで使い回すこと。

## 評価の順と失敗

二つの ADR を入れると、束縛は、最初に名前を使う位置で評価される。
フィールドと引数は左から右へ評価するので、二つの束縛が失敗するときは、左にある束縛の失敗で止まる。

次の表は、`n = div 1 0` のときの結果である。
木構造の評価器は [ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md) の試作、ネイティブはこの ADR の試作で動かした。

| 式 | 今のネイティブ | 木構造の評価器 | ネイティブ | ネイティブ `--no-opt` |
| --- | --- | --- | --- | --- |
| `k 7 n`、`tup (7, n)`、`bx (Box 7 n)` | 7 | 失敗 | 失敗 | 失敗 |
| `hd [7, n]`、`mb (Just n)`、`hd (7 : n : [])` | 失敗 | 失敗 | 失敗 | 失敗 |
| `k 7 (lazy n)` | 7 | 7 | 7 | 7 |
| `hd [7, lazy n]`、`mb (Just (lazy n))` | 失敗 | 7 | 7 | 7 |
| `k 7 (1 > 0 ? n : 0)` | 7 | 失敗 | 7 | 失敗 |

食い違いが残る最後の行は、mimoid の「失敗の扱い」の変更で直す（未確認）。

既定のビルドで動いていたプログラムが、失敗に変わることがある。
`k 7 n` のように、使わない引数へ失敗する束縛を渡す場合である。
使わない値を渡すには、`k 7 (lazy n)` と書く。

## 不変条件

- I1: 束縛の名前を使わない呼び出しは、最適化の有無によらず、その束縛の右辺を評価しない。
- I2: 一つの呼び出しは、束縛の右辺を多くとも一度評価する。
- I3: 束縛の右辺の失敗は、その名前を最初に使う位置で起きる。それより前の失敗とエフェクトは、先に起きる。
- I4: `perform` を使う束縛でも、I1、I2、I3 が成り立ち、最初に使う位置で有効な handler が受ける。
- I5: 束縛を評価するかどうかと、その時点は、木構造の評価器、VM、ネイティブ、wasm で同じである。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| どこにも書かない、失敗する束縛 | 失敗しない | I1 |
| 一つの枝で使う束縛と、通らない枝 | 失敗しない | I1 |
| 二つの枝で使う束縛と、どちらも通らない呼び出し | 失敗しない | I1 |
| 続けて書いた二つの条件の、両方の枝で使う束縛 | 一度だけ評価する | I2 |
| 右辺の節の数が 24 と 25 の束縛 | 同じ結果になる | I2, I5 |
| `where` の関数とラムダが捕まえて使わない束縛 | 失敗しない | I1 |
| 必ず使う束縛の前にある、別の失敗 | 前にある失敗で止まる | I3 |
| 循環する束縛と同じ `where` にある、使わない失敗する束縛 | 失敗しない | I1 |
| `x + n` の `x` に、自分自身を要求する `lazy c` を渡す | `n` の失敗より先に `E04102` で止まる | I3 |
| 通らない枝だけで使う `perform` の束縛（`f 1`、`g 1`） | `perform` しない | I4 |
| 内側の handler の中で初めて使う `perform` の束縛（`h 1`） | 内側の handler が受ける | I4 |
| `lazy n = div 1 0` と書いた、使わない束縛 | 失敗しない | I1 |
| `lazy n` を置いたフィールドを読まない | 失敗しない | I1, I5 |

## 受けいれ条件

- A1: mimoid の二つの変更を入れた版で、「束縛を使わない呼び出し」「エフェクト」「評価の順と失敗」の表と境界の入力の表の各行を、木構造の評価器、ネイティブの既定と `--no-opt`、wasm で動かし、結果が一致する。handler と `div` を使わない形に書ける行は、VM でも動かす。
- A2: 「速さ」の表の上の三つのプログラムの命令数が、変更前の 1.05 倍以下である。四つ目は 1.15 倍以下である。
- A3: golem の `.emet` のテストが全て通る。

## テスト設計

- `tests/adr0189.rs` を足す。表の行を一つの配列に持ち、実行の結果を比べる。
  - `adr0189_i1_unused_binding_is_not_evaluated`
  - `adr0189_i2_binding_is_evaluated_once`
  - `adr0189_i3_failure_comes_at_the_first_use`
  - `adr0189_i4_effectful_binding_is_performed_at_the_first_use`
  - `adr0189_i5_a1_backends_agree`
- I2 の回数は、束縛の右辺で `perform` を一度行い、handler で数える。
- A2 は、`scripts/bench/` に命令数を測るスクリプトを置き、結果を `docs/benchmarks/` に記録する。CI の予算には入れない。
- A3 は、golem で emet の版を上げる PR の CI で確かめる。
- 変換の結果を記録と比べる三つの試験の記録を、書き直す。`tests/fixtures/adr0142/plain.mcor` は `EMET_ADR0142_BLESS=1` で、`tests/fixtures/adr0154/functions.tsv` は試験が表示する表で、`tests/fixtures/adr0155/unchanged.txt` は `EMET_ADR0155_RECORD=1` で書き直す。0155 の記録は、その ADR の前の版だけから書くと試験に書いてあるので、その注釈も直す。書き直す前に、違いが束縛のある関数だけにあることを確かめる。

## トレードオフ

正しさのために、`where` の関数へ渡す束縛で 12% の命令を払う。
束縛を呼び出しの外へ移す案 5 はこの費用を消せるが、評価の回数の決まりを変えるので採らない。

枝ごとに右辺を写すので、コードが大きくなることがある。
上限の 24 がこれを抑える。
計測した四つのプログラムでは、実行ファイルの大きさは「今」と「枝へ移す」で同じ 83,015 バイトだった。

mimoid の変更が入るまで、`g` と `h` の形のエフェクトは直らない。
A1 を満たすまで、この ADR を `accepted` にしない。

## 速さの計測のプログラム

四つとも、次の `loop` と `main` を後ろに付ける。

```haskell
loop :: Int -> Int -> Int
loop 0 acc = acc
loop i acc = loop (i - 1) (step acc i)

pub main :: Int
main = loop 3000000 0
```

「速さ」の表の上から順に、`step` は次のとおりである。

```haskell
step :: Int -> Int -> Int
step acc i
  | i % 3 == 0 = acc + k
  | i % 3 == 1 = acc - d
  | otherwise = acc + k - d
  where {
    k = 17 * 19 % 1009
    d = k * 2 + 1
  }
```

```haskell
step :: Int -> Int -> Int
step acc i = acc + a * b - c + i
  where {
    a = div 1000 7
    b = a + div 2000 11
    c = mod (a * b) 13
  }
```

```haskell
fib :: Int -> Int
fib n = n < 2 ? n : fib (n - 1) + fib (n - 2)

step :: Int -> Int -> Int
step acc i
  | i % 3 == 0 = acc + k
  | i % 3 == 1 = acc + 1
  | otherwise = acc + k * 2
  where { k = fib 5 }
```

```haskell
fib :: Int -> Int
fib n = n < 2 ? n : fib (n - 1) + fib (n - 2)

step :: Int -> Int -> Int
step acc i = acc + sel i + sel (i + 1)
  where {
    k = fib 5
    sel :: Int -> Int
    sel j = j % 2 == 0 ? k : j
  }
```

## 参考文献

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](0001-language-core-syntax-and-evaluation.md)
- [ADR 0134: 明示した `lazy` のサンクを、置いた場所で保ち、全バックエンドの結果をそろえる](0134-keep-explicit-lazy-thunks.md)
- [ADR 0137: `lazy` を付けた引数を、mCore を通るバックエンドでも呼び出しの時点で評価しない](0137-defer-lazy-parameters-in-mcore.md)
- [ADR 0142: Haskell の値と引数を、Haskell の評価戦略のまま境界で受け渡す](0142-follow-haskell-evaluation-at-the-boundary.md)
- [ADR 0188](0188-evaluate-where-bindings-in-fields-and-arguments.md)（提案中、`0188-evaluate-where-bindings-in-fields-and-arguments.md`）: `where` の 0 引数束縛を、フィールドと引数に置く前に評価する
- mimoid `fb775e01a6c0bed3d04fa6cf4c68834269005757` のソース
