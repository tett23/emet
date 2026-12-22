# ADR 0137: `lazy` を付けた引数を、mCore を通るバックエンドでも呼び出しの時点で評価しない

Status: superseded {"changes":[{"part":"対象の呼び出し、I4、I5","by":["docs/adr/0142-follow-haskell-evaluation-at-the-boundary.md"],"kind":"replace","note":"Haskell の関数の引数を、lazy と宣言した引数とみなす例外を足す"}],"depends":["docs/adr/0134-keep-explicit-lazy-thunks.md"]}

## 文脈

Emet は関数引数を正格に評価し、`lazy` を付けた対象だけを call-by-need で評価する（[ADR 0001](0001-language-core-syntax-and-evaluation.md) I2）。
`lazy` を付けた引数は、二つの書き方で宣言する。
一つは等式のパターンに `lazy` を付ける `k a (lazy b) = a` であり、もう一つは型に `lazy` を付ける `k :: Int -> lazy Int -> Int` である。
[仕様](../specifications.md)の関数の値の節は、`lazy` を付けた引数のパターンを遅延評価すると定めている。
[ADR 0134](0134-keep-explicit-lazy-thunks.md) は、`lazy e` のサンクを置いた場所で保ち、要求されるまで評価しないことを、四つのバックエンド（木構造の評価器、組み込みの mSSA VM、mimoid によるネイティブ、wasm）でそろえると決めた。

しかし、mCore への変換は、引数に付けた `lazy` を読まない。
そのため、mCore を通る三つのバックエンド（mSSA VM、ネイティブ、wasm）は、`lazy` を付けた引数をその場で評価する。
木構造の評価器だけが、呼び出し先の宣言を見て引数をサンクにする。
その結果、`k a (lazy b) = a; y = k 5 y` は、木構造の評価器では 5 を返し、mSSA VM では `E04102` になり、ネイティブでは止まらず、wasm ではトラップする。
emet PR 197（`impl/adr-0135` ブランチ）の `tests/adr0135.rs:361-366` は、この行を mSSA VM の比較から外している。

この ADR は、呼び出し先が `lazy` と宣言した引数を、mCore への変換で呼び出し側の `lazy e` と同じサンクにすると決める。
これにより、四つのバックエンドの結果を、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の意味にそろえる。

## 調査した事項

調査は 2026-12-22 に、emet の `impl/adr-0135` ブランチ（`3f1b6f9`、[ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0135](0135-diagnose-non-productive-cycles.md) の実装を含む）のデバッグビルド、peg-hs `758ba17`、mimoid `d05d60e8`、wasmtime 50.0.1、aarch64-apple-darwin で行った。
木構造の評価器は `emet::eval::compile_and_eval` で、mSSA VM は `emet::compiler::compile_and_run_compiled` で動かした（`tests/adr0135.rs:76-89` と同じ呼び出し）。
ネイティブと wasm は `emet build --emit exe --target aarch64-apple-darwin` と `emet build --emit wasm --target wasm32-wasip1` で作り、10 秒の時間制限で実行した。
表のソースは、型注釈と補助の関数を省いて書いている。
実際のソースは、各束縛に型注釈（型注釈の行を書いた二行目を除き `k :: Int -> Int -> Int`、`y :: Int`、`pub main :: Int` など）を付け、`boom` を `boom :: Int -> Int` と `boom n = boom (n + 1)` で定義した。
一行目は `tests/adr0135.rs:337` の `lazy_parameter` の行と同じソースである。
全てのソースは `emet check` を診断なしで通った。
この ADR が引く `file:line` は、全て `impl/adr-0135` の `3f1b6f9` のものである。
`main`（`ea7e026`）には `src/compiler/mcore/lazy.rs`、`src/typesys/cycles.rs`、`tests/adr0135.rs` が無く、`src/eval.rs` と `src/compiler/mcore.rs` の行番号も異なる。

| ソース（`main` の値を出力する） | 木構造の評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- |
| `k a (lazy b) = a; y = k 5 y; main = y` | 5 | `E04102` | 止まらない（10 秒で終了、rc 142） | トラップ（"out of bounds memory access"、rc 134） |
| `k :: Int -> lazy Int -> Int; k a b = a; y = k 5 y; main = y` | 5 | `E04102` | 止まらない（rc 142） | トラップ（同上） |
| `k a (lazy b) = a; boom n = boom (n + 1); main = k 7 (boom 0)` | 7 | `E04100`（評価の段数の上限） | 止まらない（rc 142） | 止まらない（rc 142） |
| `k a (lazy b) = a; main = k 7 (1 % 0)` | 7 | `E04103`（0 による除算） | 7 | トラップ（"integer divide by zero"、rc 134） |
| 対照 `k a b = a; z = k 5 (lazy z); main = z` | 5 | 5 | 5 | 5 |
| 対照 `k a (lazy b) = a + b; main = k 1 2` | 3 | 3 | 3 | 3 |

二つの対照の行から、次のことが分かる。
呼び出し側で `lazy` を書いた引数は、四つのバックエンドで要求されるまで評価されない。
`lazy` を付けた引数を本体で使う関数は、四つのバックエンドで同じ値を返す。
したがって、食い違いは、呼び出し先の宣言だけで引数を遅延させる場合に限られる。
`k 7 (1 % 0)` のネイティブが 7 を返す理由は調べていない（推測では、使われない引数の除算が最適化で消えたか、aarch64 の除算命令が 0 による除算でトラップしないためである）。

木構造の評価器は、呼び出し先の宣言から引数ごとの `lazy_params` を作り、呼び出しの時点で引数をサンクにする。
`src/eval.rs:2333-2342` は、トップレベルの関数について、型の `lazy` とパターンの `lazy` の両方から `lazy_params` を作る。
`src/eval.rs:2706-2712` は、`where` の関数について、パターンの `lazy` だけから `lazy_params` を作る。
ラムダは、`src/eval.rs:2968-2971` でパターンの `lazy` だけを記録する。
`src/eval.rs:7989-8005` は、`lazy_params` が真の引数を評価せず、`ResolvedThunk::lazy(arg_expr, env)` のサンクとして渡す。

一方、mCore への変換は、引数の宣言の `lazy` を捨てる。
`src/compiler/mcore.rs:2427-2429` は、`Pattern::Lazy(inner)` を `inner` の照合として変換し、`lazy` を落とす。
`src/compiler/mcore.rs:3982-3985` の `lower_app_chain` は、呼び出し先を問わず、全ての引数を `lower_spanned_expr` で正格な式にする。
`CoreFunc`（`src/compiler/mcore.rs:424-431`）は引数の名前だけを持ち、引数が `lazy` かを持たない。
`emet build --no-opt --dump-mcore` で一行目のソースを変換すると、`k` は `Let { name: "b", value: Var("_arg_1"), ... }` になり、`y` の本体の呼び出しは `App { func: "k", args: [IntLit(5), App { func: "y__direct", ... }] }` になる。
対照の `k 5 (lazy z)` は、`App { func: "k", args: [IntLit(5), LetThunk { name: "_lazy_0", cycle_mode: Blackhole, ... }] }` になる。

mSSA VM と mimoid は、受け取った mCore を正しく実行している。
mSSA VM は、型注釈が値の型であるトップレベルの `y`（`y :: Int`）を CAF のセルで評価し（`src/compiler/mssa.rs:1455-1461`）、評価中の `y` を再び要求すると `src/compiler/mssa.rs:1469-1475` で `E04102` を返す。
ネイティブと wasm は、トップレベルの 0 引数束縛を参照ごとに評価する（[仕様](../specifications.md)の評価モデルの節）。
そのため、正格な引数の `y` は `y` を呼び続け、ネイティブは止まらず、wasm は線形メモリの範囲外アクセスで止まる。
これらの振る舞いは、引数が正格である限り [ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0135](0135-diagnose-non-productive-cycles.md) のとおりである。
したがって、原因は mCore への変換にあり、mSSA VM と mimoid には無い。

静的な検査は、引数の宣言の `lazy` を読んでいる。
`src/typesys/cycles.rs:133-158` は、型の `lazy` とパターンの `lazy` から引数ごとの遅延を求め、`src/typesys/cycles.rs:280-291` は、遅延する引数に渡す式から循環の辺を作らない。
`impl/adr-0135` の[仕様](../specifications.md)の評価モデルの節も、同じモジュールの関数の `lazy` を付けた引数に渡す式は辺を作らないと書いている。
ただし、[ADR 0135](0135-diagnose-non-productive-cycles.md) の本文は、関数適用の引数を辺を作る位置に挙げ、`lazy` と宣言した引数を例外に挙げていない。
この例外は、実装と仕様にだけある。
このため、`y = k 5 y` は `E02126` にならず、実行時に初めて食い違う。

## 実装すること

### 呼び出し側でサンクにする

mCore への変換は、呼び出し先が `lazy` と宣言した引数を、呼び出し側で `lazy e` と書いた場合と同じ形に変換する。
具体的には、`lower_app_chain` は、引数 i の式を `Expr::Lazy` の変換（`src/compiler/mcore.rs:3315-3326`）と同じ `Blackhole` の `LetThunk` にし、`keeps_lazy_thunks` を立てる。
この形にすれば、[ADR 0134](0134-keep-explicit-lazy-thunks.md) で入れた `force_demanded_values_in`（`src/compiler/mcore/lazy.rs:144-195`）が、呼び出し先の本体で値を要求する箇所を `Force` で囲む。

引数 i が `lazy` であるとは、呼び出し先が次のどちらかを満たすことである。

- トップレベルの関数の型注釈で、i 番目の引数の型が `lazy T` である。
- いずれかの等式の i 番目のパターンが `lazy p` である。

この定義は、木構造の評価器（`src/eval.rs:2333-2342`、`src/eval.rs:2706-2712`、import したモジュールの関数は `src/eval.rs:2031-2041`）の定義と同じである。
変換は、この判定を一か所の関数にまとめ、トップレベルの関数と `where` の関数の両方に使う。

### 対象の呼び出し

対象は、変換の時点で呼び出し先の名前が決まる呼び出しである。
すなわち、トップレベルの関数と `where` の関数の、全ての引数を渡す呼び出しと、一部の引数を渡す呼び出しである。
一部の引数を渡す呼び出しでは、渡した引数のうち `lazy` の位置にあるものをサンクにする。

### 静的な検査の辺を変える

この ADR は、[ADR 0135](0135-diagnose-non-productive-cycles.md) の「静的な検査」の節のうち、辺を作る位置を変える。
同じ節は関数適用の引数を正格な位置に挙げているが、呼び出し先が `lazy` と宣言した引数に渡す式は辺を作らないことにする。
`lazy` と宣言した引数の定義は、上の「呼び出し側でサンクにする」の定義と同じとし、静的な検査と mCore への変換は同じ一つの判定の関数を使う。
この変更により、静的な検査が辺を作らない引数と、実行時に評価を遅らせる引数が一致する。

`where` の関数の型注釈に書いた `lazy T` は、この定義に入らない。
そのため、静的な検査はこれを読まなくなり（今の `src/typesys/cycles.rs:193-202` を消す）、その引数に渡す式から辺を作る。
実行時に遅延しない引数を検査だけが遅延とみなすと、検査を通った循環が実行時に初めて見つかるためである。

[ADR 0135](0135-diagnose-non-productive-cycles.md) のステータスには、この ADR の採択の時点で、「静的な検査」の節をこの ADR が変えたことを記録する。

### 仕様と README

[仕様](../specifications.md)の評価モデルの節に、mCore への変換が呼び出し先の `lazy` の引数を呼び出し側でサンクにすることを書き、この ADR へリンクする。
`README.md` と `README.ja.md` に `lazy` の引数の記述があれば、同じ内容に合わせる。

## 実装しないこと

呼び出し先が変換の時点で決まらない呼び出し（関数を値として受け取った引数の呼び出し、クロージャの呼び出し）は扱わない。
部分適用を名前に束縛して後から残りの引数を渡す呼び出し（`g = k 5; main = g (boom 0)`）と、`lazy` のパターンを持つラムダの呼び出しも、呼び出し先が `g` やラムダの値であり、`k` の宣言を変換の時点で読めないため、これに含まれる。
木構造の評価器は、この場合も実行時の `PartialFn` の `lazy_params` で引数を遅延させる（`src/eval.rs:7989-7997`）。
mSSA VM、ネイティブ、wasm でこの場合がどう振る舞うかは未確認である。
これを扱うには、クロージャの値に引数の遅延の情報を持たせる必要があり、mimoid の値の表現に及ぶため、別の ADR で扱う。

`where` の関数の型注釈に書いた `lazy T` は、木構造の評価器も読まないため、この ADR でも引数の遅延に使わない。
静的な検査の側の扱いは、「静的な検査の辺を変える」で決めたとおりである。
型の `lazy T` を型検査で `T` と区別することは扱わない。
mSSA VM と mimoid の変更は行わない。
ネイティブと wasm のトップレベルの 0 引数束縛を CAF にすることは、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の範囲であり、この ADR では変えない。

## 型とデータ構造

`CoreFunc` と `CoreExpr` は変えない。
呼び出し側のサンクは、既存の `CoreExpr::LetThunk { cycle_mode: CycleMode::Blackhole, .. }` と `_lazy_` の名前の接頭辞（`src/compiler/mcore/lazy.rs:14-23`）で表す。
変換の文脈 `LowerCtx` に、関数の名前から引数ごとの遅延（`Vec<bool>`）への表を足す（推測。実装時に既存の表へ足せるならそちらを選ぶ）。

## 不変条件

- I1: 呼び出し先の名前が変換の時点で決まる呼び出しで、`lazy` と宣言した引数の式は、呼び出し先が値を要求しない限り、四つのバックエンドのどれでも評価されない。
- I2: `lazy` と宣言した引数を受け取る呼び出し `f e` の結果は、四つのバックエンドで、同じ引数を `f (lazy e)` と書いた場合の結果と同じ値か同じ診断のコード（ネイティブと wasm では同じトラップ）になる。
- I3: `lazy` と宣言した引数の式は、呼び出し先が何度要求しても一つの呼び出しで高々一回評価される。
- I4: 型にもパターンにも `lazy` の引数を持たない関数への呼び出しの mCore は、変更の前後で同じである。
- I5: 静的な検査が辺を作らない関数適用の引数は、呼び出し先が `lazy` と宣言した引数と一致する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `k a (lazy b) = a; y = k 5 y; main = y` | 5 | I1, I2 |
| `k :: Int -> lazy Int -> Int; k a b = a; y = k 5 y; main = y` | 5 | I1, I2 |
| `k a (lazy b) = a; boom n = boom (n + 1); main = k 7 (boom 0)` | 7 | I1 |
| `k a (lazy b) = a; main = k 7 (1 % 0)` | 7 | I1 |
| `k a (lazy b) = a + b; main = k 1 2` | 3 | I2 |
| `k a (lazy b) = b + b; mark n = n; main = k 1 (mark 21)` | 42、`mark` の呼び出しは一回 | I3 |
| `lazy` の位置まで一部の引数を渡す `k2 (lazy b) a = a; g = k2 (boom 0); main = g 5` | 5 | I1 |
| `where` の関数 `h a (lazy b) = a` を `h 5 (boom 0)` で呼ぶ | 5 | I1 |
| `lazy` の引数を持たない `k a b = a; main = k 5 6` | 5、mCore は変更前と同じ | I4 |
| `where` の関数 `h :: Int -> lazy Int -> Int; h a b = a` で `y = h 5 y` | `E02126` | I5 |

表の入力も、調査した事項の表と同じく型注釈を省いて書いている。

## 受けいれ条件

- A1: 境界の表の全ての入力について、木構造の評価器、mSSA VM、ネイティブ、wasm の結果を並べる差分試験があり、全てが期待と一致する。ネイティブと wasm の各実行は 10 秒以内に終わる。
- A2: `tests/adr0135.rs:361-366` の `lazy_parameter` の行を mSSA VM の比較から外す条件を消し、その試験が通る。
- A3: 既存の試験（`tests/adr0001.rs` の `keepFirst`、`tests/adr0041.rs` の `lazyChoose`、`tests/adr0134.rs`、`tests/adr0135.rs`）が変更なしに通る。ただし A2 で消す条件を除く。
- A4: [仕様](../specifications.md)の評価モデルの節に、`lazy` の引数の変換を書き、この ADR へリンクする。

## テスト設計

試験は `tests/adr0137.rs` に置き、`tests/adr0134.rs` と同じく自作の補助関数でネイティブと wasm を動かす。
`adr0137_i1_lazy_parameter_not_evaluated_at_call`、`adr0137_i2_declared_lazy_matches_call_site_lazy`、`adr0137_i3_lazy_parameter_evaluated_once`、`adr0137_i4_strict_calls_unchanged`、`adr0137_i5_cycle_check_matches_lazy_parameters` を作る。
I5 は、境界の表の I5 の行を `emet check` に通して `E02126` を確かめ、I1 の行が `E02126` にならないことも確かめる。
I3 は、木構造の評価器では `tests/adr0134.rs:234-254` の `profile_calls` と同じくプロファイラで `mark` の呼び出しの回数を数え、mSSA VM、ネイティブ、wasm では値だけを比べる。
mSSA VM はプロファイルを記録しない（`src/compiler/mssa.rs:1322` の `profile: None`）ため、回数を数えるには VM を変える必要があり、この ADR の範囲を超える。
I4 は、`lazy` の引数を持たないソースの `--dump-mcore` の出力を、変更前に記録したものと比べる。
差分試験 `adr0137_a1_backend_agreement` は、境界の表の各入力を四つのバックエンドで動かし、結果か診断のコードを比べる。

## トレードオフ

呼び出し側でサンクにする方式では、呼び出し先の名前が決まらない呼び出しを扱えない。
その代わり、mSSA VM と mimoid を変えずに、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の `lazy e` の変換と `Force` の挿入をそのまま使える。

退けた案は、呼び出し先で引数を受け取ってからサンクにする方式である。
この方式では、呼び出し側が引数をすでに評価しているため、遅延にならない。

もう一つの退けた案は、`CoreFunc` に引数ごとの遅延を持たせ、mSSA VM と mimoid が呼び出しの時点でサンクを作る方式である。
この方式はクロージャの呼び出しにも広げられるが、mCore の形式と mimoid の両方を変えるため、この ADR の範囲を超える。

## 参考文献

- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [ADR 0135](0135-diagnose-non-productive-cycles.md)
- [仕様](../specifications.md)
