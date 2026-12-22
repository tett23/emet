# ADR 0136: mCore への変換で、局所の定義の優先、ガードの外れ、Foldable のメソッドを直し、未解決の組み込みを 0 にしない

Status: superseded-pending {"changes":[{"part":"未解決の組み込みをビルド時に拒む","by":["docs/adr/0144-lower-int-and-nat-to-exact-integers.md"],"kind":"replace","note":"「演算」の表にある整数の組み込みは、拒まずに計算する"},{"part":"未解決の組み込みをビルド時に拒む","by":["docs/adr/0156-use-standard-class-instances-everywhere.md"],"kind":"supplement","note":"選んだ組み込みのメソッドに実装も Emet の本体も無ければ、emet が位置を示す E09008 で拒む"}],"depends":["https://github.com/tett23/mimoid/blob/main/docs/adr/0163-reject-unknown-builtins-and-abort-on-match-failure.md"]}

## 文脈

Emet のプログラムは、木構造の評価器、組み込みの mSSA VM、mimoid のネイティブ（`emet build --emit exe`）、mimoid の wasm（`--emit wasm`）の四つのバックエンドで動く。
後の三つは、[ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md) の mCore への変換を共有し、ネイティブと wasm は [ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md) のとおり mimoid でコードを作る。
四つのバックエンドは、同じプログラムに同じ値を返さなければならない。

しかし、今の main では、有限のリストに対する標準の `sum`、`take`、`drop`、`foldl`、`foldl'`、`foldr` が、ネイティブと wasm で誤った値を返す。
たとえば `List.sum [1, 2, 4]` は、木構造の評価器では `7` だが、ネイティブと wasm では `0` になる。
mSSA VM は同じプログラムを `E02102` か `E04105` で拒む。
ネイティブと wasm は誤りを報告せずに `0` を返すため、利用者は誤りに気づけない。
[ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0135](0135-diagnose-non-productive-cycles.md) の試験は、この誤りを避けるために、標準ライブラリを使わずに自前のリストの関数を書いている（impl/adr-0135 の `tests/adr0134.rs:17-18`、`tests/adr0135.rs:21-22`）。

調べた結果、原因は emet の mCore への変換にある三つの誤りと、emet と mimoid が未解決の組み込みの呼び出しを黙って `0` にする振る舞いである。
この ADR は、三つの誤りを emet で直し、未解決の組み込みをビルド時に拒むと決める。
番号 0136 は仮である。

## 調査した事項

調査は 2026-12-22 に、emet の origin/main `ea7e026`（コードは `e8d33d3` と同じで、差は [ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0135](0135-diagnose-non-productive-cycles.md) の文書だけ）と、ブランチ impl/adr-0135 `3f1b6f9` のデバッグビルドで行った。
mimoid は emet が固定している `d05d60e8` である。
ネイティブは aarch64-apple-darwin、wasm は wasm32-wasip1 を wasmtime 50.0.1 で動かした。
木構造の評価器と mSSA VM は、ライブラリの `emet::eval::compile_and_eval` と `emet::compiler::compile_and_run_compiled` を呼ぶ小さなプログラムで動かした。
木構造の評価器の値は、`emet repl` でも同じだった。
ただし、repl は `List.foldl'` の行に何も出力しなかった。

次の表の値は、main と impl/adr-0135 で全て同じだった。
`xs` は `[1, 2, 4]`、`enc` はリストを整数に写す自前の関数（`enc [] = 0`、`enc (x : r) = (x + 1) + 37 * enc r`）、`sub a b = a - b`、`add a b = a + b`、`inc a = a + 1` である。

| `main` の式 | 木構造の評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- |
| `List.sum xs` | 7 | `E02102` | 0 | 0 |
| `enc (List.take 2 xs)` | 113 | `E04105` | SIGSEGV（rc 139） | 0 |
| `enc (List.drop 1 xs)` | 188 | `E04105` | SIGSEGV（rc 139） | 0 |
| `List.foldl sub 0 xs` | -7 | `E02102` | 0 | 0 |
| `List.foldl' add 0 xs` | 7 | `E02102` | 0 | 0 |
| `List.foldr sub 0 xs` | 3 | `E02102` | 1 | 1 |
| `List.length xs` | 3 | 3 | 3 | 3 |
| `enc (List.map inc xs)` | 8365 | 8365 | 8365 | 8365 |
| `enc xs` | 6958 | 6958 | 6958 | 6958 |

標準ライブラリを使わない次の三つのプログラムも、同じ形で誤った。
ネイティブと wasm は、利用者の `foldr` と `g` を impl/adr-0135 で、`case` を main で動かした。
mSSA VM と木構造の評価器は、利用者の `foldr` と `g` を main と impl/adr-0135 の両方で（値は同じ）、`case` を main で動かした。
したがって、誤りは標準ライブラリの定義ではなく、変換の側にある。

| プログラム | 木構造の評価器 | mSSA VM | ネイティブ | wasm |
| --- | --- | --- | --- | --- |
| 利用者が `foldr` を自分で定義し、`foldr sub 0 [1, 2, 4]` を呼ぶ | 3 | `E02102` | 0 | 0 |
| `g n \| n <= 0 = 100` と `g n = n + 1` の二つの等式で `g 5` | 6 | `E04105` | 0 | 0 |
| `case x of { n \| n > 10 -> 1; n -> n + 1 }` で `x` が 5 | 6 | `E04105` | 0 | 0 |

`--dump-mcore` で見た mCore は、次の三つの誤りを示した。

一つめは、局所の定義が Prelude の名前に負けることである。
利用者の `foldr` の例では、`main` の本体が `BuiltinCall { name: "Foldable.foldr", ... }` になり、利用者の `foldr` を呼ばない。
`List.sum` の例では、`List.sum` の本体の `foldl'` が `BuiltinCall { name: "Foldable.foldl'", ... }` になり、同じモジュールの `List.foldl'` を呼ばない。
変換は、全てのモジュールの名前の表 `mod_renames` に Prelude の公開名を先に入れる（`src/compiler/mcore.rs:966-973`）。
Prelude は `foldl'` を `Foldable.foldl'` に、`foldr` を `Foldable.foldr` に写す（`src/stdlib.rs:720-726`、`src/stdlib.rs:736-742`）。
局所の関数の名前は、修飾した名前が元の名前と違うときだけ表に入る（`src/compiler/mcore.rs:1128-1131`、`if core_name != *name`）。
入口のモジュールでは修飾した名前が元の名前と同じなので、Prelude の写しが残り、局所の定義を隠す。
標準ライブラリのモジュールも、到達する関数を集めるときに入口のモジュールとして変換される（`src/compiler/mcore.rs:1518-1530` の `is_entry: true`）。
そのため `List.emet` の中の `foldl'` と `foldr` も Prelude の写しに負ける。
`List.foldl` は `List.foldl'` を呼ぶので（`stdlib/List.emet:9-10`）、同じ誤りを受ける。
`List.foldr` は最初の段だけ `List.foldr` を通り、再帰の呼び出しが `Foldable.foldr` になる。
これが `1 - 0 = 1` の値の理由である。

二つめは、ガードが全て外れた等式が、次の等式に進まずに照合の失敗になることである。
ガードつきの本体の変換は、最後の受け皿を `CoreExpr::MatchFail` で始める（`src/compiler/mcore.rs:2359-2360`）。
等式を並べる側は、パターンが外れたときにだけ次の等式への `Jump` を渡し（`src/compiler/mcore.rs:2162-2197`）、ガードの外れには渡さない。
`List.take` の mCore では、`n <= 0` の外れが `BuiltinCall { name: "__match_fail" }` になり、残りの二つの等式への `_eq_next` の結合点は、どこからも飛ばれない。
`case` の枝のガードも同じ関数で本体を変換するため（`src/compiler/mcore.rs:3399-3408`）、次の枝に進まない。
`List.take` と `List.drop` は最初の等式にガード `n <= 0` を持つ（`stdlib/List.emet:71-79`）ので、`n` が正のとき必ずこの誤りを受ける。

三つめは、Prelude の無修飾の `foldr` と `foldl'` をリストに使ったときに、リストの定義が選ばれないことである。
`import std::Prelude` だけのプログラムで、`foldr sub 0 [1, 2, 4]`、`foldl' sub 0 [1, 2, 4]`、`sum [1, 2, 4]` は wasm で `0` を返した（ネイティブは試していない）。
このうち無修飾の `sum` は Prelude で `List.sum` に写るので（`src/stdlib.rs:843`）、一つめの誤りを受ける。
無修飾の `foldr` と `foldl'` は `Foldable.foldr` と `Foldable.foldl'` に写り、三つめの誤りを受ける。
`Foldable` はクラスの宣言だけで（`stdlib/Foldable.emet:4-8`）、標準ライブラリに `instance Foldable` は無い（`rg "instance Foldable" stdlib` は 0 件）。
型検査は、`List`、`Maybe` などに `Foldable` の組み込みのインスタンスを持つ（`src/typesys.rs:4027-4043`）が、変換にはそのメソッドの定義が無い。
変換には、呼び出しの位置で型検査が決めたインスタンスを使ってメソッドを選ぶ仕組み `class_method_target` がある（`src/compiler/mcore.rs:3735-3796`）が、`Foldable` の分岐は無い。

次に、これらの誤りが報告されずに `0` になる理由を調べた。
emet は、定義の無い関数の名前が標準ライブラリの公開名の正規の名前（`Foldable.foldr` など）なら、組み込みの関数とみなし（`src/compiler/mcore_ir.rs:66`）、`BuiltinKind::Stub` として `BuiltinCall` を mimoid に渡す（`src/compiler/mcore_ir.rs:1925-1932`）。
`MatchFail` も `__match_fail` という名前の `Stub` の組み込みになる（`src/compiler/mcore_ir.rs:2006-2011`）。
変換は、関数の最後の等式のパターンが外れたときの続きに `MatchFail` を置く（`src/compiler/mcore.rs:2183-2184`）。
mimoid の wasm のコード生成は、知らない名前の組み込みを定数 `0` にする（mimoid `d05d60e8` の `crates/mimoid-wasm/src/wasm/codegen.rs:1823-1829`、注釈は "Stub for host/golem-doc IR builtins (returns 0)"）。
ネイティブの aarch64 と x86_64 のコード生成も、`0` を入れる（同じく `crates/mimoid-native/src/aarch64.rs:6612-6617`、`crates/mimoid-native/src/x86_64.rs:6796-6801`）。
mimoid の origin/main `eed2abb` でも、三つの箇所は同じ形である。
`take` と `drop` がネイティブで SIGSEGV になるのは、この `0` をリストとして読むためと推測する（未確認）。

mSSA VM の二つの診断は、mCore の同じ誤りから来る形をしている。
VM は、呼ぶ先の名前が関数にも VM の組み込みにも無いとき `E02102` の "undefined function" を返す（`src/compiler/mssa.rs:1305-1318`）。
`Foldable.foldr` と `Foldable.foldl'` は、どちらにも無い（`rg '"Foldable\.' src/compiler` は 0 件）。
VM は、`MatchFail` を `TrapMatchFail` に変え（`src/compiler/mssa.rs:314-315`）、実行時に `E04105` の "non-exhaustive pattern match at runtime" を返す（`src/compiler/mssa.rs:2031-2032`）。
表の VM の `E02102` が `Foldable` の呼び出しから、`E04105` がガードの外れの `MatchFail` から来ることは、診断の文面を記録していないため推測である。

ガードの列だけで終わる関数と `case` は、検査を通らない。
後ろに無条件の等式か枝が無く、`otherwise` で終わらないガードの列は、等式でも `case` の枝でも `E02107` になる（`src/pattern.rs:802-815`、`src/pattern.rs:1246-1253`）。
そのため、検査を通ったプログラムでは、ガードが全て外れたときに進む先の等式か枝が必ずある。

## 実装すること

### 局所の定義を優先する

一つのモジュールのトップレベルで定義した関数と値は、同じモジュールの中の無修飾の参照で、Prelude と `import` で入る同じ名前より優先する。
このため、局所の関数を `mod_renames` に入れるときは、修飾した名前が元の名前と同じでも、表の項目を局所の名前で上書きする。
入口のモジュール、入口でないモジュール、到達する関数を集めるときに変換する標準ライブラリのモジュールの全てに、この規則を当てはめる。
修飾した参照（`List.foldr`、`Foldable.foldr` など）の解決は変えない。

### ガードの外れを次の等式と次の枝に渡す

ガードつきの本体は、ガードが全て外れたとき、その等式のパターンが外れたときと同じ失敗の続きに進む。
等式では、失敗の続きは次の等式への `Jump` であり、最後の等式では `MatchFail` である。
`case` の枝では、次の枝への `Jump` であり、最後の枝では `MatchFail` である。
`otherwise` のガードを持つ本体は、今と同じく外れない。
実装は、`lower_eq_body` に失敗の続きを引数で渡し、ガードの受け皿をその続きで始める形にする。

### リストに対する `Foldable` のメソッドを選ぶ

`class_method_target` に `Foldable` の分岐を足し、呼び出しの位置のインスタンスが `List` のとき、`Foldable.foldr` を `List.foldr` に、`Foldable.foldl'` を `List.foldl'` に変える。
`Foldable.foldMap` は、`List.emet` にリストの定義 `List.foldMap` を足し、同じ形で選ぶ。
型検査が `Foldable` の呼び出しの位置に `List` を記録しているかは確かめていない。
記録していなければ、記録する変更を同じ実装に含める。

### 未解決の組み込みをビルド時に拒む

ネイティブと wasm のビルドは、コード生成が実装しない名前の `BuiltinCall` を含むプログラムを、`0` を返す実行ファイルにせず、ビルド時のエラーで拒む。
`MatchFail` は、ネイティブと wasm で実行を止め、`0` 以外の終了コードで終わる。
どちらも mimoid のコード生成の変更が要る。
mimoid には次の変更を求め、mimoid の ADR を立てて同期する。

- wasm（`crates/mimoid-wasm/src/wasm/codegen.rs:1823-1829`）、aarch64（`crates/mimoid-native/src/aarch64.rs:6612-6617`）、x86_64（`crates/mimoid-native/src/x86_64.rs:6796-6801`）の組み込みの既定の枝で、知らない名前に定数 `0` を入れず、組み込みの名前を文面に含む `CompileErrorKind::Lowering` か `Backend` のエラーを返す。
- `__match_fail` と `__assume_fail`（emet が `BuiltinKind::Stub` で渡す、`src/compiler/mcore_ir.rs:1995-2001`、`src/compiler/mcore_ir.rs:2006-2011`）を、wasm では `unreachable`、ネイティブでは異常終了に変える。

emet は、`Lowering` と `Backend` を今の写し（`src/compiler/mod.rs:292-300`）で `E09008` にし、mimoid の文面をそのまま出すので、emet の側の変更は要らない。
`Unsupported` を選ぶと `E09009` になる（`src/compiler/mod.rs:267`、`src/compiler/mod.rs:294`）ので、A2 と合わない。
二つの変更は、mimoid の同じ版に入れる。
`__match_fail` は最後の等式のパターンが外れうる関数に入るので、一つめだけを入れると、そうした関数を含むプログラムがビルドできなくなる。

mimoid の注釈は、`0` を返す組み込みを host と golem-doc の IR のためとしている。
これらの組み込みを mimoid の側で名前の一覧に移すか、別の種別にするかは mimoid の ADR で決める。

### 試験と文書

標準ライブラリを使わないための自前のリストの関数（impl/adr-0135 の `tests/adr0134.rs` と `tests/adr0135.rs` の `tk`、`sm`、`tl`、`enc`）は、この ADR の実装の後も残す。
試験の入力を変えると、[ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0135](0135-diagnose-non-productive-cycles.md) の試験の意味が変わるためである。
[仕様](../specifications.md)の「評価モデル、実行段階移行、および形式検証」の節に、局所の定義の優先と、ガードの外れの行き先を書く。

## 実装しないこと

`List` のほかの型（`Maybe`、`Map` など）に対する `Foldable` のメソッドの選択は、この ADR では足さない。
mSSA VM が `E02102` と `E04105` で拒む振る舞いは、「調査した事項」の VM の診断の段落のとおり、上の三つの誤りを直せば値を返す（推測。A1 で確かめる）。
VM の側の変更は行わない。
木構造の評価器は変えない。

## 不変条件

- I1: 同じモジュールで定義した名前への無修飾の参照は、Prelude や `import` に同じ名前があっても、その定義を呼ぶ。
- I2: ガードが全て外れた等式は、次の等式があれば次の等式を試し、最後の等式なら照合の失敗になる。
- I3: ガードが全て外れた `case` の枝は、次の枝があれば次の枝を試し、最後の枝なら照合の失敗になる。
- I4: リストに対する無修飾の `foldr`、`foldl'`、`foldl`、`sum`、`foldMap` は、`List` の定義と同じ値を返す。
- I5: 同じプログラムの `main` は、木構造の評価器、mSSA VM、ネイティブ、wasm の四つで同じ値を返すか、四つの全てで誤りになる。
- I6: ネイティブと wasm のビルドが成功した実行ファイルは、コード生成が実装しない組み込みの呼び出しを含まない。
- I7: ネイティブと wasm の実行ファイルは、照合の失敗に達すると `0` 以外の終了コードで終わる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `List.sum []` | 0 | I4, I5 |
| `List.sum [5]` | 5 | I4, I5 |
| `List.sum [1, 2, 4]` | 7 | I1, I4, I5 |
| `List.take 0 [1, 2, 4]` | `[]` | I2, I5 |
| `List.take 2 [1, 2, 4]` | `[1, 2]` | I2, I5 |
| `List.take 3 [1, 2, 4]`（ちょうど収まる） | `[1, 2, 4]` | I2, I5 |
| `List.take 4 [1, 2, 4]`（一つあふれる） | `[1, 2, 4]` | I2, I5 |
| `List.take 2 []` | `[]` | I2, I5 |
| `List.drop 0 [1, 2, 4]` | `[1, 2, 4]` | I2, I5 |
| `List.drop 1 [1, 2, 4]` | `[2, 4]` | I2, I5 |
| `List.drop 3 [1, 2, 4]` | `[]` | I2, I5 |
| `List.drop 4 [1, 2, 4]` | `[]` | I2, I5 |
| `List.foldl sub 0 [1, 2, 4]` | -7 | I1, I5 |
| `List.foldr sub 0 [1, 2, 4]` | 3 | I1, I5 |
| 無修飾の `foldr sub 0 [1, 2, 4]`、`foldl' sub 0 [1, 2, 4]`、`foldl sub 0 [1, 2, 4]`、`sum [1, 2, 4]` | 3、-7、-7、7 | I4, I5 |
| 無修飾の `enc (foldMap single [1, 2, 4])`（`single x = [x]`） | 6958 | I4, I5 |
| 利用者が定義した `foldr` で `foldr sub 0 [1, 2, 4]` | 3 | I1, I5 |
| `g n \| n <= 0 = 100` と `g n = n + 1` で `g 5` と `g 0` | 6 と 100 | I2, I5 |
| `case 5 of { n \| n > 10 -> 1; n -> n + 1 }` | 6 | I3, I5 |

## 受けいれ条件

- A1: 不変条件の表の各入力で、木構造の評価器、mSSA VM、ネイティブ（実行するホストのターゲット）、wasm（wasm32-wasip1 を wasmtime で実行）の値が同じで、表の期待のとおりになる。
- A2: mimoid の同期の後、知らない名前の組み込みを含むプログラムのネイティブと wasm のビルドが、組み込みの名前を含む `E09008` で終わる。
- A3: 仕様の「評価モデル、実行段階移行、および形式検証」の節が、同じ変更で直っている。

## テスト設計

試験は `tests/adr0136.rs` に置く。
四つのバックエンドの差分試験は `adr0136_i1_i4_i5_a1_list_functions_agree`（`sum`、`foldl`、`foldl'`、`foldr`、無修飾の Prelude の関数、`foldMap`、利用者が定義した `foldr`）、`adr0136_i2_i5_a1_guard_falls_through_equations`（`take`、`drop`、`g`）、`adr0136_i3_i5_a1_guard_falls_through_case_arms` とする。
ネイティブと wasm の実行は、[ADR 0135](0135-diagnose-non-productive-cycles.md) の試験と同じく 10 秒の時間制限を付ける。
照合の失敗の試験は `adr0136_i7_match_failure_exits_nonzero` とし、未解決の組み込みの試験は `adr0136_i6_a2_unknown_builtin_rejected_at_build` とする。
照合の失敗をソースから起こすプログラムは `E02107` と網羅性の検査で書きにくく、確かめてもいないので、二つの試験は、`MatchFail` か知らない名前の `BuiltinCall` を含む mCore を試験の中で組み、公開の `emit_mcore_ir_from_lowered`（`src/compiler/mcore_ir.rs:1606`）と `link_mcore_binaries_with_mimoid`（`src/compiler/mod.rs:316`）でネイティブと wasm にする。
I6、I7、A2 の試験は mimoid の同期の後に有効にし、それまでは `#[ignore]` に理由を書く。

## トレードオフ

局所の定義を Prelude より優先すると、利用者が Prelude と同じ名前の関数を定義したときの振る舞いが変わる。
今のネイティブと wasm では、その定義は無視されて Prelude の組み込みが呼ばれる。
一方、木構造の評価器は局所の定義を呼ぶ。
`foldr _ _ _ = 42` と定義して `foldr sub 0 [1, 2, 4]` を評価すると、木構造の評価器は `42` を返した（mSSA VM は `E02102`）。
したがって、この変更は木構造の評価器の振る舞いに合わせるものである。
ただし、Prelude の名前が `List.map` のように定義のある関数に写るときは、今のネイティブと wasm は Prelude の関数を呼んで値を返しており、この変更でその値が変わる。
木構造の評価器は局所の定義を呼ぶので、局所の定義が Prelude の関数と違う値を返すとき、今の値は四つのバックエンドで食い違う（推測。`map` などで確かめていない）。
I5 を満たすには、この変更が要る。

`Foldable` を型ごとの分岐で選ぶ案は、型クラスの辞書を渡す一般の仕組みより狭い。
[ADR 0054](0054-pass-standard-class-evidence.md) の辞書渡しに `Foldable` を載せる案は、`instance Foldable List` の定義と、全ての呼び出しの位置への辞書の受け渡しが要る。
この ADR は、既に `Functor` と `Applicative` の `Identity` で使っている `class_method_target` の分岐に合わせ、変更を小さくする。

未解決の組み込みをビルド時に拒むと、今は `0` を返して動いているように見えるプログラムが、ビルドできなくなる。
しかし、そのプログラムの値は木構造の評価器と食い違っており、誤った値を黙って返すより、ビルドで止める方が誤りに早く気づける。
mimoid の注釈が言う host と golem-doc の IR の組み込みが、`0` を返すことに頼っているかは確かめていない。

## 参考文献

- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0017](0017-full-language-mcore-ir-lowering-and-package-build.md)
- [ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md)
- [ADR 0043](0043-expand-prelude-from-haskell-and-std.md)
- [ADR 0054](0054-pass-standard-class-evidence.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [ADR 0135](0135-diagnose-non-productive-cycles.md)
- [仕様](../specifications.md)
