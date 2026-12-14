# ADR 0003: 型クラス、高階カインド、GADTs、依存型、精製型、および `assume` の型システム

Status: superseded [{"part":"実装すること","by":["docs/adr/0076-add-rank-n-types-and-type-operators.md","docs/adr/0077-row-kind-and-row-parameterized-types.md","docs/adr/0078-prenex-kind-polymorphism.md"],"kind":"supplement","note":"実装すること 2 のカインド体系に、forall の束縛変数と型シノニムのカインド推論（0076）、行のカインド（0077）、カインドの変数とスキーム（0078）を足す"}]

## 文脈

`tett23/golem` における Emet v1 は、`Num`、`Ord`、`Concat` の閉じた述語のみを持ち、高階カインド（HKT: Higher-Kinded Types）、GADTs（Generalized Algebraic Data Types、一般化代数的データ型）、およびユーザー定義型クラスを持たなかった。
一方 `tett23/mimoid` の PoC 草案では、`class`、`instance`、`C a => ...`、インデックス付きデータ型 `(n :: Int)`、精製型 `{k :: Int | k > 0}`、型レベル算術、および `assume p in e` を導入している。
本リポジトリでは、標準ライブラリの `Functor`、`Applicative`、`Monad` 等の表現と型安全データモデリングおよび境界検証を両立させるため、HKT、GADTs、ならびに依存型、精製型、および `assume` を後続段階へ回さず最初から言語の基礎として導入することを決定した。

## 調査した事項

- `tett23/golem` の仕様（[golem-emet-specification.md](../research/golem-emet-specification.md)）では、最上位の関数に明示的型シグネチャを必須とし、局所束縛と `where` 内部に対して Hindley-Milner 型推論と局所汎化を行っている。
また制約解決後に未確定の算術型変数は既定で `Rat` とし、`class`、`instance`、`deriving`、`default` を予約語としている。
- `tett23/mimoid` の PoC（[mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)）では、`class`、`instance`、`C a => ...`、値種別パラメータ `(n :: Int)`、依存関数型 `(n :: Int) -> ...`、精製型 `{k :: Int | k > 0}`、型レベル演算 `+`, `-`, `*`、および表面構文 `assume p in e` を定義し、バックエンドでは辞書渡しから単相化および `SpecConstr` へ低下させ、型検査後の値証明項を `Erased` としつつ述語制約を `Assume` へ渡す設計としている。
- 仕様整理（[language-specification-proposal.md](../research/language-specification-proposal.md)）において、HKT の採用（[ADR 0004](0004-algebraic-effects-and-open-row-syntax.md) のエフェクト行明示記法と対になる採用）、GADTs の採用、ならびに依存型、精製型、および `assume` を最初から導入することを決定した。

## 実装すること

1. **最上位シグネチャ必須と局所 Hindley-Milner 型推論**：[ADR 0001](0001-language-core-syntax-and-evaluation.md) の基本型と `Nat <: Int <: Rat` 拡大規則を土台とし、最上位シグネチャ欠落のエラー検出および局所束縛の汎化付き型推論を実装する。
2. **高階カインド（HKT）とカインド検査**：`*`（値型）、`* -> *`（型構築子）、ならびにインデックス付き型のための値種別パラメータ（`Int -> * -> *` 等）を扱うカインド体系とカインド検査器を実装する。
3. **型クラス体系**：`class`（スーパークラス制約とシグネチャ内のエフェクト行保持を含む）、`instance`（重複インスタンス検出およびコヒーレンス検証）、制約矢印 `=>`、`deriving`（`Eq`, `Ord`, `Show` 等）、および算術型曖昧性解決の `default`（既定 `Rat`）を実装する。
4. **GADTs、依存型、および精製型の最初から導入**：コンストラクタごとに結果型を明示できる GADTs（例：`Expr a` や `Vec (n :: Int) a` の各コンストラクタ型注釈）、依存関数型、および精製型（`{k :: Int | k > 0}`）を初期型検査器から実装する。
GADT パターンマッチの分岐内ではマッチしたコンストラクタの結果型が与える局所型等式制約（例：`a ~ Int`）を導入し、最上位シグネチャ必須のもとでの両方向型検査によって型精製と型矛盾による到達不能判定を行う。
型検査の停止性を保証するため、型レベル演算と精製述語は決定可能な線形整数算術（`+`, `-`, `*` および比較演算）フラグメントを基本範囲とする。
5. **`assume p in e` の検査契約**：型システムが自動検証できない不変条件をコンパイラへ伝える `assume p in e` を最初から導入し、前提 `p` の型整合性（`Bool` 述語であること）を検査したうえで、`p` の真偽を評価、最適化、および消去境界で一貫して扱う検査モードを定める。

## 実装しないこと

- 任意の再帰関数適用を型レベル評価に含める一般の完全 Martin-Löf 依存型（停止性保証を損なう無制限の型簡約）。
- ソースファイル外の暗黙かつ孤立（orphan）なインスタンスの無制限な許可。

## 不変条件

- I1: カインドの合わない型構築子適用（例：`Int Bool` や `* -> *` クラスへの `*` 型渡し）は、型単一化の前にカインド検査エラーで拒否される。
- I2: 精製型 `{v :: T | P(v)}` の要求位置に述語 `P` の偽となり得る値を渡した場合（`assume` による明示補強がない限り）、静的型エラーとして拒否される。
- I3: GADTs およびインデックス付き型において、パターンマッチしたコンストラクタの結果型が与える型等式制約（例：`a ~ Int`）が分岐本体で有効になる一方、型またはインデックスが両立し得ないコンストラクタ分岐は到達不能として扱われ、不整合な結果型の構成は静的型エラーになる。
- I4: `assume p in e` の条件部 `p` は必ず `Bool` 型であり、非 `Bool` 式の指定は型エラーになる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Functor Maybe` と `Functor Int` | 前者は受理され、後者はカインド不一致で拒否される | I1 |
| `{n :: Int \| n > 0}` を要求する引数へ `0` または `-1` を渡す | 精製述語違反の型エラーになる | I2 |
| `assume (n > 0) in ...` 配下で `n` を `{k :: Int \| k > 0}` へ渡す | 仮定が文脈へ導入され型検査を通過する | I2, I4 |
| `eval :: Expr a -> a` で `LitInt n -> n + 1`、`LitBool b -> b` | 各分岐に `a ~ Int` および `a ~ Bool` の型精製が入り型検査を通過する | I3 |
| `evalBool :: Expr Bool -> Bool` で `LitInt` 枝を省略する | 型により到達不能と判定され網羅性エラーにならない | I3 |
| `Vec 0 a` を返す関数で `VCons x xs` を返す | インデックス不整合（`n + 1 /= 0`）で型エラーになる | I3 |
| `assume 42 in 1` | `42` が `Bool` でないため型エラーになる | I4 |
| 最上位関数の型シグネチャ欠落、または型クラス `instance` 重複 | シグネチャ必須エラーまたはインスタンス重複エラーになる | I1 |

## 受けいれ条件

- A1: `Functor`、`Applicative`、`Monad` の高階カインド型クラス定義と複数モジュールのインスタンス解決が動作する。
- A2: GADTs（コンストラクタごとの型注釈と局所型等式精製）、インデックス付き `Vec (n :: Int) a`、および精製型 `{k :: Int | k > 0}` が静的検査を通過し、型不整合および境界違反例が拒否される。
- A3: `assume p in e` について、`Bool` 型検査、述語文脈導入、および検査モードの切り替え（開発時の検査実行と検証済み最適化）が動作する。

## テスト設計

- 単体テストおよびプロパティテストを以下の命名で実装する。
  - `ADR 0003 I1: カインド不一致の型適用とクラスインスタンスを拒否する`
  - `ADR 0003 I2: 精製型の境界違反値を静的に拒否し正当値を受理する`
  - `ADR 0003 I3: GADT型精製と依存インデックス型の整合検査および到達不能判定を行う`
  - `ADR 0003 I4: assume の非 Bool 述語を型エラーで拒否する`
  - `ADR 0003 A1: Functor と Monad の多相関数と deriving を型検査できる`
  - `ADR 0003 A2: GADTs と Vec と精製型による型精製と境界保証が静的に検査される`
  - `ADR 0003 A3: assume により文脈仮定を導入し検査設定に従い動作する`

## トレードオフ

- 依存型、精製型、および `assume` を最初から導入することで、コア言語のみの段階的実装より初期型検査器の複雑度は上がるが、後からインデックス表現と意味論を差し替える大規模な設計変更を避けられ、標準ライブラリおよびランタイム基盤から境界安全性を組み込める。
- 型レベル述語を決定可能フラグメント（線形整数算術等）に留めることで、一般証明支援系に比べ表現できる定理は限られるものの、型検査の停止性と診断の決定性を維持できる。

## 参考文献

- [golem-emet-specification.md](../research/golem-emet-specification.md)
- [mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)
- [language-specification-proposal.md](../research/language-specification-proposal.md)
- [ADR 0001](0001-language-core-syntax-and-evaluation.md)
- [ADR 0004](0004-algebraic-effects-and-open-row-syntax.md)
