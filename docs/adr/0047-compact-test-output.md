# ADR 0047: emet test で人間向け表示と AI 向けの短い失敗報告を選ぶ

Status: accepted-pending

## 文脈

テストが数百件成功して一件だけ失敗したとき、AI に渡すログには修正箇所と再現に必要な情報を残したい。

## 調査した事項

[ランナー](../../src/testing/runner.rs) は TestReport の各結果に ID、判定、時間と任意のメッセージを持つ。
[ヘルプ](../../src/testing/mod.rs) には human と json があり、timings にも同名の選択肢がある。

## 実装すること

既定の human は各件の判定、所要時間、失敗の詳細と集計を示し、既存の json も保持する。
明示した `--format ai` では標準出力に UTF-8 の JSON Lines を書く。
時刻、端末色、所要時間、成功の個別行とキャッシュの情報を省く。
テスト内の標準出力を混ぜず、プロファイルは指定時だけ標準エラー出力に送る。

### アルゴリズム（失敗報告の生成）

テストの登録時にパッケージ相対パスと 1 始まりの行と列を保持し、アサーションで期待値と実測値を別々に受け取る。
表示済みの文章を解析して値を復元しない。
定義順に失敗とタイムアウトを一件一行で出し、最後に必ず集計を一行出す。
依存先の失敗でスキップした件数を集計に残す。
前処理で実行できないときは標準エラーに既存の診断を出し、成功を示す集計を作らない。

expected、actual、counterexample、message の各値は UTF-8 で先頭 256 バイト以内の最長の文字列に切り、切ったキーを cut に並べる。
ID、位置、診断コードとシード値は切らない。
同じ入力、シード値、並列度とテスト選択で human を指定して再実行すれば、短縮前の報告を読める。
値が得られない任意欄と空の cut は省く。
出力に含む原稿の断片や反例はデータとして JSON エスケープし、外部送信は行わない。

## 実装しないこと

`emet test timings` の形式は増やさない。
`--list` と ai の併用は引数エラーとする。
特定のトークナイザーに依存しない。

## 型とデータ構造

```text
Failure = {id: Text, status: fail | timeout, at?: (Path, Nat, Nat),
           code?: Text, expected?: Text, actual?: Text, counterexample?: Text,
           message?: Text, cut?: List<Text>}
Summary = {v: 1, seed: DecimalString, jobs: Nat, pass: Nat, fail: Nat,
           timeout: Nat, skip: Nat}
```

各行は上のキー順で空白を挟まず、タプルを配列にし、LF で終える。
seed は 64 ビットの値を保つため十進文字列にする。
message は構造化した値で説明できない原因に限る。

## CLI の呼び出しとヘルプ

```sh
emet test examples/tests/Double.emet --format ai --seed 7 -j 1
emet test examples/tests/Double.emet --format human --seed 7 -j 1
emet test --help
```

ヘルプの該当箇所を次のようにする。

```text
Usage: emet test [<PATH>...] [OPTIONS]
      --format <FMT>  Output format: human (default), json or ai (failures and summary as JSON Lines)
```

[ADR 0046](0046-executable-examples.md) のコード例で期待値を 5 に変えた場合の出力例を示す。

```jsonl
{"id":"double/pair","status":"fail","at":["examples/tests/Double.emet",11,16],"expected":"5","actual":"4"}
{"v":1,"seed":"7","jobs":1,"pass":1,"fail":1,"timeout":0,"skip":0}
```

## 不変条件

- I1: 表示形式を変えても同じ実行結果の成否、件数と終了コードは変わらない。
- I2: ai は失敗とタイムアウトの合計に一を足した行数になり、同じ結果と設定から同じバイト列を得る。
- I3: 短縮した値だけが cut に現れ、全行が JSON として復号できる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空または全件成功 | 集計一行 | I1, I2 |
| 失敗一件とタイムアウト一件 | 定義順の二行と集計、終了 1 | I1, I2 |
| 256 バイトの値 | 省略なし | I3 |
| 255 バイトの直後に漢字一字 | 漢字の手前で切り、キーを記録 | I3 |

## 受けいれ条件

- A1: 成功 100 件と失敗一件で ai が human と json の両方より短く、失敗を同じシード値で再現できる。

## テスト設計

`adr0047_i1_formats` は三形式の判定と終了コード、無効な併用の終了 2 を照合する。
`adr0047_i2_order` は完了順と時間だけを変え、空の結果と複数失敗の出力を比較する。
`adr0047_i3_utf8` は境界の前後、改行と引用符を含む文字列を復号する。
`adr0047_a1_replay` は三形式の UTF-8 バイト数を比較し、最大の 64 ビット符号なし整数をシード値として反例を再現する。

## トレードオフ

成功行を省くと入力を短くできる一方、成功した各テストの名前を見るには human か json を使う必要がある。

## 参考文献

なし
