# ADR 0135: 生産的でない循環を静的に診断し、実行時の `E04102` を全バックエンドでそろえる

Status: superseded {"changes":[{"part":"実装すること / 静的な検査","by":["docs/adr/0137-defer-lazy-parameters-in-mcore.md"],"kind":"replace","note":"Arguments passed to parameters the callee declares lazy (top-level type lazy T or pattern lazy p) do not create cycle edges; where-function type annotations no longer exempt arguments."},{"part":"実装すること / 静的な検査","by":["docs/adr/0142-follow-haskell-evaluation-at-the-boundary.md"],"kind":"replace","note":"Haskell の関数へ渡し、評価を遅らせる引数からは、循環の検査の辺を作らない"}],"depends":["docs/adr/0134-keep-explicit-lazy-thunks.md"]}

## 文脈

Emet は [ADR 0001](0001-language-core-syntax-and-evaluation.md) のとおり、関数引数と構築子のフィールドを正格に評価し、`lazy` を付けた式だけを遅延させる。
[ADR 0134](0134-keep-explicit-lazy-thunks.md) は、`lazy e` をメモ化したサンクのまま構築子のフィールド、引数、束縛に保ち、トップレベルの 0 引数束縛を CAF にする。
その上で、自分の値を作り終える前に自分を再び要求する束縛（この ADR では生産的でない循環と呼ぶ）は、実行時の `E04102` のままとしている。
例は `x = x + 1`、`xs = xs`、`xs = tail xs`、`a = b; b = a`、`lazy` を付けない `xs = 1 : xs` である。
`xs = 1 : xs` は、自分への参照を `xs = 1 : lazy xs` と `lazy` で包めば書ける。

しかし、今の実装では、この種の誤りの報告がバックエンドごとに違い、どれも書いた人の役に立たない。
木構造の評価器は `where` の循環を実行してはじめて止め、トップレベルの循環は深さの上限か時間切れになる。
mimoid の AOT は、`where` の循環をソースの位置のない `E09008` でビルド時に拒み、トップレベルの循環では止まらないか、トラップする。
`emet check` は、どの循環も報告しない。

この ADR は、値を一つも作らないことが変換時に確かな循環を、型検査と同じ段で `E02126` として報告すると決める。
あわせて、静的な検査で見つけられない循環は、四つのバックエンドの全てで実行時の `E04102` とし、束縛の名前と位置を示すと決める。
番号 0135 と診断コード `E02126` は仮である。

## 調査した事項

調査は 2026-12-21 に、emet の main `36e0147` のリリースビルドと mimoid `d05d60e8` で行った。

| ソース | 木構造の評価器 | ネイティブ（aarch64-apple-darwin） | wasm32-wasip1 |
| --- | --- | --- | --- |
| `where { loop = loop }`、`lazy x = y; lazy y = x` | `E04102`（`tests/adr0001.rs:273-307`） | 未確認 | 未確認 |
| `where { x = x + 1 }`、`where { xs = tl xs }` | 未確認 | ビルド時に `error[E09008]: unbound variable 'x' in cyclic binding --> <mimoid>:1:1` | ネイティブと同じ |
| トップレベル `x = x + 1` | 未確認 | ビルドは通り、実行が止まらない（10 秒で終了、rc 142） | トラップ（"failed to invoke command default"、wasmtime rc 134） |
| トップレベル `xs = 1 : xs` | "non-tail call depth limit exceeded" | 未確認 | 未確認 |
| トップレベル `xs = 1 : lazy xs` | テストの時間切れ 15000 ms | 未確認 | 未確認 |

木構造の評価器の `E04102` の文面は "cyclic evaluation detected in `where` or `lazy` thunk" であり（`src/eval.rs:5260-5266`）、束縛の名前も位置も含まない。
組み込みの mSSA VM の force は、`Busy` と `Uninit` のどちらでも `E04102` を返す（`src/compiler/mssa.rs:1425-1439`）。これはコードを読んで確かめたもので、動かしてはいない。

mimoid の変換時のエラーは、`Validation`、`Lowering`、`Backend` のどれでも `E09008` に写される（`src/compiler/mod.rs:292-300`）。
そのため、上の `E09008` はソースの位置を持たず、`<mimoid>:1:1` を指す。
上の表の三つのソース（`where { x = x + 1 }`、`where { xs = tl xs }`、トップレベル `x = x + 1`）に対し、`emet check` は診断を出さずに終わった。

診断コードの使用状況は、`src` と `docs` を `rg` で調べた。
`02` 帯の最大は `E02125`、`07` 帯は `E07100` から `E07103`、`09` 帯は `E09014` までである。
[仕様](../specifications.md)の先頭 2 桁の表も、`02` 帯を `E02101` から `E02125` としている。
[ADR 0093](0093-diagnostic-code-prefix-allocation.md) は `02` 帯をスコープと型検査に、`03` 帯の `E03001` を循環インポートに割り当てている。

## 実装すること

### 静的な検査

型検査を行う全ての経路（`emet check`、`build`、`test`、LSP）で、0 引数束縛の間の循環を検査する。
検査の対象は、一つのモジュールのトップレベルの 0 引数束縛と、各 `where` の 0 引数束縛（`lazy` を付けた束縛を含む）である。
モジュールの間の循環インポートは `E03001` で拒まれるため、トップレベルの束縛の循環は一つのモジュールの中で閉じる。このため、検査はモジュールごとに行えば足りる。
`where` の束縛から外側の `where` やトップレベルの束縛への参照も、同じグラフの辺として扱う。

グラフの辺 `a → b` は、`a` の右辺を WHNF まで評価すると必ず `b` を要求するときに引く。
必ず要求する位置（正格な位置）は次のとおりである。

- 右辺の全体。
- 正格な演算子（算術、比較）の被演算子、`&&` と `||` の左辺、三項演算子 `c ? t : f` の条件。
- 関数適用の引数と、適用される関数の位置。
- 構築子のフィールド（`:`、リストリテラル、タプル、データ構築子、レコード）。
- `case` の対象と、最初のガードの条件。
- 正格な位置の中の正格な位置。括弧の中は外と同じ扱いとする。

次の位置は辺を作らない。

- `lazy e` の `e` と、ラムダの本体。
- `case` の枝、二番目以降のガード、ガードの右辺、三項演算子の二つの枝、`&&` と `||` の右辺。
- 呼び出した関数の本体の中の参照。手続きをまたぐ正格性の解析は行わない。

束縛に付けた `lazy`（`lazy xs = 1 : xs` など）は、束縛を要求されるまで評価しないだけであり、その右辺から出る辺を切らない。

辺だけでできた循環は、コンパイル時のエラー `E02126` とする。
診断は、強連結成分ごとに一つ出す。主な位置は、成分の中でソースの最も前にある束縛の名前とし、そこから辺をたどって戻る最短の経路を `x -> x` や `a -> b -> a` の形で示す。経路の各束縛の位置を、補助の位置として添える。
経路の辺が構築子のフィールドを通るときは、その参照を `lazy` で包む修正の候補（`1 : lazy xs` など）を help として示す。
参照されない束縛の循環もエラーとする。理由はトレードオフの節に書く。

### 実行時の検出

静的な検査で見つからない循環（条件つきの経路や、関数の本体を通る経路）は、実行時に検出する。
四つのバックエンドは、評価中（`Busy`）のサンクまたは CAF を再び要求したとき、`E04102` を返す。
`E04102` の文面は、分かるときは束縛の名前とソースの位置を含める。分からないときは今の文面を保つ。

mimoid の AOT は、静的な検査が証明しない循環をビルド時に拒んではならない。
こうした循環は、ブラックホール（評価中の印）を持つサンクとして変換し、実行時に `E04102` とする。
トップレベルの循環は、[ADR 0134](0134-keep-explicit-lazy-thunks.md) の CAF のブラックホールで `E04102` とし、止まらないこともトラップすることもあってはならない。
これには mimoid 側の変更が要り、mimoid の ADR を立てて同期する必要がある（推測。`try_lower_cyclic_thunk` の外の mimoid の内部は調べていない）。

### 診断の登録と文書

`E02126` を `BUILTIN_ENTRIES` に登録し、`emet explain E02126` で説明を出す。
[仕様](../specifications.md)の「診断コードと CLI」の節（`02` 帯の範囲を `E02126` までに改める）と「評価モデル、実行段階移行、および形式検証」の節を、実装と同じ変更で直す。
コミット済みの [ADR 0093](0093-diagnostic-code-prefix-allocation.md) の表は変えず、仕様の表で範囲を示す。

## 実装しないこと

循環でない発散（無限リストの `length`、`boom n = boom (n + 1)` など）は検出しない。既存の評価ステップと深さの上限に任せる。
手続きをまたぐ正格性の解析と、条件の値に基づく枝の絞り込みは行わない。
`E02126` を警告にする設定は設けない。

## CLI の呼び出しとヘルプ

新しいオプションは足さない。`emet check main.emet` の出力は、例えば次の形にする。

```text
error[E02126]: non-productive cycle: `xs -> xs`
 --> main.emet:3:3
  |
3 |   xs = 1 : xs
  |   ^^       -- `xs` is demanded here while `xs` is being evaluated
  |
  = help: delay the reference with `lazy`: `1 : lazy xs`
```

`emet explain E02126` は次の文面を出す。

```text
E02126: Non-productive binding cycle
Cause: A 0-arity binding certainly demands itself, directly or through other 0-arity bindings, before producing a value
Explanation: The binding can never produce a value; evaluating it always fails with E04102 or an earlier error. Delay the reference with `lazy` (for example `1 : lazy xs`) or put it inside a lambda (Emet ADR 0135).
Example: xs = 1 : xs
```

## 不変条件

- I1: `E02126` を受けた束縛は、要求されたときに値を返して終わることがない（`E04102`、それより前の別のエラー、または発散で終わる）。
- I2: `x = x + 1`、`xs = xs`、`xs = tail xs`、`a = b; b = a`、`xs = 1 : xs`、`lazy xs = 1 : xs` は、`where` とトップレベルのどちらでも `E02126` を受ける。
- I3: 辺を作らない位置（`lazy e`、ラムダの本体）を通る循環（`xs = 1 : lazy xs`、`xs = 1 : lazy ys; ys = 2 : lazy xs`、`xs = lazy xs` など）は `E02126` を受けない。
- I4: 条件つきの循環 `x = c ? 1 : x` は `E02126` を受けず、偽の枝を通るときだけ実行時に `E04102` になる。
- I5: `E02126` を受けない循環は、四つのバックエンドで実行時の `E04102` になり、停止しないこと、トラップ、ビルド時の `E09008` はない。
- I6: `E02126` の診断は循環の経路を `->` でつないで示し、経路の各束縛のソースの位置を含む。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 自己循環 `where { x = x + 1 }` | `E02126`、経路 `x -> x` | I1, I2, I6 |
| 二つの束縛 `where { a = b; b = a }` | `E02126`、経路 `a -> b -> a` | I1, I2, I6 |
| 関数の引数 `where { xs = tail xs }` | `E02126` | I1, I2 |
| 構築子のフィールドを通る `xs = 1 : xs` | `E02126`、help に `1 : lazy xs` | I1, I2, I6 |
| 束縛に `lazy` を付けた `lazy xs = 1 : xs` | `E02126` | I1, I2 |
| フィールドを `lazy` で包む `xs = 1 : lazy xs` | 診断なし、`take 3 xs` は `[1,1,1]` | I3 |
| 相互の `xs = 1 : lazy ys; ys = 2 : lazy xs` | 診断なし、`take 4 xs` は `[1,2,1,2]` | I3 |
| ラムダを通る `f = \n -> f n` | 診断なし | I3 |
| `lazy` を通る `xs = lazy xs` | 診断なし、要求すると実行時に `E04102` | I3, I5 |
| 条件つき `x = c ? 1 : x` | 診断なし、`c` が偽のときだけ `E04102` | I4, I5 |
| 関数の本体を通る `x = f 1` と `f n = x + n` | 診断なし、実行時に `E04102` | I5 |
| 参照されない `where { x = x + 1 }` | `E02126` | I1, I2 |
| トップレベル `x = x + 1` | `E02126` | I2, I6 |
| `where` とトップレベルをまたぐ `x = y where { y = x + 1 }` | `E02126`、経路 `x -> y -> x` | I2, I6 |

## 受けいれ条件

- A1: 境界の表の各入力で、`emet check`、`build`、`test`、LSP の診断が表のとおりになる。
- A2: 境界の表で実行時に `E04102` となる入力が、木構造の評価器、mSSA VM、ネイティブ、wasm の全てで、10 秒以内に `E04102` で終わる。
- A3: 実行時の `E04102` の文面が、木構造の評価器で束縛の名前と位置を含む。
- A4: `emet explain E02126` が上の文面を出し、仕様の二つの節が同じ変更で直っている。

## テスト設計

静的な検査の試験は `tests/adr0135.rs` に置き、`adr0135_i1_i2_flagged_cycles`、`adr0135_i3_productive_definitions_not_flagged`、`adr0135_i4_conditional_cycle_runtime_only`、`adr0135_i6_cycle_path_and_spans` を作る。
バックエンドの差分試験は `adr0135_i5_a2_backend_runtime_e04102` とし、ネイティブと wasm の各実行に 10 秒の時間制限を付ける。
LSP は `adr0135_a1_lsp_reports_e02126`、文面は `adr0135_a3_e04102_names_binding` と `adr0135_a4_explain_e02126` で確かめる。

`tests/adr0001.rs:273-307` の `where { loop = loop }` と `lazy x = y; lazy y = x`、および [ADR 0134](0134-keep-explicit-lazy-thunks.md) の生産的でない循環の試験の入力は、型検査を通る経路で動くなら `E04102` の代わりに `E02126` を受ける（推測。どの試験が型検査を通るかは確かめていない）。
その場合は、期待を `E02126` に改め、テストの名前をこの ADR の番号に付け直す。実行時の `E04102` は、静的な検査が見つけない入力で確かめ直す。

## トレードオフ

静的な検査は健全だが完全ではない。
確かな辺だけを使うため、誤って拒むことはないが、条件つきの経路と関数の本体を通る循環は実行時まで残る。
完全な検出は停止性の判定を含むため、この線引きは避けられない。

警告ではなくエラーにする理由は、`E02126` を受けた束縛が値を返すことがないからである（I1）。
参照されない束縛の循環もエラーとする。緩く書けるようにすると、後で参照を足したときなど、予期しない時点で誤りが表に出るためである。また、参照の有無で診断を変えると、使う側の変更で別の場所にエラーが現れる。また、ネイティブと wasm は今でも `where` の循環をビルド時に拒んでいる。
一方で、エラーにすると、木構造の評価器で動いていた、参照されない循環を持つプログラムが拒まれるようになる。

手続きをまたぐ正格性の解析は退けた。
解析は検出できる循環を増やすが、関数ごとの正格性の要約と、高階関数と型クラスの扱いが要る。
診断の位置も関数の本体の中に広がり、経路の説明が長くなる。

検査の費用は、0 引数束縛の数と右辺の大きさに比例する一回のグラフの走査と、強連結成分の分解である。
型検査の時間に比べて小さいと見込む（推測。測っていない）。

実行時の検出だけにする案は退けた。
今のネイティブは止まらず、wasm はトラップし、`where` の循環は位置のない `E09008` になる。
実行時の検出をそろえても、誤りを知るのが実行時に遅れ、`emet check` と LSP では見えない。

## 参考文献

- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0005](0005-diagnostic-principles-and-explain.md)
- [ADR 0081](0081-release-busy-thunks-dropped-by-handlers.md)
- [ADR 0093](0093-diagnostic-code-prefix-allocation.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [仕様](../specifications.md)
