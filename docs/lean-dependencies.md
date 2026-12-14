# Lean の依存関係: 再帰を使わない CBOR 復号器（Emet [ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)）

- 調べたコミット: この文書を含むコミット（親は `4ecffe4`）
- Lean: `Lean (version 4.7.0, aarch64-apple-darwin, commit 6fce8f7d5cd1, Release)`
- 範囲: `formal/Cbor.lean` のうち、[ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md) で足す宣言
- 更新した日付: 2026-12-14

この文書は、[ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md) の I9 を示す定理と、その証明に使う補題の依存関係をまとめる。
設計のレビューで承認を受けた定義と命題を変えずに、`sorry` をすべて証明に置き換えた。
`lean formal/Cbor.lean` は、誤りも警告も出さずに受理する。

## 公理

新しい公理は足していない。
I9 の定理は、Lean の標準の公理だけに依存する。
`#print axioms` の結果は次のとおりである。

| 定理 | 公理 |
| --- | --- |
| `adr0068_i9_decodeUnbounded_consumes` | `propext` |
| `adr0068_i9_step_pushes_at_most_one` | `propext`, `Classical.choice`, `Quot.sound` |
| `adr0068_i9_stack_le_consumed` | `propext`, `Classical.choice`, `Quot.sound` |
| `adr0068_i9_fuel_success_implies_unbounded` | `propext`, `Classical.choice`, `Quot.sound` |
| `adr0068_i9_unbounded_within_depth_implies_fuel` | `propext`, `Classical.choice`, `Quot.sound` |
| `adr0068_i9_agrees_with_fuel_within_256` | `propext`, `Classical.choice`, `Quot.sound` |
| `adr0068_i9_unbounded_accepts_257` | `propext`, `Classical.choice`, `Quot.sound` |

- `propext`: `simp` が等式や命題を書き換えるときに入る。
- `Classical.choice` と `Quot.sound`: `omega` が入れる（`omega` だけで示す定理も、この二つに依存する）。

どの定理も `sorryAx` に依存しない。

## 定義

既存の `CborToken`、`CborNode`、`CborNode.depth`、`listDepth`、`pairListDepth`、`decodeCborFuel`、`decodeArrayFuel`、`decodeMapFuel`、`maxCborDepth`、`nestArr` をそのまま使う。

```lean
inductive Frame where
  | arr (remaining : Nat) (acc : List CborNode)
  | mapKey (remaining : Nat) (acc : List (CborNode × CborNode))
  | mapVal (remaining : Nat) (acc : List (CborNode × CborNode))

def deliver : CborNode → List Frame → Option (CborNode ⊕ List Frame)
def step : List Frame → CborToken → Option (CborNode ⊕ List Frame)
def runFrames : List Frame → List CborToken → Option (CborNode × List CborToken)
def decodeUnbounded (tokens : List CborToken) : Option (CborNode × List CborToken) :=
  runFrames [] tokens
def stackAfter : List Frame → List CborToken → Option (List Frame)
```

- `Frame`: 読みかけの配列か map。`remaining` は残りの要素の数で、常に正である。`acc` は読んだ要素を逆順に持つ。map の鍵は、`decodeMapFuel` と同じくスカラーに限る。
- `deliver`: 読み終えた節を一番上の枠に渡す。枠が埋まれば閉じて、さらに下の枠に渡す。スタックが空なら根を返す。再帰はスタックのリストについて構造的である。
- `step`: トークンを一つ読み、スタックを更新する。
- `runFrames`: トークンの列についての構造的な再帰で `step` を繰り返す。`partial` も燃料も使わないので、Lean が定義を受理することが停止の証明になる。
- `stackAfter`: 列の前半を読み終えた時点のスタック。スタックの長さの定理を述べるために使う。

証明のために、次の private の定義を足した。
どれも補題の命題を短く書くためのもので、I9 の定理の命題には現れない。

```lean
private def resume : Option (CborNode ⊕ List Frame) → List CborToken →
    Option (CborNode × List CborToken)
  | none, _ => none
  | some (.inl n), rest => some (n, rest)
  | some (.inr fs), rest => runFrames fs rest

private def NotKey : List Frame → Prop
  | .mapKey _ _ :: _ => False
  | _ => True

private def ItemRun (tokens : List CborToken) : Prop
private def ArrayRun (tokens : List CborToken) : Prop
private def MapRun (tokens : List CborToken) : Prop
```

- `resume`: `step` の結果を受けて、`runFrames` の残りを続ける。`runFrames fs (t :: rest) = resume (step fs t) rest` が成り立つ。
- `NotKey`: スタックの一番上が map の鍵を待っていないこと。このとき、次のトークンは一つの節の始まりとして読まれる。
- `ItemRun tokens`: `NotKey` を満たす任意のスタックの上で `runFrames` が成功するなら、`tokens` の先頭から一つの節 `node` を読み切り、残りの列 `rem` は `tokens` より短く、`node.depth` 以上の任意の燃料で `decodeCborFuel` が同じ `(node, rem)` を返し、`runFrames` はその節を `deliver` に渡した続きと等しい、という性質。
- `ArrayRun tokens` と `MapRun tokens`: `ItemRun` の配列と map の版。一番上の枠が残り `n` 個の配列（鍵を待つ map）のとき、`runFrames` が成功するなら、`decodeArrayFuel`（`decodeMapFuel`）が読むのと同じ `n` 個の要素を読み切る。

## 結論の定理

範囲の中のほかの定理から使われない定理は、次の四つである。

- `adr0068_i9_decodeUnbounded_consumes`（1078 行）: 成功したら、残りの列は入力から 1 個以上を除いた後ろの部分である。成功する呼び出しは必ずトークンを読むことを示す（I9 の消費）。
- `adr0068_i9_stack_le_consumed`（1176 行）: `stackAfter [] pre = some fs` なら `fs.length ≤ pre.length` である（I9 のスタックの長さ）。
- `adr0068_i9_agrees_with_fuel_within_256`（1207 行）: 結果の木の深さが 256 以下のとき、`decodeCborFuel maxCborDepth tokens = some (node, rem)` と `decodeUnbounded tokens = some (node, rem)` が同値である（I9 の一致の結論）。
- `adr0068_i9_unbounded_accepts_257`（1215 行）: 257 段の入れ子の配列を受け付ける。深さを制限しないことの確かめである。

## 補題

| 補題 | 命題 | 使われる先 | 行 |
| --- | --- | --- | --- |
| `adr0068_i9_step_pushes_at_most_one` | 一歩で積む枠は高々一つである | `stackAfter_length` | 1084 |
| `adr0068_i9_fuel_success_implies_unbounded` | 任意の燃料で `decodeCborFuel` が成功すれば、`decodeUnbounded` も同じ結果を返す | `adr0068_i9_agrees_with_fuel_within_256`, `adr0068_i9_unbounded_accepts_257` | 1184 |
| `adr0068_i9_unbounded_within_depth_implies_fuel` | `decodeUnbounded` が成功し、木の深さが燃料以下なら、`decodeCborFuel` も同じ結果を返す | `adr0068_i9_agrees_with_fuel_within_256` | 1194 |
| `resume_inr`（private） | `resume (some (.inr fs)) rest = runFrames fs rest` | `fuel_array_runFrames`, `fuel_map_runFrames`, `runs_bounded` | 674 |
| `runFrames_cons`（private） | `runFrames fs (t :: rest) = resume (step fs t) rest` | `runFrames_consumes`, `fuel_item_runFrames`, `fuel_map_runFrames`, `itemRun_of`, `runs_bounded` | 677 |
| `step_of_notKey`（private） | `NotKey fs` なら、`step fs` はスカラー、空の容器、空でない容器のトークンを、節の始まりとして読む | `fuel_item_runFrames`, `itemRun_of`, `adr0068_i9_step_pushes_at_most_one` | 688 |
| `deliver_length`（private） | `deliver n fs = some (.inr fs')` なら `fs'.length ≤ fs.length` | `adr0068_i9_step_pushes_at_most_one` | 700 |
| `runFrames_consumes`（private） | 任意のスタックで `runFrames` が成功すれば、残りは入力から 1 個以上を除いた後ろの部分である | `adr0068_i9_decodeUnbounded_consumes` | 723 |
| `fuel_item_runFrames`（private） | `decodeCborFuel fuel tokens = some (node, rem)` なら、`NotKey` を満たす任意のスタック `fs` で `runFrames fs tokens = resume (deliver node fs) rem` | `adr0068_i9_fuel_success_implies_unbounded`, `fuel_array_runFrames`, `fuel_map_runFrames` | 744 |
| `fuel_array_runFrames`（private） | `decodeArrayFuel fuel n tokens = some (items, rem)` で `0 < n` なら、`runFrames (.arr n acc :: fs) tokens = resume (deliver (.array (acc.reverse ++ items)) fs) rem` | `fuel_item_runFrames` | 807 |
| `fuel_map_runFrames`（private） | `decodeMapFuel fuel n tokens = some (entries, rem)` で `0 < n` なら、`runFrames (.mapKey n acc :: fs) tokens = resume (deliver (.map (acc.reverse ++ entries)) fs) rem` | `fuel_item_runFrames` | 841 |
| `itemRun_of`（private） | 先頭を除いた列で `ArrayRun` と `MapRun` が成り立てば、`ItemRun tokens` が成り立つ | `runs_bounded` | 914 |
| `runs_bounded`（private） | 長さ `N` 以下の任意の列で、`ItemRun`、`ArrayRun`、`MapRun` が成り立つ | `adr0068_i9_unbounded_within_depth_implies_fuel` | 971 |
| `stackAfter_length`（private） | `stackAfter fs pre = some fs'` なら `fs'.length ≤ fs.length + pre.length` | `adr0068_i9_stack_le_consumed` | 1155 |

`fuel_item_runFrames`、`fuel_array_runFrames`、`fuel_map_runFrames` は、`decodeCborFuel`、`decodeArrayFuel`、`decodeMapFuel` と同じ形の相互再帰で示した。

## 依存関係

次の図は、ソースの参照と `#print axioms` に基づく実際の依存関係である。
実線は参照（定理から定理）を、点線は、ほかの補題を経由せずに公理を入れる補題への公理依存を示す。
実線をたどった先の定理も、同じ公理に依存する。
定義（`Frame`、`deliver`、`step`、`runFrames`、`decodeUnbounded`、`stackAfter`、既存の `decodeCborFuel` など）への参照は、図を読みやすくするために省いた。
[ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md) より前からある補題は、`nestArr_accepts` のように、使われたものだけを図に出す。
`sorry` に感染した定理は無い。

```mermaid
flowchart TB
  subgraph axioms["公理"]
    propext["propext"]
    choice["Classical.choice"]
    quot["Quot.sound"]
  end
  resumeInr["resume_inr"]
  cons["runFrames_cons"]
  notKey["step_of_notKey"]
  dlen["deliver_length"]
  rcons["runFrames_consumes"]
  fitem["fuel_item_runFrames"]
  farr["fuel_array_runFrames"]
  fmap["fuel_map_runFrames"]
  itemRun["itemRun_of"]
  runs["runs_bounded"]
  salen["stackAfter_length"]
  nestAcc["既存: nestArr_accepts"]
  consumes["adr0068_i9_decodeUnbounded_consumes"]
  pushes["adr0068_i9_step_pushes_at_most_one"]
  stack["adr0068_i9_stack_le_consumed"]
  f2u["adr0068_i9_fuel_success_implies_unbounded"]
  u2f["adr0068_i9_unbounded_within_depth_implies_fuel"]
  agree["adr0068_i9_agrees_with_fuel_within_256"]
  a257["adr0068_i9_unbounded_accepts_257"]
  propext -.-> cons
  propext -.-> dlen
  choice -.-> dlen
  choice -.-> fitem
  choice -.-> farr
  choice -.-> fmap
  choice -.-> itemRun
  quot -.-> dlen
  quot -.-> fitem
  quot -.-> farr
  quot -.-> fmap
  quot -.-> itemRun
  cons --> rcons
  rcons --> consumes
  notKey --> pushes
  dlen --> pushes
  pushes --> salen
  salen --> stack
  cons --> fitem
  notKey --> fitem
  farr --> fitem
  fmap --> fitem
  fitem --> farr
  fitem --> fmap
  cons --> fmap
  resumeInr --> farr
  resumeInr --> fmap
  fitem --> f2u
  cons --> itemRun
  notKey --> itemRun
  itemRun --> runs
  cons --> runs
  resumeInr --> runs
  runs --> u2f
  f2u --> agree
  u2f --> agree
  f2u --> a257
  nestAcc --> a257
```

## 証明の方針

- 一致の片方向（`adr0068_i9_fuel_success_implies_unbounded`）は、「`NotKey` を満たす任意のスタックの上で、燃料つきの復号器が読む部分木を `runFrames` も読み切り、`deliver` に渡す」形に一般化した `fuel_item_runFrames` を、燃料の復号器と同じ相互再帰で示した。スタックを空にすると結論になる。
- 一致の逆方向（`adr0068_i9_unbounded_within_depth_implies_fuel`）は、`runs_bounded` で、`runFrames` が成功した列から節を切り出し、その節の深さ以上の任意の燃料で `decodeCborFuel` が同じ結果を返すことを示した。帰納法は列の長さの上限 `N` についてであり、配列と map の要素を読むたびに列が短くなることを使う。燃料を「深さ以上の任意の値」として持ち回るので、燃料の単調性の補題は要らない。
- スタックの長さは、`adr0068_i9_step_pushes_at_most_one` を使い、任意の初期スタックに一般化した `stackAfter_length` を列の前半についての帰納法で示した。
- 消費の定理は、`runFrames` を任意のスタックに一般化した `runFrames_consumes` を、トークンの列についての帰納法で示した。
- 257 段を受け付ける定理は、設計では `nestArr k` についての帰納法を予定していたが、既存の `nestArr_accepts`（燃料 `k` で `nestArr k` を受け付ける）と `adr0068_i9_fuel_success_implies_unbounded` を組み合わせて示した。`decide` は使っていない。

## `sorry` の位置と感染

範囲の中に `sorry` と `admit` は無い。
`sorryAx` に依存する定理も無い。

## 未確認の範囲

無い。`lean formal/Cbor.lean` と上の `#print axioms` を、Lean 4.7.0 で実行した。
