# ADR 0004: Koka 風 Algebraic Effect と開放行変数明示記法および未処理エフェクト検査

Status: superseded [{"part":"実装すること","by":["docs/adr/0077-row-kind-and-row-parameterized-types.md"],"kind":"supplement","note":"実装すること 2 に、括弧で囲んだ行を型の適用の引数に置けることを足す"},{"part":"実装することと不変条件 I1 の本体行省略規則","by":["docs/adr/0181-infer-and-check-propagated-effects.md"],"kind":"replace","note":"関数本体の位置で省略した行を推論し、明示 <> で純粋性を要求する"}]

## 文脈

従来の Haskell における `IO` モナドと `unsafePerformIO` は、純粋関数型コードへの暗黙の副作用混入やモナド変換子の過度な積み重ねを招き、作用の組み合わせと静的保証を難しくする。
`emet` では `IO` と `unsafePerformIO` を全面的に廃止し、作用を型シグネチャ上のエフェクト行として表す Koka 風 Algebraic Effect を採用した。
さらに [ADR 0003](0003-type-system-hkt-dependent-refinements.md) で高階カインド（HKT）を採用するため、`tett23/golem` における素の `e String` 記法が型適用 `f a` と構文衝突を起こす問題を解決する明示的エフェクト行変数記法を確定する必要がある。

## 調査した事項

- `tett23/golem`（[golem-emet-specification.md](../research/golem-emet-specification.md) および `tett23/golem ADR 0161`）では、関数矢印の後ろかつ戻り値型の前に `<...>` で要求を書き、等式の引数数 `n` に応じた `n` 番目の矢印以降（0 引数は `::` 直後）にのみ配置でき、部分適用段への記述はエラー `E05106` としている。
ただし同仕様では HKT を持たない前提で `a -> e String` 形式の裸の行変数表記を許容していた（`tett23/golem` `docs/golem-emet/grammar.md:469`）。
- `tett23/mimoid`（[mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)）では、`effect Name param* { op :: ArgTy -> RetTy }`、`perform`、`handle ... with`、`resume` を導入し、ハンドラを `TailResumptive`、`Abortive`、`GeneralCont` へ低下させている。
また `grammar/Emet.hpeg:493` の試行版では複数 `return` 節のうち先頭以外を黙殺する不備が確認された。
- 仕様整理（[language-specification-proposal.md](../research/language-specification-proposal.md)）にて、`IO` と `unsafePerformIO` の廃止、対応ハンドラ未定義時のコンパイル時エラー検査、ならびに三案の比較の上で **案 2（先頭縦棒による開放明示記法：`a -> <|e> b`、混在 `a -> <E1 | e> b`、閉鎖 `a -> <E1> b`）** の採用を決定した。

## 実装すること

1. **`IO` と `unsafePerformIO` の不在**：標準ライブラリおよび言語ランタイムに `IO a` モナドと抜け道関数 `unsafePerformIO` を設けず、すべての外部作用および制御効果を Algebraic Effect として定義する。
2. **エフェクト行の開放明示記法（案 2）**：
   - **空エフェクト行（純粋関数）**：`a -> <> b`（0 引数は `x :: <> Int`）と明示できる一方、空エフェクト `<>` は省略可能であり、省略した `a -> b`（0 引数は `x :: Int`）と同一の純粋型として扱う。
なお、`<>` を省略して `a -> b` と表記する形を標準の記述スタイルとし、整形器やエラー表示の扱いもこの等価性に従う。
   - 閉鎖エフェクト集合は山括弧内に大文字始まりのエフェクト型を並べ `a -> <E1, E2> b` と表記する。
   - 開放行変数のみの多相エフェクト行は先頭縦棒を伴う `a -> <|e> b` とし、具体エフェクトとの合成は `a -> <E1, E2 | e> b` とする。
これにより HKT の型構築子適用 `f a` との曖昧性および小文字識別子の誤読を排除する。
3. **構文およびハンドラ規則**：
   - `effect Name param* { op :: ArgTy -> RetTy ... }` 宣言、`perform Name.op arg...`（一意解決時は `perform op arg...`）、および `handle expr with { return pat -> ... ; op pat... -> ... }` と限定継続 `resume` を実装する。
   - `handle ... with` ブロック内の `return` 節は多くても 1 個に制限し、2 個以上記述した場合はコンパイル時エラーとする。
4. **未処理エフェクトのコンパイル時エラーとエフェクト位置検査**：
   - エントリポイント（`main` 等）およびハンドラで閉じられた式の境界において、対応する `handle ... with` またはランタイムが許可する既定エントリハンドラが存在しないエフェクトが残る場合は、コンパイル時エラーとして拒否する。
   - Golem 版と同様、等式引数数 `n` に対する部分適用位置へのエフェクト記述禁止と、宣言列にないエフェクトの呼び出し禁止および重複記述禁止を型検査に含める。
5. **ホスト効果の隔離**：実ホスト入出力（`File`, `Net`, `Console`, `Clock`, `Process` 等）はランタイム組み込みエフェクトとして定義し、一般ユーザーコードによる無断すり替えを禁じる（テスト用サンドボックス差し替えは [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md) の契約に従う）。

## 実装しないこと

- Haskell 互換の `IO a` 型、および任意の純粋文脈から副作用を呼び出す `unsafePerformIO` 機能。
- 裸の識別子によるエフェクト行変数表記（`a -> e b` 形式）。

## 不変条件

- I1: 型構築子適用 `f a` とエフェクト行注釈 `<|e> a` および `<E | e> a` は構文上互いに独立しており、また空エフェクト `<>` を省略した `a -> b` と明示した `a -> <> b` は同一の純粋関数型として扱われ、あらゆる型表現で二重解釈を生じない。
- I2: 対応する `handle` またはランタイムの許可ハンドラが与えられていないエフェクト `E` を要求するトップレベル定義またはエントリ関数は、実行前に必ずコンパイル時エラーになる。
- I3: `handle expr with { ... }` において捕捉されたエフェクト `E` は、その `handle` 式全体のエフェクト行から除去（Masking）される。
- I4: 一つの `handle` ブロック内に `return` 節を 2 つ以上書いた場合は、先頭のみを黙認せず必ず静的エラーになる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `(a -> <\|e> b) -> f a -> <\|e> f b`（HKT と開放行変数の併用） | エフェクト行 `<\|e>` と型適用 `f a`, `f b` が衝突せず型検査を通る | I1 |
| `a -> b` と `a -> <> b`（空エフェクトの省略と明示） | どちらも同じ純粋関数型として解釈され互いに代入可能である | I1 |
| `main :: Unit -> <State Int> Unit`（ハンドラなしのユーザーエフェクト残存） | 未処理エフェクトのコンパイル時エラーになる | I2 |
| `handle (perform get ()) with { return x -> x; get () -> resume 0 }` | `State Int` が除去され結果型が純粋 `Int` になる | I3 |
| 純粋関数 `a -> b` の本体から `perform File.read ...` を呼ぶ | シグネチャ不足のエフェクトエラーになる | I2 |
| `handle e with { return x -> x; return y -> y }` | `return` 節重複の静的エラーになる | I4 |
| 2 引数関数 `f :: a -> <File> b -> c`（1 段目の矢印にエフェクト） | 部分適用位置へのエフェクト記述エラーになる | I1 |

## 受けいれ条件

- A1: `effect`、`perform`、`handle ... with`、および `resume`（末尾単一再開、早期脱出、および複数回再開）の意味論とエフェクト行多相検査が動作する。
- A2: 未処理エフェクトを含むプログラムのコンパイル時拒否、および `<|e>` / `<E1 | e>` の整形と型エラーメッセージ表示が動作する。
- A3: `return` 節重複エラーおよび部分適用矢印へのエフェクト配置エラーが検出される。

## テスト設計

- 単体テストおよびプロパティテストを以下の命名で実装する。
  - `ADR 0004 I1: HKTの型構築子適用と開放行変数および空エフェクト省略を曖昧なく解析する`
  - `ADR 0004 I2: 対応ハンドラのないエフェクト残存をコンパイル時エラーにする`
  - `ADR 0004 I3: handle により捕捉されたエフェクトが外側の型行から除去される`
  - `ADR 0004 I4: handle 内の複数 return 節を静的に拒否する`
  - `ADR 0004 A1: TailResumptive と Abortive と GeneralCont の各ハンドラを評価できる`
  - `ADR 0004 A2: エフェクトエラー診断が案2の書式で期待位置を指す`
  - `ADR 0004 A3: 部分適用位置のエフェクト記述を拒否する`

## トレードオフ

- 先頭縦棒 `<|e>` 記法は `<e>` より 1 文字長くなり高階関数での記号密度が少し増えるものの、大文字始まり構築子と小文字始まり変数の視覚的見間違いを完全に無くし、高階カインド下の型シグネチャ読解性を高める。
- 未処理エフェクトをすべてコンパイル時エラーとすることで動的な未捕捉作用の心配がなくなる一方、プロトタイピング時にも最低限のハンドラまたはエントリ署名を明記する必要がある。

## 参考文献

- [golem-emet-specification.md](../research/golem-emet-specification.md)
- [mimoid-emet-extensions-and-backend.md](../research/mimoid-emet-extensions-and-backend.md)
- [language-specification-proposal.md](../research/language-specification-proposal.md)
- [ADR 0003](0003-type-system-hkt-dependent-refinements.md)
- [ADR 0008](0008-integrated-testing-library-and-parallel-runner.md)
