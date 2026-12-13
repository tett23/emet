# Emet で述語論理と数学的帰納法による軽量な検証を行えるか

## 概要

純粋関数の一部を自然数上のモデルに写し、証明の各段階を小さな検査器で再確認する案を試す価値がある。
現行の有限列挙では、用意した入力より先の反例を見落とすことを再現した [P1]。
モデルと Emet の実行の対応、検査器の健全性、別リポジトリで配る場合の互換性は未確認である。

## 範囲と方法

2026 年 12 月 13 日に Emet のコミット `34501805c80a51e747024192890b3bb25177b86b` で `tiers_nat`、`holds`、`ConstraintPred`、`assume` を検索し、列挙と中間表現を読んだ [P1, P2]。
Lean の公式教科書で `forall` と `Nat.rec`、Dafny の公式チュートリアルで `lemma` と `induction` を調べ、全称導入と帰納段階に必要な条件を比較した [P3–P5]。
コンパイラ自体の正しさ、エフェクト、並行実行と自動定理証明器の性能は対象外とした。

## 詳細

| 主張または比較項目 | 確認した事実 | 根拠 | 限界 |
| --- | --- | --- | --- |
| 有限列挙 | tiers_nat は 0 から 15 までを供給し、深さを増やしても列は延びない | [P1] | 独自の列を渡した場合は別の範囲になる |
| 中間表現 | ConstraintPred は正、非負、非零の三種を持つ | [P2] | 型検査器全体の表現力はこの列挙型だけでは決まらない |
| 全称命題 | 任意の変数について示した命題を一般化できる | [P3] | 特定の値を仮定した変数を一般化できない |
| 自然数の帰納法 | Nat.rec は零の場合と後者への段階を受け取る | [P4] | Emet の数値表現との対応を別に示す必要がある |
| 再帰する補題 | Dafny は小さい入力への補題の呼び出しで帰納仮説を使う | [P5] | 同じ自動化を Emet で実現できるかは未確認である |

### 検査できる範囲

例として `add(0,y) = y`、`add(S(n),y) = S(add(n,y))` の二式から `∀n. add(n,0) = n` を示す。
基底は左辺を展開すると `0 = 0` になる。
帰納段階は `S(add(k,0)) = S(k)` となり、仮説 `add(k,0) = k` を後者関数の引数に適用できる。
この手順は定義展開、等式の合同性、仮説の参照と自然数の帰納法で検査できる。
一方、`∀n. n < 16` の帰納段階は 15 から 16 で破れる。
基底が通り、有限の例がすべて成功しても、帰納段階が必要な理由がここにある。

### 配置の選択

| 選択肢 | 得られること | 必要になる作業 |
| --- | --- | --- |
| Emet 内の独立モジュール | 型検査後の定義とソース位置を同じ版で受け渡せる | 検査器が非公開の型に依存しない境界を保つ |
| 別リポジトリの検査器 | 検査器だけを他言語から再利用できる | 交換形式の版、未知の構文の拒否、両側の互換テストを管理する |
| Lean への出力 | 既存の帰納原理と証明検査を利用できる | 変換の妥当性と Lean の版を管理する |

まず独立モジュールで証明の検査を試し、外部利用者と安定した交換形式がそろった段階で分離を判断する案を推す。
実行時の数値に上限がある場合は、自然数で証明できても桁あふれのない範囲が別途必要になる。
この対応を確かめるまでは結果の表示をモデルに限定する。

## 再現と残る問い

Darwin arm64、rustc 1.100.0 で Emet のルートから次を実行した。
既存の列の末尾に反例を一件加え、深さは両方で 16 に固定した。

```sh
d=$(mktemp -d)
rustc -Awarnings - -o "$d/check" <<EOF
#[path="$PWD/src/testing/exhaustive.rs"] mod ex;
fn main() {
    let mut t = ex::tiers_nat();
    println!("{} {}", t.len(), ex::holds(16, &t, |x| *x < 16));
    t.push(vec![16]);
    println!("{:?}", ex::counter_example(16, &t, |x| *x < 16));
}
EOF
"$d/check"
```

```text
16 true
Some(16)
```

この実験で確かめたのは Rust 側の列挙器が受け取った値の範囲である。
次に、型検査後の再帰定義から同じ方程式を得られるか、誤った帰納仮説と変数捕獲を検出できるかを試す必要がある。

## 参考文献

以下は 2026 年 12 月 13 日に参照した一次資料である。

- [P1] Emet、上記コミット、[src/testing/exhaustive.rs](../../src/testing/exhaustive.rs)、213–215、258–260、276–285 行。
- [P2] Emet、同コミット、[src/compiler/mcore_ir.rs](../../src/compiler/mcore_ir.rs)、136–142 行、および [ADR 0003](../adr/0003-type-system-hkt-dependent-refinements.md) の assume の検査契約。
- [P3] Lean、Theorem Proving in Lean 4、[第 4 章 Quantifiers and Equality](https://lean-lang.org/theorem_proving_in_lean4/Quantifiers-and-Equality/)、Universal Quantification。
- [P4] Lean、同書、[第 7 章 Inductive Types](https://lean-lang.org/theorem_proving_in_lean4/Inductive-Types/)、Nat.rec と zero_add。
- [P5] Dafny、[Lemmas and Induction](https://dafny.org/dafny/OnlineTutorial/Lemmas.html)、オンライン版、Counting と帰納仮説の説明。
