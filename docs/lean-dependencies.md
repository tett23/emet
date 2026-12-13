# Lean の依存関係: 再帰を使わない CBOR 復号器（Emet ADR 0068）

- 調べたコミット: `bf21999` に、この文書と骨組みを足したもの
- Lean: `Lean (version 4.7.0, aarch64-apple-darwin, commit 6fce8f7d5cd1, Release)`
- 範囲: `formal/Cbor.lean` のうち、[ADR 0068](https://github.com/tett23/emet/pull/85) で足す宣言
- 更新した日付: 2026-12-14

この文書は、証明を書く前の設計のレビュー用である。
新しく足す定理の証明は `by sorry` で仮置きしてあり、`lean formal/Cbor.lean` は定義と命題を受理する（`sorry` の警告 6 件のほかに誤りなし）。

## 公理

新しい公理は足さない。
証明は、Lean の標準の公理（`propext` など、`simp` と `omega` が使うもの）だけに依存する予定である。
今は、仮置きの `sorry` によって `sorryAx` にも依存する。

## 定義

既存の `CborToken`、`CborNode`、`CborNode.depth`、`decodeCborFuel`、`maxCborDepth`、`nestArr` をそのまま使う。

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

## 定理

| 定理 | 命題 | 役割 |
| --- | --- | --- |
| `adr0068_i9_decodeUnbounded_consumes` (sorry) | 成功したら、残りの列は入力から 1 個以上を除いた後ろの部分である | 消費（成功する呼び出しは必ずトークンを読む。停止そのものは、`runFrames` の定義が受理されることで示される） |
| `adr0068_i9_step_pushes_at_most_one` (sorry) | 一歩で積む枠は高々一つである | スタックの長さの補題 |
| `adr0068_i9_stack_le_consumed` (sorry) | `stackAfter [] pre = some fs` なら `fs.length ≤ pre.length` | スタックの長さ |
| `adr0068_i9_fuel_success_implies_unbounded` (sorry) | 任意の燃料で `decodeCborFuel` が成功すれば、`decodeUnbounded` も同じ結果を返す | 一致（片方向） |
| `adr0068_i9_unbounded_within_depth_implies_fuel` (sorry) | `decodeUnbounded` が成功し、木の深さが燃料以下なら、`decodeCborFuel` も同じ結果を返す | 一致（逆方向） |
| `adr0068_i9_agrees_with_fuel_within_256` (sorry) | 結果の木の深さが 256 以下のとき、`decodeCborFuel maxCborDepth tokens = some (node, rem)` と `decodeUnbounded tokens = some (node, rem)` が同値 | 一致（ADR 0068 I9 の結論） |
| `adr0068_i9_unbounded_accepts_257` (sorry) | 257 段の入れ子の配列を受け付ける | 深さを制限しないことの確かめ |

`adr0068_i9_agrees_with_fuel_within_256` 自体は `sorry` を持たず、二つの補題を組み合わせるだけである。
補題が `sorry` なので、表では感染として「(sorry)」を付けた。

## 依存関係（予定）

裸の `by sorry` からは依存先を取り出せないので、次の図は設計に基づく予定の依存関係である。
実線は参照（定義から定理、定理から定理）を、`sorry` に感染した定理は色を変えて示す。
新しい公理が無いので、公理の段と点線は無い。

```mermaid
flowchart TB
  classDef sorry fill:#fde2e2,stroke:#c0392b
  defs["定義: Frame, deliver, step, runFrames, decodeUnbounded, stackAfter"]
  fuel["既存: decodeCborFuel, maxCborDepth, CborNode.depth, nestArr"]
  consumes["adr0068_i9_decodeUnbounded_consumes (sorry)"]:::sorry
  pushes["adr0068_i9_step_pushes_at_most_one (sorry)"]:::sorry
  stack["adr0068_i9_stack_le_consumed (sorry)"]:::sorry
  f2u["adr0068_i9_fuel_success_implies_unbounded (sorry)"]:::sorry
  u2f["adr0068_i9_unbounded_within_depth_implies_fuel (sorry)"]:::sorry
  agree["adr0068_i9_agrees_with_fuel_within_256 (sorry)"]:::sorry
  a257["adr0068_i9_unbounded_accepts_257 (sorry)"]:::sorry
  defs --> consumes
  defs --> pushes
  pushes --> stack
  defs --> f2u
  fuel --> f2u
  defs --> u2f
  fuel --> u2f
  f2u --> agree
  u2f --> agree
  defs --> a257
  fuel --> a257
```

## 証明の進め方（予定）

- 一致の二つの補題は、`decodeCborFuel`、`decodeArrayFuel`、`decodeMapFuel` の相互再帰に合わせ、「任意のスタック `fs` の上で、部分木を読み終えると `deliver` に渡す」形に一般化して、燃料についての帰納法で示す。
- スタックの長さは、`adr0068_i9_step_pushes_at_most_one` を使い、列の前半の長さについての帰納法で示す。
- 消費の定理は、`runFrames` を任意のスタックに一般化し、トークンの列についての帰納法で示す。
- 257 段を受け付ける定理は、任意の `k` について `nestArr k` を受け付けることを `k` についての帰納法で示し、`k = 257` に当てはめる。`decide` は 257 段の展開が重いので使わない。
