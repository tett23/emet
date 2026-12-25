# ADR 0159: import した Haskell の一番上の値を、一度だけ評価する

Status: superseded-pending [{"part":"受けいれ条件 A3 のうち、大きさの増加を 64 KiB 以下とすること","by":["docs/adr/0170-record-the-size-of-shared-haskell-values.md"],"kind":"replace"}]

## 文脈

Haskell では、モジュールの一番上に書いた引数の無い束縛を、初めて使うときに一度だけ評価し、その値を覚える。
この束縛を CAF（constant applicative form）と呼ぶ。

`tett23/mimoid ADR 0220`（提案中）は、mimoid の Haskell の下ろしに、CAF を中間表現の `cafs` の表へ挙げさせる。
循環を見つけたときの文面も、`origins` の表に入る。

今の emet は、この二つの表を正しく扱わない。
Haskell の関数に接頭辞を付けて改名するが、`cafs` の中の名前は変えない。
Haskell の関数を Emet の成果物へ写すときは、`cafs` も `origins` も写さない。
そのため、mimoid の版を上げるだけでは、Haskell を import するプログラムのほとんどがビルドできなくなる。

この ADR は、二つの表を改名と番号の付け直しを含めて写し、Emet から呼んだ Haskell の値も一度だけ評価すると決める。
Emet の利用者は、何も書き足さなくてよい。

## 調査した事項

emet は main の `3859b87`、mimoid は `tett23/mimoid ADR 0220` の試作（`0731243` を変えたもの）で調べた。
その後の main（`ab32fb5`）まで、`src/` に変更は無い。
機械は aarch64-apple-darwin、wasm は wasmtime 50.0.1 で動かした。

### 今のコード

| 場所 | すること | 二つの表の扱い |
| --- | --- | --- |
| `prepare_primary_core_and_meta`（`src/haskell_import.rs:2533`） | 全ての関数に `__hs_<依存>__` のような接頭辞を付け、本体の中の参照も変える。`mimoid_entry` と `_hs_main` を除く | 名前を変えない |
| `empty_core_template`（同 `1915-1919`） | 二つ目からのモジュールのために、関数などを空にした型紙を作る | 空にしない |
| `build_compiled_dep_from_parts`（同 `2733`） | バイナリに書いて読み直す。読むときに検証する | `cafs` が指す関数が無いと、`E09008` にする（`src/compiler/mcore_ir.rs:1132`） |
| `merge_haskell_into_frontend`（同 `4068`） | 構築子、組み込み、ホスト効果、関数を、名前の重なりを除いて写す | 写さない |

Emet の側の CAF は、すでに `cafs` に入る（`src/compiler/mcore_ir.rs:1723`）。
決めたのは [ADR 0134](0134-keep-explicit-lazy-thunks.md) と [ADR 0135](0135-diagnose-non-productive-cycles.md) である。

### 動かした結果

次の Haskell のモジュールを import した。

```haskell
r :: IORef Int
r = unsafePerformIO (newIORef 0)
c :: Int
c = unsafePerformIO (modifyIORef r (+ 1) >> readIORef r)
viaC :: Int -> Int
viaC n = c + n
bump :: Int -> Int
bump n = unsafePerformIO (modifyIORef r (+ n) >> readIORef r)
```

この版の emet は Haskell の `Int` を Emet の `Int` として扱うので、変換を書いていない。
Emet の式は、`c * 1000000 + viaC 10 * 10000 + bump 5 * 100 + bump 5` である。
`c`、`viaC 10`、`bump 5`、`bump 5` が `1`、`11`、`6`、`11` なら、`1110611` になる。

| emet の側 | mimoid | 結果 |
| --- | --- | --- |
| 今のまま | CAF を挙げない | `100000` |
| 同じ | CAF を挙げる | `E09008: CAF 'Prelude__undefined__inner' names no function` でビルドできない |
| 改名だけを直す | CAF を挙げる | `100000`。評価を繰り返す |
| 改名を直し、二つの表を写す | CAF を挙げる | `1110611` |

結果は、aarch64-apple-darwin のネイティブと wasm32-wasip1 で同じだった。
「今のまま」でも、mimoid の新しい版でコンパイルできるように、`HaskellInterface` の増えた欄を無視する 1 行だけは変えた。
一番上に値の無い Haskell のモジュールでも、`main` が無ければ、同じ誤りになる。
mimoid は、`Prelude` と `GHC.Prim` のほかの全てのモジュールに `Prelude` を足す（mimoid `df0fd34` の `languages/haskell/src/infer.rs:3005-3014`）。
`main` が無いと公開の関数を全て包むので、`undefined` はいつも候補になる。
`main` を持つ依存では `undefined` は包まれないが、ほかの値が `cafs` に入れば、同じ誤りになる。
`hs::` のモジュールも、同じ改名と読み直しを通る（`src/haskell_import.rs:2706-2712`）。
Haskell の `x = x + 1` を使う Emet の `main` は、どちらでも、標準エラー出力に `mimoid: Caf.x depends on its own value` を書き、終了コード `70` で終わった。
動かした `main` は、どれも入出力を使わない。

成果物の大きさは、上のプログラムで、ネイティブが 149,111 バイトから 165,623 バイト、wasm が 70,297 バイトから 78,895 バイトになった。

### 拒む型の一覧

emet は、`Handle` を含む関数を、修飾した名前の一覧で拒む（`src/haskell_import.rs:2419-2421`）。
`tett23/mimoid ADR 0190` と `tett23/mimoid ADR 0196`（提案中）は、この型を `GHC.Internal.Handle` へ移す。
一覧には、移した先の名前が無い。
短い名前 `Handle` でも調べるが、型の表に同じ名前があると、この検査は働かない（同 `2435-2448`）。

## 実装すること

### 改名

`prepare_primary_core_and_meta` は、関数を改名するときに、`cafs` の名前も同じ接頭辞で改名する。
除いた関数を指す行は、消す。
`empty_core_template` では、`cafs` と `origins` も空にする。

### 写しかた

`merge_haskell_into_frontend` は、依存ごとに次の順で写す。

1. 今と同じに、関数を写す。このとき、写した関数の名前を覚える。
2. `origins` を、Emet の `origins` の後ろに全て足す。足す前の長さを、番号のずれとする。
3. `cafs` のうち、1 で写した関数を指す行だけを、出自の番号にずれを足して写す。
4. 写した関数の本体にある `CycleMode::BlackholeAt` の番号にも、同じずれを足す。

3 で名前の重なった行を除くのは、残した関数がほかの依存や Emet のものかもしれないためである。
その関数の扱いは、先に写した側の `cafs` が決めている。
4 は、今の Haskell の下ろしが `BlackholeAt` を使わないので、働く場面が無い。
後で使うようになったときに、違う束縛の文面が出るのを防ぐために入れる。

同じ文面の出自は、まとめない。
Haskell の出自は束縛ごとに一つなので、まとめても減らない。

Haskell を import しないプログラムでは、何も足さない。
成果物は、今とバイト単位で同じである。

### 共有する範囲

一度だけ評価する範囲は、接頭辞の単位である。

- `lang = "haskell"` の依存は、全てを一つにまとめてコンパイルするので、同じモジュールの値を共有する。二つの依存が同じ `IORef` を使えば、同じものになる。
- `hs::` のモジュールは、モジュールごとに別にコンパイルする。`hs::Data::Map` の値と、依存が使う `Data.Map` の値は、別に一度ずつ評価する。

二つ目の分かれかたは、値を変えない。
標準ライブラリの一番上には、`IORef` のような変更できる値が無い（`tett23/mimoid ADR 0220` の「使う箇所」）。

### 循環の文面

Haskell の循環の文面は、mimoid が作ったものを、書き換えずに使う。
次の表は、ネイティブと wasm32-wasip1 の実行形式のものである。

| 循環する値 | 標準エラー出力の文面 | 終了コード |
| --- | --- | --- |
| Emet の束縛 | `error[E04102]: cyclic evaluation detected: …` と、ソースの位置 | `70` |
| Haskell の束縛 | `mimoid: Caf.x depends on its own value` | `70` |

入出力を使う `main` でも、emet は実行形式を直に作るので同じになる見込みである（推測。動かしたのは、入出力を使わない `main` だけである）。
ライブラリは文面を書かず、`TrapMode` に従う（`tett23/mimoid ADR 0161`）。
オブジェクトファイルの扱いも変えない。

`E04102` は、Emet のソースの位置を示す診断である。
Haskell の束縛の位置を、emet は持たない。
位置の無い `E04102` にすると、利用者は Emet のソースを探すことになる。
モジュールの名前が付いた文面なら、Haskell のファイルを開けばよいと分かる。

Haskell が Emet の関数を呼び、その関数が同じ Haskell の値を使う循環もありうる。
このときは、もう一度要求された値の側の文面を出す（mimoid のセルの仕組みからの推測で、動かしていない）。

[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) は、Haskell の名前を報告に含めることを求めなかった。
この ADR は、一番上の束縛に限って名前を含める。
関数の中の `let x = x in x` は、0142 のままである。

### 評価の時点

[ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md) と [ADR 0153](0153-keep-haskell-types-distinct.md) の規則は変えない。
引数の無い Haskell の値を Emet が要求すると、最も外側のコンストラクタまで評価し、フィールドはサンクのままにする。
この ADR の後は、その結果とサンクを覚えるので、二度目の要求は同じ値を受け取る。
例外で終わった値は、次の要求で評価し直す（`tett23/mimoid ADR 0162`）。

Emet の式の評価と、[ADR 0137](0137-defer-lazy-parameters-in-mcore.md) の `lazy` の引数の扱いも変えない。
木構造の評価器と mSSA VM は、Haskell の関数を動かさないので、関係しない。

### 拒む型の一覧

`src/haskell_import.rs:2419-2421` の一覧に、`GHC.Internal.Handle.Handle` を足す。
今ある三つの名前は残す。
`Handle` を引数、戻り値、データ型のフィールドに含む関数を参照すると、今と同じく `E03006` になる。

### 実装の順

[ADR 0153](0153-keep-haskell-types-distinct.md) を先に実装する。
その後は、Haskell の `Int` と Emet の `Int` が別の型になる。
この ADR の試験は、`Haskell.fromInt` と `Haskell.toInt` で変換する形で書く。

この ADR は、`tett23/mimoid ADR 0220` を含む版へ上げる変更と、同じ PR で実装する。
先に版だけを上げると、上に書いたとおりビルドできなくなる。
`GHC.Internal.Handle.Handle` は、型を移す版より先に足してよい。
無い名前を一覧に置いても、何も変わらない。

### 文書

[仕様](../specifications.md)の Haskell の import の節に、一度だけ評価すること、共有する範囲、循環の文面の表を書く。
評価モデルの節の `E04102` の説明に、Haskell の束縛の循環は別の文面になることを足す。

## 実装しないこと

- Haskell の束縛の、ソースの位置を文面に含めること。
- 循環の文面を、コンパイルのときに `E02126` として報告すること。
- `hs::` のモジュールと依存の間で、標準ライブラリの値を共有すること。
- 利用者が定義した `Handle` という名前の型を、データ型のフィールドに持つ場合の誤った拒否を直すこと。今は、フィールドを空の型の表で調べるので拒む（`src/haskell_import.rs:2577`、`2591`、`2604`）。
- 覚えた値の回収。
- `IORef` を Emet へ渡せるようにすること。`IORef` を含む型は、今と同じく拒む。

## 型とデータ構造

新しい型は足さない。
`FrontendCoreModule` の `origins` と `cafs`（`src/compiler/mcore_ir.rs:227-230`）を、そのまま使う。

```rust
// merge_haskell_into_frontend、依存ごと
let base = emet_frontend.origins.len() as u32;
emet_frontend.origins.extend(dep.core.origins.iter().cloned());
for caf in &dep.core.cafs {
    if copied.contains(caf.func.as_str()) {
        emet_frontend.cafs.push(FrontendCafDecl {
            func: caf.func.clone(),
            origin: caf.origin.map(|o| o + base),
        });
    }
}
```

## 不変条件

- I1: Emet から呼んだ Haskell の一番上の束縛は、共有する範囲ごとに、例外で終わらない限り高々一度だけ評価する。
- I2: 使わない束縛は、評価しない。
- I3: ネイティブと wasm32-wasip1 の実行形式では、循環の文面は、循環した束縛のものである。Emet の束縛は `E04102`、Haskell の束縛はモジュールと束縛の名前を含む文面になる。
- I4: Haskell を import しないプログラムの成果物は、この ADR の前とバイト単位で同じである。
- I5: 入出力の `Handle` を含む型は、mimoid がどのモジュールで定義しても拒む。利用者が定義した同じ名前の型には当てはめない（「実装しないこと」に書いた、フィールドに持つ場合を除く）。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `toInt c * 1000000 + toInt (viaC (fromInt 10)) * 10000 + toInt (bump (fromInt 5)) * 100 + toInt (bump (fromInt 5))`。関数は `std::Haskell` のもの | `1110611` | I1 |
| `c` を使わず、`toInt (bump (fromInt 5))` だけを使う | `5` | I1, I2 |
| 一つの依存の二つのモジュールから、同じ `IORef` を使う | 同じ `IORef` になる | I1 |
| 二つの依存が、同じ名前の束縛 `Caf.x` と `Other.x` を持つ | それぞれの値 | I1 |
| `hs::` のモジュールを二つと、依存を一つ import する | ビルドでき、今と同じ値 | I1 |
| 循環しない Emet の CAF を二つ使い、Haskell の `x = x + 1` を使う | 文面に `Caf.x` を含み、`E04102` を含まない。終了コード `70` | I3 |
| `lang = "haskell"` の依存と `hs::` のモジュールを import し、どちらの CAF も使った後に、依存の `x = x + 1` を使う | 上と同じ | I3 |
| 標準出力へ書いた後に、Haskell の `x = x + 1` を使う `main` | 上と同じ | I3 |
| Haskell の CAF を使い、Emet の `x = b ? 1 : x` を `b` が偽のときに使う | Emet の `x` の `E04102` と位置 | I3 |
| Haskell を import しない、既存の試験の成果物 | 変わらない | I4 |
| 利用者のモジュールの `tag :: Handle -> Int` と、`Handle` をフィールドに持つ型を使う関数を参照する（型を移した後の版） | `E03006`。理由に `GHC.Internal.Handle.Handle` を含む | I5 |
| `GHC.Internal.Handle.Handle` を `data_map` に入れて、`check_ineligible_con_name` を直に呼ぶ（内部の試験） | 拒む理由を返す | I5 |
| 利用者が定義した `My.Handle` を引数に取る関数を参照する | 拒まない | I5 |

## 受けいれ条件

- A1: 不変条件の表の入力が、aarch64-apple-darwin、x86_64-unknown-linux-gnu、wasm32-wasip1 で期待のとおりになる。
- A2: 既存の試験が通る。
- A3: peg-hs を使う `tests/adr0118.rs` のプログラムの、実行時間と成果物の大きさを、変更の前後で `docs/benchmarks/` に記録する。大きさの増加は 64 KiB 以下とする（仮の値）。

## テスト設計

`tests/adr0159.rs` に次の試験を置く。

- `adr0159_i1_haskell_values_are_evaluated_once`
- `adr0159_i1_modules_of_a_dependency_share_values`
- `adr0159_i1_std_modules_and_dependencies_link_together`
- `adr0159_i2_unused_values_are_not_evaluated`
- `adr0159_i3_haskell_cycle_names_the_haskell_binding`
- `adr0159_i3_emet_cycle_keeps_e04102_with_haskell_cafs`
- `adr0159_i3_output_before_a_haskell_cycle`
- `adr0159_i5_moved_handle_type_is_rejected`
- `adr0159_i5_user_handle_type_is_accepted`

番号の付け直しと、`check_ineligible_con_name` の行は、`src/haskell_import.rs` の内部の試験で確かめる。
出自を二つ持つ Emet の中間表現に、出自を二つ持つ依存を二つ写し、`cafs` と `BlackholeAt` の番号が正しい文面を指すことを見る。
I4 は、既存の成果物の比較の試験で確かめる。

## トレードオフ

| 案 | 利点 | 採らない理由 |
| --- | --- | --- |
| 二つの表を写す（この ADR） | GHC と同じ回数になる。変更が小さい | 覚えた値が、プログラムの終わりまで残る |
| 改名のときに `cafs` を捨てる | 今の振る舞いのまま、mimoid の版を上げられる | 一番上の `IORef` の値が失われる。表を引くたびに作り直す |
| mimoid の `link_modules` に任せる | 写す処理を emet に持たなくてよい | emet は、つないだ後の中間表現に byte と text の変換などをかける。関数の重なりも、emet は先のものを残し、mimoid は誤りにするので、決まりが違う |
| Haskell の循環も `E04102` にする | 診断の番号が一つで済む | 位置を示せない。Emet のソースの誤りと取り違える |
| 文面の `mimoid:` を `haskell:` に書き換える | 内部の部品の名前が出ない | `mimoid-hs` で動かしたときと文面が変わる。ほかの実行時の失敗の文面も書き換えないので、これだけを変える理由が無い |

覚えた値が残る害は、`tett23/mimoid ADR 0220` と同じである。
長いリストを Haskell の一番上に置き、Emet から先頭を読み続けると、読んだ分が残る。
困るときは、Haskell の側で引数を受け取る関数に書き換える。

## 参考文献

- [仕様](../specifications.md)
- [ADR 0134](0134-keep-explicit-lazy-thunks.md)
- [ADR 0135](0135-diagnose-non-productive-cycles.md)
- [ADR 0137](0137-defer-lazy-parameters-in-mcore.md)
- [ADR 0142](0142-follow-haskell-evaluation-at-the-boundary.md)
- [ADR 0153](0153-keep-haskell-types-distinct.md)
- `tett23/mimoid ADR 0161`、`0162`、`0168`（循環の報告と CAF のセル）
- `tett23/mimoid ADR 0190`、`0196`（`Handle` の型を移す。0196 は提案中）
- `tett23/mimoid ADR 0220`（提案中）
