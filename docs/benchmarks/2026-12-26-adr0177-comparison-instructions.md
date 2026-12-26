# [ADR 0177](../adr/0177-judge-comparison-cost-by-instructions.md) の命令数と関数出力の比較

## 概要

[ADR 0177](../adr/0177-judge-comparison-cost-by-instructions.md) の手順で、比較演算をインスタンスに委ねる変更の前後を命令数で比較した。
命令数の増加は6ケースとも各ケースの許容幅以内だった。
未使用の呼び出し元を除く例外については、辞書渡しの第2段階を入れる前後の既存の関数出力を照合した。

## 測定経路

```mermaid
flowchart TD
  Source["同じ Emet 入力"] --> Base["変更前のリリースビルド"]
  Source --> Changed["変更後のリリースビルド"]
  Base --> Counts["命令数と時間を交互に記録"]
  Changed --> Counts
```

## 環境と方法

計算機は Apple M1 Max、OS は macOS 27.0（arm64）である。
比較前は Emet `2815a9e4`、比較後は `8b2cac6a` のリリースビルドを使った。
評価器は、同じプロセスで標準ライブラリを使う短い式を一度評価してから、入力の解析、検査、評価の間の `proc_pid_rusage` の退役命令数を読んだ。
ネイティブは各版で `emet build --emit exe` した実行ファイルを `/usr/bin/time -l` で動かし、プロセス全体の退役命令数を読んだ。

比較前の版同士を交互に11回ずつ実行する組を5組計り、命令数の中央値の差の割合の最大を揺れとした。
比較前と比較後も交互に11回ずつ実行した。
揺れが5%を超えた場合は判定せず、そうでない場合は命令数の増加が `max(3%, 2 × 揺れ)` を超えないことを確認する。

入力は1,000,000回の整数比較ループ、1,000,000要素のリストの等値比較を5回、100,000要素の `List.sort`、100,000組の `Map.fromList` である。
ループの各反復は `n == 500000` と `n < 1000` を計算する。
リストの差は最後の要素に置いた。
ソートとマップのキーには、種を1とする漸化式 `(seed * 1103515245 + 12345) mod 2147483648` を使った。

## 関数出力の比較

[ADR 0154](../adr/0154-pass-dictionaries-for-growing-types.md) の第2段階を含まない `b2db76b` と、含む `081c3da` の保存済み出力を照合した。
両方で関数の出力まで進んだ Emet の820ファイルと Golem の106ファイルは、全件が一致した。
Rust の10試験から取り出した入力は、両方で関数まで進んだ698件のうち691件が一致した。
差のあった7件のうち5件は、増える型変数か特殊化の上限にかかるため対象外である。
残る2件は非公開の未使用関数が一つずつ消え、出力の関数数が5から4になった。
未使用の呼び出し元を除く処理だけを無効にした試作の出力は、両件とも変更前とバイト単位で一致した。

## 命令数と時間

命令数と時間は、それぞれ変更の前後の11回の中央値である。
時間の単位は秒である。
命令数の揺れは最大1.904%だった。Map.fromList の許容幅は3.809%、他の5ケースは3%だった。

| 処理 | 経路 | 変更前の命令数 | 変更後の命令数 | 増減 | 揺れ | 時間の前 / 後（秒） | 判定 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| 整数比較ループ | 評価器 | 38,259,474,968 | 38,621,508,427 | +0.946% | 0.101% | 4.1426 / 4.0662 | 通過 |
| 整数比較ループ | ネイティブ | 102,410,131 | 102,412,574 | +0.002% | 0.045% | 0.0134 / 0.0132 | 通過 |
| リストの等値比較 | 評価器 | 67,407,860,353 | 67,970,138,154 | +0.834% | 0.253% | 5.3733 / 5.4044 | 通過 |
| リストの等値比較 | ネイティブ | 606,485,079 | 606,286,365 | -0.033% | 0.043% | 0.0456 / 0.0446 | 通過 |
| List.sort | 評価器 | 11,686,793,908 | 11,032,072,767 | -5.602% | 0.047% | 0.8254 / 0.8050 | 通過 |
| Map.fromList | 評価器 | 15,691,833,011 | 15,236,122,825 | -2.904% | 1.904% | 1.5138 / 1.5733 | 通過 |

## 再現

以下の計測器を各版の `examples/a6run.rs` に置く。
同じコンパイラで `cargo +stable build --release --locked --bin emet --example a6run` を実行する。
評価器は `target/release/examples/a6run <入力>.emet` で計測する。
ネイティブは `target/release/emet build <入力>.emet --emit exe -o ./native-run` と `/usr/bin/time -l ./native-run` の順で実行する。

```rust
//! Scratch: the time and the instructions of one evaluation, without the parse of the library.
#![allow(unsafe_code)]
use emet::eval::{EvalConfig, compile_and_eval};
unsafe extern "C" { fn proc_pid_rusage(pid: i32, flavor: i32, buf: *mut u64) -> i32; fn getpid() -> i32; }
fn usage() -> (u64, u64) { let mut b = [0u64; 64]; unsafe { assert_eq!(proc_pid_rusage(getpid(), 4, b.as_mut_ptr()), 0) }; (b[2 + 29], b[2] ) }
fn main() {
    let path = std::env::args().nth(1).unwrap();
    let src = std::fs::read_to_string(&path).unwrap();
    let run = |s: &str| compile_and_eval("a.emet", s, "main", vec![], &EvalConfig { step_limit: u64::MAX, ..EvalConfig::default() }).map(|r| format!("{:?}", r.value)).unwrap_or_else(|b| panic!("{:?}", b.resolve()));
    run("import std::List\nimport std::Map\n\npub main :: Int\nmain = 1\n");
    let a = usage(); let t = std::time::Instant::now();
    let v = run(&src);
    let e = t.elapsed(); let b = usage();
    println!("{} {} {v}", e.as_secs_f64(), b.0 - a.0);
}
```

### `loop.emet`

```haskell
count :: Int -> Int -> Int
count n acc = n <= 0 ? acc : count (n - 1) (acc + (n == 500000 ? 1 : 0) + (n < 1000 ? 1 : 0))

pub main :: Int
main = count 1000000 0
```

### `list.emet`

```haskell
build :: Int -> List Int -> List Int
build n acc = n <= 0 ? acc : build (n - 1) (n : acc)

repeat :: Int -> List Int -> List Int -> Int -> Int
repeat k xs ys acc = k <= 0 ? acc : repeat (k - 1) xs ys (acc + (xs == ys ? 1 : 2))

pub main :: Int
main = repeat 5 (build 999999 [1]) (build 999999 [2]) 0
```

### `sort.emet`

```haskell
import std::List

numbers :: Int -> Int -> List Int -> List Int
numbers n seed acc = n <= 0 ? acc : numbers (n - 1) (Integral.mod (seed * 1103515245 + 12345) 2147483648) (seed : acc)

pub main :: Int
main = List.length (List.sort (numbers 100000 1 []))
```

### `map.emet`

```haskell
import std::Map

pairs :: Int -> Int -> List (Int, Int) -> List (Int, Int)
pairs n seed acc = n <= 0 ? acc : pairs (n - 1) (Integral.mod (seed * 1103515245 + 12345) 2147483648) ((seed, n) : acc)

pub main :: Int
main = Map.size (Map.fromList (pairs 100000 1 []))
```

## 限界

同じ計算機でほかの作業が動いていたため、時間は合否の判定に使わない。
ディスク不足で中断したケースは再開し、成功した試行の組だけを集計した。
6ケースの測定結果は計測環境の `.wip/0177-a6-measurements.jsonl` に保存した。
後続の標準ライブラリ変更を含む現行版の性能は、この比較の対象外である。

## 参考文献

- [ADR 0152 の受けいれ条件とテスト設計](../adr/0152-use-instances-in-comparison-operators.md)
- [ADR 0154 の不変条件とテスト設計](../adr/0154-pass-dictionaries-for-growing-types.md)
- [ADR 0177 の測定手順](../adr/0177-judge-comparison-cost-by-instructions.md)
