# 双方向の型検査を使わずにランク N の全称型を入れられるか

## 概要

Emet には、双方向の型検査を使わずにランク N の全称型を入れる道がある。
その道は新しい手法ではなく、Peyton Jones らが双方向の型検査の土台に置いた Odersky–Läufer の体系の構文主導版である [P1]。
この体系は、ラムダの束縛変数の注釈と、引数を推論して汎化した後の包摂の検査だけでランク N の型を扱う [P1 §4.5–4.6]。
Peyton Jones らが双方向の拡張を足した理由は、注釈の無いラムダ式の束縛変数に多相の型を与えることにあった [P1 §4.7]。
Emet は無名のラムダ式を持たず、最上位の関数にシグネチャを必須とする [E1, E2]。
そのため、Emet の今の構文では、双方向の拡張が受け付けるプログラムの範囲を広げる場面が少ない、と判断した。
この判断は推測であり、草案の不変条件の表のプログラムを両方の体系で検査して確かめる必要がある。

非可述的な多相（リストの要素などに全称型を置くこと）を将来入れるなら、FreezeML が次の候補になる [P3]。
FreezeML は双方向の型検査を使わず、主要型と完全性を持ち、行の型を持つ Links に実装されている [P3]。
ただし、多相の値を多相のまま渡す使用箇所ごとに凍結の印を書く必要がある [P3 §2]。
MLF、HML、HMF、SuperF も双方向の型検査に頼らないが、利用者に見える型の拡張、実装の大きさ、決定性の扱いのいずれかで、Emet のランク N の目的には重い [P5–P7, P12]。
Boxy types、Quick Look、Fresco、局所文脈型推論、Koka は、期待する型を内側へ伝える仕組みに頼る [P14, P17, P19–P21]。

## 範囲と方法

問いは、ランク N の全称型（できればエフェクト行の多相を含む）を、双方向の型検査と、使用箇所ごとの包み込み（データ型の構築子や多相フィールドで包むこと）の両方を使わずに入れられるかである。
正格評価と η 展開を入れないことも条件とした。
基準は Emet の `origin/main` の [9381e9a](https://github.com/tett23/emet/commit/9381e9a) と、System Fω の型を入れる ADR の草案とした。
草案はプロジェクトのファイルとして受け取った版を読み、その後の作業用ブランチでは番号が 0076 に変わっていた [E3]。
草案は未コミットなので、GitHub のリンクを示せない。

論文は、出版元か著者の配布する PDF を取得し、本文のテキストを抜き出して該当の節を読んだ。
検索語は、各手法の正式な題名、`first-class polymorphism type inference`、`bidirectional`、`Odersky Läufer`、`polymorphic parameters` である。
Koka は手元の clone（コミット `a73c1c1`）のソースを読んだ。
型クラスと型族、GADT との組み合わせ、依存型との組み合わせは対象外とした。
性能の計測と、Emet での試作は行っていない。

## 用語

この文書では次の語を次の意味で使う。

- 双方向の型検査：型を項から求める推論の判断と、与えられた型に項が合うかを確かめる検査の判断の二つを持ち、期待する型を部分項へ伝える型検査 [P1 §4.7]。
- 包摂：型 σ1 の値を型 σ2 の位置に置いてよいかの関係。σ2 の先頭の全称をスコーレム化し、σ1 の先頭の全称を具体化してから本体を比べる比較を、単純な包摂と呼ぶ。草案の用語と同じである。
- 構文主導：項の形ごとに、当てはまる型付けの規則が一つに決まること [P1 §4.6]。
- 非可述的：推論変数を全称型に解くこと。草案の用語と同じである。
- 包み込み：多相の値を、多相フィールドを持つデータ型の構築子などで包み、使うたびに取り出すこと。

## 詳細

### 双方向の拡張が担う役割

Peyton Jones らは、Odersky と Läufer の体系を出発点にし、その上に双方向の拡張を足した [P1 要旨]。
Odersky–Läufer の体系は、ラムダの束縛変数に全称型を注釈する構文 `\(x :: σ). t` と、包摂の規則で、任意ランクの型を扱う [P1 §4.5]。
Peyton Jones らは、これを構文主導の規則に直した版を示した [P1 §4.6 図 6]。
その適用の規則は、関数の型 `σ1 → σ2` を推論し、引数の型を推論して汎化し、汎化した型が `σ1` より一般であることを包摂で確かめる [P1 §4.6 図 6]。
この版は、推論の判断を一つしか持たず、期待する型を部分項へ伝えない。

双方向の拡張は、注釈の無いラムダ式の束縛変数に、外側のシグネチャから多相の型を与えるために足された [P1 §4.7]。
Peyton Jones らが挙げた例は、`foo = (\i. (i 3, i True)) :: (∀a. a → a) → (Int, Bool)` のように、ラムダ式の束縛変数 `i` に多相の型を推論させたい場面である [P1 §4.7]。
同じ節は、構文主導版が、束縛変数を注釈したラムダ式でしかランクの高い型を持てないことを、双方向の拡張の動機として述べている [P1 §4.7]。
拡張のまとめでも、型の情報を内側へ伝えて注釈の負担を減らすことを目的に挙げている [P1 §4.7.4]。
双方向の体系は構文主導版を拡張し、構文主導版で型の付く項はすべて双方向の体系でも型が付く [P1 定理 4.8]。

ほかの論文も、この役割の分け方を裏づける。
Guarded impredicativity の論文は、多相の引数を取るラムダ式には注釈が要るという規則を置き、知る限りのすべての体系が同じ立場をとると述べている [P16 §2.3]。
HMF の論文は、型の伝播の利点として、注釈の無いラムダ式を関数の引数に置ける例を挙げ、同じラムダ式を `let` で束縛すると注釈が要ると指摘している [P5 関連研究]。
SuperF の論文も、関数の仮引数に多相の型を推論しないことを、利用者から見た主な制限に挙げている [P12 §1]。

### Emet の構文での帰結

Emet は無名のラムダ式と `if` を持たない [E1 docs/specifications.md:148]。
分岐は、引数のパターン照合、ガード、`case`、三項演算子 `c ? t : f` で書く [E1 docs/specifications.md:148]。
最上位の関数のシグネチャは必須であり、局所束縛と `where` は Hindley-Milner の推論と汎化を受ける [E2 0003 の 13、20 行]。
草案も、等式の引数は最上位シグネチャの対応する引数の型を受け取り、パターン照合の変数は構築子のフィールドの型を受け取ると定めている [E3 「実装すること」2]。

この構文では、ランクの高い型を持つ変数が現れる場所を、次の三つに分けられる。

| 場所 | 型の出どころ | 構文主導版での扱い |
| --- | --- | --- |
| 最上位と `where` の等式の引数 | シグネチャ | シグネチャを、束縛変数を注釈したラムダ式 `\(x :: σ1)` と同じに扱う [P1 §4.5 の aabs] |
| 構築子のパターンが束縛する変数 | 構築子のフィールドの型 | 宣言された型をそのまま使う |
| 多相の引数を渡す位置 | 引数から推論 | 引数を推論して汎化し、包摂で比べる [P1 §4.6 図 6] |

表の一行目は、Haskell の分けて書くシグネチャに当たる [P1 §4.7 脚注 5]。
シグネチャの型の先頭の全称をスコーレム化し、矢印を等式の引数の数だけ分ければ、各引数の注釈が得られる。
Leijen は HMF で、同じ変換を型の注釈の伝播と呼び、型付けの規則とは別の構文の変換として定めた [P5 §5.2]。
`poly :: (∀a. a → a) → (Int, Bool)` と `poly f = (f 1, f True)` は、仮引数に注釈を写した `poly (f :: ∀a. a → a) = …` に変換され、HMF で型が付く [P5 §5.2]。
Leijen は、この変換を型の推論から切り離すことで、型付けの規則が検査の順に依らないままになると述べている [P5 §5.2]。
Emet で必要になる伝播は、この構文の変換で足りる、と判断した。
シグネチャの矢印が型シノニムの中に隠れている場合は、草案の頭の正規形にしてから分ける必要がある。

表の三行目では、`where` で定義した多相の関数、構築子、部分適用、`case` と三項演算子の式を引数に渡せる。
どれも引数の型を推論でき、汎化した型を包摂で比べれば足りるからである。
したがって、双方向の拡張が新たに受け付けるのは、推論では型の決まらない引数、すなわち注釈の無いラムダ式である。
Emet にはその構文が無いので、両者が受け付けるプログラムの差は小さい、と推測した。
この推測は、Emet の構文に限った判断であり、論文が証明した結果ではない。

一方で、[ADR 0003](../adr/0003-type-system-hkt-dependent-refinements.md) は、GADT の型の精製のために「両方向型検査」を行うと定めている [E2 0003 の 24 行]。
この語は、この文書の双方向の型検査と同じものを指す、と読んだ。
そのため、双方向の拡張を避けて減らせる実装の量は、検査の判断を一から足す場合より小さい。
双方向を避ける利点は、期待する型を `case` の分岐や三項演算子の枝へ伝える経路を足さずに済むことと、型検査の結果が部分項を検査する順に依らないことにある。
この利点の大きさは、Emet のソースで見積もっていない（未確認）。

### 正格評価、エフェクト、η 展開との関わり

構文主導版の適用の規則は引数を汎化するので、正格でエフェクトを持つ言語では、汎化してよい引数を限る必要がある。
FreezeML は、値呼びの System F に合わせて ML の値制限をとり、汎化を構文上の値に限っている [P3 §2–3]。
Emet の局所束縛の汎化が値制限やエフェクトによる制限を持つかは、仕様書から読み取れなかった（未確認）。
双方向の体系でも、引数を全称型の期待する型で検査すると、その引数を汎化するのと同じ問題が起きる。
したがって、この制限は双方向を使うかどうかに関わらず決める必要がある。

η 展開を入れない条件は、単純な包摂を選べば保てる。
GHC は提案 #287 で、深いスコーレム化、深い具体化、矢印の共変と反変の扱いをやめた [P18]。
その理由は、これらが精緻化で η 展開を入れ、⊥ を ⊥ でない値に変えることである [P18 Motivation]。
Peyton Jones らの構文主導版は、構文主導でない元の体系 [P1 §4.5] と同じ範囲を受け付けるために深いスコーレム化を使う [P1 §4.6.1]。
Quick Look の論文は、深いスコーレム化と深い具体化を除いた双方向の体系を土台にしている [P17 §4]。
構文主導版も同じく単純な包摂に替えられるが、その場合は、型 `∀ab. a → b → b` の値を `∀a. a → (∀b. b → b)` の位置に置くことなど、深いスコーレム化が受け付けた一部のプログラムを拒否する [P1 §4.6.1]。
草案の不変条件 I3 は、この拒否をすでに求めている [E3]。

エフェクト行の多相は、構文主導版でも型の変数と同じに扱える、と判断した。
FreezeML を実装した Links は行の型を持つ [P3 §8]。
Koka は、行で表したエフェクトの型と、ランクの高い非可述的な型を合わせ持つと説明している [P21 doc/spec/why.kk.md:71]。
ただし、Koka は期待する型を、ヒントとしてラムダ式の引数の型へ伝える [P21 src/Type/Infer.hs:479-488、1325-1340]。
行の変数を内側の `forall` で束縛したときの検査を、構文主導版で試した論文は見つけていない（未確認）。

### 手法ごとの比較

次の表は、各手法を、論文が述べる性質で比べる。
「双方向に頼るか」の列は、論文の本文で確かめた範囲で書いた。

| 手法 | 双方向に頼るか | 書く注釈 | 主要型と決定性 | 型の表現 | 採用 | 根拠 |
| --- | --- | --- | --- | --- | --- | --- |
| Odersky–Läufer の構文主導版 | 頼らない | 多相の仮引数の注釈。Emet ではシグネチャで足りる | 主要型の性質は双方向版について示されている。可述的 | System F の型 | [P1] の双方向版の土台 | [P1 §4.5–4.6、定理 4.13]、[P2 未取得] |
| Peyton Jones ほか 2007（草案） | 頼る | Odersky–Läufer より少ない | 主要型を持つ。可述的 | System F の型 | GHC の土台 | [P1 §4.7、定理 4.13]、[P18] |
| FreezeML | 頼らない | `let` と `λ` の型注釈、凍結 `⌈x⌉`、明示的な汎化 `$` | 健全、完全、主要型。ML の保守的な拡張。非可述的 | System F の型 | Links | [P3 要旨、§2、§8]、[P4] |
| HMF | 頼らない。シグネチャの伝播は型付けの前の構文の変換とする | 多相の仮引数と、曖昧な非可述的な具体化 | 主要型を得るための条件を型付けの導出に課す [P16 関連研究] | System F の型 | 参照実装 | [P5 要旨] |
| HML | 頼らない | 多相の型を持つ仮引数だけ | 主要型を推論する | 柔軟な束縛を持つ型 | 参照実装 | [P6 要旨] |
| MLF | 頼らない | 多相に使う仮引数だけ | 主要型を持つが、主要型は注釈に依る | 具体化の束縛を持つ型 | 研究の実装 | [P7 要旨]、[P16 関連研究] |
| Poly-ML（Garrigue–Rémy） | 頼らない。ラベルで主要型を保つ | 導入点と型を明示し、除去点を印で示す | 主要型を保つ | `[σ]` で包んだ多相型 | OCaml の多相メソッド | [P9 要旨、§2]、[P10] |
| OCaml の多相の仮引数 | 未確認 | 仮引数への `'a. τ` の注釈 | 未確認 | System F に近い型 | Jane Street の分岐 | [P11] |
| SuperF | 頼らない | 多相の仮引数。それ以外の多くの例は注釈なし | 健全で停止する。停止のための発見的な規則が正しいプログラムを拒否しうる | 内部で多重に束縛した部分型。利用者は書けない | MLscript の研究の実装 | [P12 要旨、§1] |
| OmniML | 双方向の固定の順を避け、動的な順で解く | 半明示の多相型。暗黙の第一級の多相は今後の課題 | 主要型の推論 | 半明示の多相型 | 投稿中 | [P13] |
| Guarded impredicativity | 本文の範囲では未確認 | 多相の引数を取るラムダ式に注釈 | 健全、完全、主要型 | System F の型 | GHC へは入っていない（未確認） | [P16 要旨、§2.3] |
| Boxy types | 頼る | 多くの多相の仮引数と非可述的な適用 | 未確認 | 箱つきの型 | 旧 GHC | [P14 要旨]、[P5] |
| Quick Look | 頼る | 双方向の体系と同じ | 未確認 | System F の型 | GHC | [P17 §4、要旨] |
| Fresco（2026） | 頼る。双方向を拡張する | 未確認 | 健全で完全と主張 | 骨組みとゴーストを持つ型 | 研究 | [P19] |
| 局所文脈型推論（2026） | 頼る。双方向を拡張した文脈型付け | 未確認 | 健全、完全、決定可能 | Contextual System F | 研究 | [P20 要旨] |
| Koka | 頼る。期待する型をヒントとして伝える | 多相の仮引数の注釈を診断が促す | 未確認 | System F の型とエフェクト行 | Koka | [P21] |

FPH は導入部しか読めておらず、表から外した [P15]。
QML は本文を取得できなかった [P22]。

### 推薦

次の順で推す。
確度は、論文で確かめた事実と、Emet の構文への当てはめの両方を見て付けた。

1. 1 位には、Odersky–Läufer の構文主導版に、単純な包摂と、汎化してよい引数の制限を加えたものを置く。確度は中から高とした。草案の「実装すること」2 の規則は、期待する型を部分項へ伝える部分を除けば、ほぼこの版に当たる。草案の文言を「[P1] §4.6 の構文主導の体系に、単純な包摂で従う」に変え、期待する型の伝播を書かないことで、双方向の検査の経路を足さずに済む、と判断した。注釈の負担は、Emet に無名のラムダ式が無い限り、草案と同じと推測した。
2. 2 位には FreezeML を置き、確度は中とした。FreezeML は、非可述的な多相が要るときの候補である。主要型、完全性、双方向に頼らないこと、行の型を持つ言語での実装を備える [P3]。一方で、多相の値を多相のまま渡す位置ごとに凍結の印を書く [P3 例 A10]。部分型の包摂とは両立しない [P3 §7]。ランク N だけが目的なら、1 位より書く量が増える。
3. 3 位には HMF を置き、確度は低から中とした。HMF は Algorithm W の小さな拡張で、System F の型を使う [P5]。非可述的な具体化を含むので、ランク N だけの目的には余分な規則を持つ。
4. 4 位には HML と MLF を置き、確度は低とした。どちらも注釈は少ないが、利用者に見える型に束縛つきの量化が入る [P6, P7]。型クラスとの組み合わせには、別の理論が要る [P8]。
5. 5 位には Poly-ML 系と OCaml の多相の仮引数を置き、確度は低とした。Poly-ML は導入点に型を書き、除去点に印を書く設計で、使用箇所ごとの包み込みに近い [P9]。OCaml の多相の仮引数は、型付けの規則を確かめられていない [P11]。
6. 6 位には SuperF を置き、確度は低とした。SuperF は双方向に頼らず最も多くの例を受け付けるが、多重に束縛した部分型と、拒否の起きうる発見的な規則を型検査器の中心に置く [P12]。Emet の単一化に基づく推論と `Nat <: Int <: Rat` の拡大を、作り直す規模になる。

OmniML は、暗黙の第一級の多相がまだ今後の課題なので、今は推薦の対象にしない [P13]。
Emet の検査の順に依らない推論の方向として、追う価値がある。

### 推薦を覆す条件

次のどれかが成り立てば、1 位の推薦は崩れる。

- Emet が無名のラムダ式や演算子のセクションなど、型を推論できない関数の式を引数の位置に持つようになる。
- 草案の不変条件の表のプログラムと、`tests/` と `stdlib/` の `.emet` に、双方向の体系では通り、構文主導版では通らないものが見つかる。
- 引数の汎化の制限のせいで、エフェクトを持つ式を多相の引数に渡す実用のプログラムの多くが、注釈なしでは通らなくなる。
- GADT のために持つ両方向の型検査の経路を流用すると、双方向の拡張の実装の費用がほぼ無くなると分かる。この場合、1 位の利点は検査の順に依らないことだけになる。

## 再現と残る問い

論文の PDF は、各出版元と著者のページから取得した。
本文は、PDF の FlateDecode の流れを zlib で展開し、`Tj` と `TJ` の文字列を抜き出して読んだ。
抜き出したテキストには合字や記号の崩れがあるので、節の番号と主張は前後の文で照合した。

次の点は確かめていない。

- Odersky と Läufer の原論文の本文。内容は Peyton Jones らの記述 [P1 §4.5] で確かめた。
- 構文主導版と双方向版が、Emet の構文で受け付けるプログラムの差。草案の表を使った試作で確かめる。
- Emet の局所束縛の汎化が値制限を持つか。
- エフェクト行の変数を内側の `forall` で束縛したときの、構文主導版での振る舞い。
- OCaml の多相の仮引数の型付けの規則と、上流の OCaml への取り込み。

## 参考文献

参照日はすべて 2026 年 12 月 14 日である。

- [E1] tett23, Emet [9381e9a](https://github.com/tett23/emet/tree/9381e9a)、[仕様書](../specifications.md) 13、148 行。
- [E2] Emet [ADR 0003](../adr/0003-type-system-hkt-dependent-refinements.md) 13、20、24 行。
- [E3] System Fω の型を入れる ADR の草案（プロジェクトのファイル `0074-system-f-omega-types.md`、作業用ブランチでは `0076-system-f-omega-types.md`）。未コミット。「実装すること」2、不変条件 I3。
- [P1] S. Peyton Jones, D. Vytiniotis, S. Weirich, M. Shields. Practical type inference for arbitrary-rank types. Journal of Functional Programming 17(1), 2007. 要旨、§4.5、§4.6、§4.6.1、図 6、§4.7、脚注 5、§4.7.4、定理 4.8、定理 4.13。https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/putting.pdf
- [P2] 一次資料・未取得。M. Odersky, K. Läufer. Putting type annotations to work. POPL 1996, 54–67. https://doi.org/10.1145/237721.237729 は HTTP 403、Loyola eCommons の配布 URL も HTTP 403 で、本文を取得できなかった。内容は [P1] §4.5 の記述で補った。
- [P3] F. Emrich, S. Lindley, J. Stolarek, J. Cheney, J. Coates. FreezeML: Complete and Easy Type Inference for First-Class Polymorphism. PLDI 2020. 要旨、§2、§3、§7、§8、例 A10。https://arxiv.org/pdf/2004.00396
- [P4] F. Emrich, J. Stolarek, J. Cheney, S. Lindley. Constraint-based type inference for FreezeML. PACMPL 6 (ICFP), 2022. 要旨、§1、§6。https://arxiv.org/pdf/2207.09914
- [P5] D. Leijen. HMF: Simple Type Inference for First-Class Polymorphism. ICFP 2008. 要旨、§5.2。https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/hmf.pdf
- [P6] D. Leijen. Flexible types: robust type inference for first-class polymorphism. MSR-TR-2008-55（POPL 2009 の拡張版）。要旨、§11。https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/tr-2008-55.pdf
- [P7] D. Le Botlan, D. Rémy. MLF: Raising ML to the Power of System F. ICFP 2003. 要旨。https://gallium.inria.fr/~remy/work/mlf/icfp.pdf
- [P8] D. Leijen, A. Löh. Qualified Types for MLF. ICFP 2005. 要旨。https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/qmlf.pdf
- [P9] J. Garrigue, D. Rémy. Semi-Explicit First-Class Polymorphism for ML. Information and Computation 155, 134–169, 1999. 要旨、§1、ラベルを導入する節。https://www.math.nagoya-u.ac.jp/~garrigue/papers/poly-iac.pdf
- [P10] OCaml. The OCaml Manual 5.5, Polymorphism and its limitations, 2.1 と 3。https://ocaml.org/manual/polymorphism.html
- [P11] L. White. Semi-explicit polymorphic parameters. ML Family Workshop 2023, 要旨。https://icfp23.sigplan.org/details/mlworkshop-2023/8/Semi-explicit-polymorphic-parameters 。拡張要旨の PDF は見つけられなかった。
- [P12] L. Parreaux, A. Boruch-Gruszecki, A. Fan, C. Y. Chau. When Subtyping Constraints Liberate: A Novel Type Inference Approach for First-Class Polymorphism. PACMPL 8 (POPL), 2024. 要旨、§1。https://lptk.github.io/files/superf-popl24-preprint.pdf
- [P13] A. O'Brien, D. Rémy, G. Scherer. Omnidirectional type inference for ML: principality any way. arXiv:2511.10343 v3. 要旨、§1、関連研究の節。https://arxiv.org/pdf/2511.10343 、https://gallium.inria.fr/~remy/omniml/
- [P14] D. Vytiniotis, S. Weirich, S. Peyton Jones. Boxy Types: Inference for Higher-Rank Types and Impredicativity. ICFP 2006. 要旨、§1。https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/boxy-icfp.pdf
- [P15] D. Vytiniotis, S. Weirich, S. Peyton Jones. FPH: First-class Polymorphism for Haskell. ICFP 2008. 要旨と §1–2 だけを読んだ。https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/fph.pdf
- [P16] A. Serrano, J. Hage, D. Vytiniotis, S. Peyton Jones. Guarded impredicative polymorphism. PLDI 2018. 投稿版。要旨、§2.3、関連研究の節。https://www.microsoft.com/en-us/research/uploads/prod/2017/07/impred-pldi18-submission.pdf
- [P17] A. Serrano, J. Hage, S. Peyton Jones, D. Vytiniotis. A Quick Look at Impredicativity. PACMPL 4 (ICFP), 2020. 要旨、§4。https://www.microsoft.com/en-us/research/wp-content/uploads/2020/01/quick-look-icfp20-fixed.pdf
- [P18] GHC Steering Committee. Proposal #287: Simplify subsumption. 2020 年 1 月 24 日採択、GHC 9.0 で実装。Motivation、Costs and Drawbacks。https://github.com/ghc-proposals/ghc-proposals/blob/master/proposals/0287-simplify-subsumption.rst
- [P19] W. Tang, S. Jiang, B. C. d. S. Oliveira, S. Lindley. Bidirectional Typing with Freezing, Skeletons, and Ghosts. arXiv:2607.16061（PACMPL の POPL 号）。要旨、§1。https://arxiv.org/pdf/2607.16061
- [P20] X. Xue, C. Cui, S. Jiang, B. C. d. S. Oliveira. Local Contextual Type Inference. POPL 2026. 要旨、§1–2。https://i.cs.hku.hk/~bruno/papers/popl26.pdf
- [P21] Koka, [a73c1c1](https://github.com/koka-lang/koka/tree/a73c1c107e6371bcc7afa1167e0c50a75bc1df40)、src/Type/Infer.hs 479–488、1325–1340 行、src/Type/InferMonad.hs 523、607 行、doc/spec/why.kk.md 71 行。
- [P22] 一次資料・未取得。C. Russo, D. Vytiniotis. QML: Explicit First-Class Polymorphism for ML. ML Workshop 2009. 検索で配布の URL を見つけられなかった。
