# ADR 0052: 遅延して関数を適用する型クラスのコールバックを純粋にする

Status: accepted-pending

## 文脈

[ADR 0044](0044-typeclassopedia-hierarchy.md) は、純粋関数を表す内部型 `__Fun` と、関数を格納する `Predicate` などの型を標準型クラスに接続する。
`dimap` や `contramap` はコールバックを受け取り、あとでコールバックを呼ぶ値を組み立てる。
生成時の効果行と、生成された値を呼ぶときの効果行を区別する必要がある。

## 調査した事項

[ADR 0044](0044-typeclassopedia-hierarchy.md) の `dimap`、`lmap`、`rmap` と `contramap` のシグネチャでは、コールバックと値の生成に同じ開いた効果行を付けている。
`__Fun` と `Predicate` などが保持する関数は純粋である。
効果付きコールバックをその関数があとで呼ぶ場合、関数型に呼び出し時の効果が現れない。

同 ADR の `duplicate` と `extract` のシグネチャを組み合わせると、`extract (duplicate x)` は `x` と同じ型を返す。
そのため、境界入力の表にある `extract (duplicate (NonEmpty 10 [20]))` の結果型は要素型を `a` とした `NonEmpty a` である。
数値の `10` を取り出すには `extract` をもう一度適用する。

## 実装すること

[ADR 0044](0044-typeclassopedia-hierarchy.md) にある `Contravariant` と `Profunctor` のメソッドシグネチャを、下記の純粋コールバックを受け取る形式に置き換える。
標準インスタンスと利用者が定義するインスタンスに同じメソッドシグネチャを適用する。
具体的な効果を要求するコールバックを渡す式は型検査で拒否し、未解決の効果行は既存の純粋関数との単一化に従う。
`Bifunctor` と `Comonad` の効果付きコールバックは、メソッドの評価中に呼ばれるため、既存の効果多相シグネチャを使う。

[ADR 0044](0044-typeclassopedia-hierarchy.md) の I2 に付随する境界入力のうち、`extract (duplicate (NonEmpty 10 [20]))` の期待値を `NonEmpty 10 [20]` とする。
`10` は `extract (extract (duplicate (NonEmpty 10 [20])))` の期待値とする。
`duplicate` と `extract` の型は維持する。

## 実装しないこと

効果行を型引数に取る関数コンストラクタの導入、およびエフェクトハンドラを返り値に捕捉する仕組みは今回の対象外とする。

## 型とデータ構造

```text
contramap :: (a -> b) -> f b -> f a
dimap :: (a -> b) -> (c -> d) -> p b c -> p a d
lmap :: (a -> b) -> p b c -> p a c
rmap :: (b -> c) -> p a b -> p a c
```

## 不変条件

- I1: `contramap`、`dimap`、`lmap` または `rmap` に具体的な効果を要求するコールバックを渡す式は、型検査で拒否される。
- I2: `NonEmpty` の値 `x` について `extract (duplicate x)` は元の `x` を返す。
- I3: `Bifunctor` と `Comonad` のメソッドの評価中に起こるコールバックの効果は、メソッドの型の効果行に現れる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `dimap` の入力側と出力側のコールバックが両方とも純粋 | 純粋関数を合成できる | A1 |
| `dimap` の片方、または `contramap` のコールバックが `File` を要求 | 型検査で拒否される | I1 |
| `extract (duplicate (NonEmpty 10 [20]))` | `NonEmpty 10 [20]` | I2 |
| `bimap` のコールバックが `File` を要求 | `bimap` の適用も `File` を要求する | I3 |

## 受けいれ条件

- A1: 純粋なコールバックで組み立てた関数を直接評価器と mSSA VM で呼ぶと、期待した順序でコールバックを適用する。具体例として、入力側と変換対象が一を足し、出力側が二倍する `dimap` の結果を `3` に適用すると `10` を返す。
- A2: [ADR 0044](0044-typeclassopedia-hierarchy.md) の型クラス階層、純粋関数の高階型構築子の扱い、および既存の `Prelude` 公開集合に関するテストが通る。

## テスト設計

`adr0052_i1_a1_pure_adapters` は純粋なコールバックの合成を直接評価器と mSSA VM で確認し、各メソッドに効果付きコールバックを渡す式を型検査が拒否することも確かめる。
`adr0052_i2_extract_duplicate` は `extract` の一回と二回の適用結果を比較する。
`adr0052_i3_immediate_effects` は効果付きコールバックを受け取る `Bifunctor` と `Comonad` のメソッドの適用が、効果を追跡することを確かめる。
A2 は [ADR 0044](0044-typeclassopedia-hierarchy.md) の回帰テストを実行して確かめる。

## トレードオフ

すべてのインスタンスに同じ純粋なシグネチャを使うと、型推論はコールバックの効果を通常の関数型として検査できる。
インスタンス内でコールバックをすぐ適用する独自の型でも、これらのメソッドには純粋なコールバックを渡す。
呼び出し時の効果を型に保持するアダプターを追加する場合は、その効果行を表す型が必要になる。

## 参考文献

- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)
- [ADR 0044](0044-typeclassopedia-hierarchy.md)
