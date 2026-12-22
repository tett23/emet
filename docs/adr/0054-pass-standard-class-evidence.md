# ADR 0054: 多相関数へ標準型クラスのインスタンスを渡す

Status: superseded [{"part":"直接評価器のメソッドの選択","by":["docs/adr/0156-use-standard-class-instances-everywhere.md"],"kind":"replace","note":"一部のクラスのメソッドを実行時の値から選ぶことをやめ、全ての標準のクラスを型から選ぶ"}]

## 文脈

[ADR 0044](0044-typeclassopedia-hierarchy.md) は、標準型クラスを使う多相メソッド呼び出しについて、直接評価器と mSSA の結果を一致させることを求める。
型変数を持つ関数を検査した時点では、その型変数にどの標準インスタンスを使うかは呼び出し元に依存する。
`Category.cid` のように値引数がないメソッドでは、実行時の引数の型からインスタンスを選ぶ方法も使えない。

## 調査した事項

Emet [ADR 0044](0044-typeclassopedia-hierarchy.md) の統合候補 `12a1ad5` で、標準クラス制約付きの関数を直接評価器と mSSA で比較した。
`Alternative f` の制約から `Alternative.guard` を呼ぶ関数へ `List Unit` を要求すると、直接評価器は一要素のリストを返し、mSSA は `E02102` を返した。
同じ候補で、従来の `Show a` 制約から標準の `show` を使う関数も、直接評価器では `"3"`、mSSA では `E02102` になった。

```emet
import std::Alternative

choose :: Alternative f => Bool -> f Unit
choose condition = Alternative.guard condition

pub main :: List Unit
main = choose True
```

`Monad m` に制約された `Kleisli m` の恒等アローを `Maybe Int` から使う例では、具象型の `Kleisli Maybe` で成功した個別修正を適用しても、多相版は、直接評価器が `E02101`、mSSA が `E04105` を返した。
再現には、`polyCid :: Monad m => Kleisli m Int Int` を `polyCid = Category.cid` と定義し、戻り値が `Maybe Int` の `main` で `Arrow.runKleisli polyCid number` を使った。

`7160b48` の [型検査器](../../src/typesys.rs) は、メソッドを参照する範囲に対して、確認できた具象クラスと型名を記録する。
[既存の mCore 降下](../../src/compiler/mcore.rs) には、利用者が定義した型クラスに使う辞書参照と関数の単相化がある。
標準クラスの具象型だけを記録する現在のマップでは、型変数に対応する辞書や、インスタンスが追加で要求する制約を引き継げない。

## 実装すること

型検査が解決したクラス制約を、直接評価器と mSSA の降下に渡す。
型検査は、確定した標準インスタンスと、関数の制約を通じて受け取る辞書参照を区別する。
たとえば `Category (Kleisli m)` が `Monad m` を要求するときは、`Category` の実装と `Monad m` の辞書参照を対応づける。

制約付き関数の呼び出しでは、型検査済みの呼び出し元から制約の辞書を渡す。
直接評価器は既存の関数環境と束縛に辞書を保持し、mCore は既存の辞書引数とメソッド選択の仕組みを利用する。
部分適用した関数があとで呼ばれる場合も、元の型の制約に対応する辞書を値が保持する。
制約なしの関数を呼ぶ通常の経路では辞書引数を追加しない。

具象型が最初からわかる参照は、解決済みインスタンスをそのまま使ってよい。
具象型と辞書参照のどちらの場合も、型検査が選んだインスタンスを両評価経路で使う。
公開 Rust の値型と C ABI の引数・戻り値の形式は維持する。

## 型とデータ構造

次の形は、メソッド降下に使う情報の関係を示す。
`InstanceId` は、クラスと型から型検査で特定したインスタンスを識別する。
`slot` は、定義の内部シグネチャにおけるクラス制約の位置である。

```text
Evidence = Instance { id: InstanceId, requirements: List<Evidence> }
         | Parameter { slot: Nat }
MethodUse = { method: MethodId, evidence: Evidence }
```

追加制約がないインスタンスでは `requirements` は空になる。
追加制約に型変数が含まれる場合は、その項目に `Parameter` を置く。

## 実装しないこと

利用者が書く型クラス構文、インスタンス登録規則、既存の型エラーの方針はこの提案の対象外とする。
既存 VM の数値変換を一般に見直す作業も別の課題とする。

## 不変条件

- I1: 型検査が選んだ同じ標準インスタンスを、具象参照と制約付き関数を経由する参照の双方で呼び出す。
- I2: メソッドに値引数がなくても、辞書からインスタンスと追加制約を特定できる。
- I3: 部分適用した値を渡してから呼び出しても、作成時に受け取った制約の辞書を使う。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `choose True` を `List Unit` として使う | 直接評価器も mSSA も一要素のリストを返す | I1 |
| 同じ `choose True` を `Maybe Unit` として使う | 両経路が `Just ()` を返す | I1 |
| `polyCid` の `Kleisli m` を `Maybe` に具体化し、3 に適用 | 両経路が `Just 3` を返す | I2 |
| 制約付き関数を部分適用してから異なる型の呼び出し元へ渡す | 部分適用時に渡された辞書で実行する | I3 |

## 受けいれ条件

- A1: `Alternative.guard`、標準の `show`、`Category.cid` を多相関数経由で使用する再現例が、直接評価器と mSSA で一致する。
- A2: [ADR 0044](0044-typeclassopedia-hierarchy.md) の標準型クラス呼び出しで、具象型、クラス制約付きの関数、値にしたメソッドをそれぞれ検査し、既存の利用者定義クラスのテストも通過する。

## テスト設計

`adr0054_i1_a1_constrained_calls` は、同じ関数本体を `List` と `Maybe` の両方で使い、単相に書いた場合の結果と比較する。
`Show` についても、型引数を持つ描画関数を二つの標準型で呼び出す。

`adr0054_i2_kleisli_category` は、`polyCid` を型検査してから `Maybe` と `List` で実行する。
値引数のないメソッドを使い、両経路が対応する `Monad` の `pure` と同じ値を返すことを確かめる。

`adr0054_i3_partial_application` は、クラス制約のある関数を部分適用し、別の型の呼び出しも同じ実行に含める。
部分適用値が使う辞書を混同しないことを確かめる。

A2 は [ADR 0044](0044-typeclassopedia-hierarchy.md) の差動テストおよび既存の利用者定義クラスの回帰テストを使う。

## トレードオフ

辞書を引数として渡すと、制約付き関数の内部呼び出しに引数が増える。
インスタンスの選択を型検査で決めておくと、実行時に値引数から型を推測する必要がなくなり、値引数のないメソッドも同じ規則で呼び出せる。
具象型の呼び出しでは既存の単相化を使い、辞書の生成を省ける場合がある。

## 参考文献

- [ADR 0003](0003-type-system-hkt-dependent-refinements.md)
- [ADR 0044](0044-typeclassopedia-hierarchy.md)
- [型検査器](../../src/typesys.rs)
- [mCore 降下](../../src/compiler/mcore.rs)
