# GHC の GC 設計から Emet の評価環境の回収を考える

## 概要

Emet の Rust 評価器では、まず局所定義と環境の間の強参照の循環を解く価値がある。
整数を返す評価を各 32 回終えた後、未使用のサンク、局所関数、局所再帰関数の三例では、それぞれ 32 個の局所環境が残った。
評価済みの整数を記憶したサンクでは一つも残らなかった。
この差は評価結果の正しさを調べる既存テストだけでは見つからない [E1, E2]。

最初の試作には、局所定義を環境から切り離し、必要なときだけ環境付きの値を作る方式を勧める。
それでも長い評価中に到達不能な循環が蓄積するなら、評価器ごとに独立した非移動式マーク・スイープを比較対象にする。
GHC のハング報告から得られる教訓は、回収のために停止させる実行単位と解放する実行単位を一致させることにある [H1]。
本調査では方式を採択しておらず、速度や常駐メモリの改善幅も未測定である。

## 範囲と方法

2026 年 12 月 13 日に Emet の直接評価、mimoid が生成するコード、ホスト側の GHC ランタイム（RTS）を分けて調べた。
Emet の Cargo.lock が指定する mimoid と手元のコミットが一致することを確かめた。
ローカルのソースでは `WhereFrame`、`captured_env`、`ThunkState`、`DropReuse`、`reset_heap`、`stopAllCapabilities` を検索した。
GHC の公式ガイドと実装、指定の再現報告と修正案、Rust の公式解説、循環回収の論文を照合した。
GHC のソースは [G2] のスナップショットで、リリース別の再現件数は報告者の記録による。

## 詳細

### 同じ Emet のプログラムでも実行経路で回収方式が変わる

| 経路 | 確認した仕組み | 今回の観察が及ぶ範囲 |
| --- | --- | --- |
| Rust の CEK 評価器 | 制御、環境、継続を明示し、環境やサンクなどを `Rc` で共有する [E1] | 局所環境の生存を直接観測した |
| mimoid の Wasm とネイティブ出力 | mSSA で参照カウントと再利用の命令を挿入する [M1] | 生成コードの回収量は未測定 |
| GHC で動く呼び出し元 | RTS が Haskell ヒープの到達可能性を調べる [G1, G2] | ホストの GC は Rust の強参照の循環を切れない |

Wasm は解放時に対象サイズの領域を 8 クラスの空きリストへ戻す。
埋め込み用の `__mimoid_reset_heap` はヒープ位置と空きリストを初期化する [M1]。
戻り値やホストに渡したポインターが生きている間にこれを呼ぶと、領域の再利用で値を壊し得る。
生成コードでは再利用率、ヒープ上限到達時の診断、ホストが値を保持する期間を個別に試験する必要がある。

### GHC は短命な値の回収と古い世代の停止時間を分けて扱う

GHC 9.10.3 の既定は世代別コピー GC である [G1]。
通常の小さな割り当てには実行単位である Capability に対応した nursery を使う。
若い世代の回収では、ルートと古い世代からの参照を手掛かりに生きた値を退避し、退避先の参照をさらにたどる [G2]。
短命な値が多ければ退避する量は少ないが、生き残る値が多いとコピーと参照の更新が増える。

`--nonmoving-gc` は最古世代に並行マーク・スイープを使う [G1, G2]。
若い世代の回収、スナップショットの準備、ルート収集ではアプリケーションを停止する。
並行マーキング中は書き込みバリアで参照の変更を記録し、最後に再び停止して記録を取り込み、領域を並行して掃除する。
Emet で同じ構成を採ると、サンクが結果を記憶するたびに、回収中の更新と世代をまたぐ参照の両方を扱う必要がある。

### 次の GC が戻らない場合と同期が遅れる場合

[H1] の #28109 では、二つの `setNumCapabilities` が重なると、一方が全 Capability を確保する前に読んだ個数が古くなる。
その間に他方が個数を増やすと、古い個数を使う解放処理が一部を取り残す。
次の GC は所有者が戻らない Capability を待ち得る。
[G2] の `Schedule.c` でも 2272 行で個数を読み、2297 行で停止し、2371 行で保存済みの個数を解放処理に渡す。
報告のパッチは停止後に個数を読み直し、変更不要になった経路でも解放する。

報告者の Apple Silicon 10 コア、GHC 9.10.3、`-O1 -threaded -rtsopts`、起動時 `-N1` の結果を抜粋する [H1]。
時間切れの後も CPU を消費していた試行はハング件数から除いている。

| 条件 | 正常終了 | idle_hang | busy_timeout |
| --- | ---: | ---: | ---: |
| 並行して増加 | 1 | 198 | 1 |
| 並行して増加し GC を逐次化（`-qg`） | 3 | 96 | 1 |
| 増加操作を一つの MVar で直列化 | 116 | 0 | 84 |

`-qg` でもハングが残り、直列化した標本にも時間切れがある。
#28110 はタイマーを止めた区間に I/O マネージャーへの通知が入り、停止要求への応答が遅れる別の報告である [H2]。
両件の現行リリースでの修正状況は未確認である [U1]。
GHC ホストでは起動時に並列度を決め、動的変更が必要ならプロセス内の全呼び出し元を一つの調停箇所に集める案がある。
一部の呼び出し元だけを直列化しても競合を排除できない。

### Emet では評価が正常に終わっても環境が残る

`build_where_env` は束縛表を持つ環境を作り、その環境を捕捉した値を同じ表に挿入する [E1]。
図の矢印は強参照を含む所有関係を表す。
破線は今回の試験で観測に使った弱参照である。

```mermaid
flowchart TD
  Probe[観測用 Weak] -.-> E[WhereFrame]
  E --> B[束縛表]
  B --> T[未評価のサンク]
  T -->|env| E
  B --> F[PartialFn と FnDef]
  F -->|captured_env| E
  E --> P[親環境]
```

サンクは評価に入ると `Pending` から `Busy` に変わり、完了時に `Done` に結果を保存する。
結果が整数なら、この経路で元の環境への参照が消える。
使わないサンクは `Pending` のままで、局所関数は呼び出した後も定義が環境を捕捉している。
参照カウントはこの循環だけでもゼロにならない [R1]。
`E04102` は評価中のサンクを再び要求したときの診断であり、正常終了後の所有関係を検査しない。

| 入力の種類 | 戻り値 | 作成した環境 | 評価結果の破棄後に生存 | 試験で束縛表を空にした後 |
| --- | ---: | ---: | ---: | ---: |
| 評価したサンク | 11 | 32 | 0 | 0 |
| 未使用のサンク | 11 | 32 | 32 | 0 |
| 非再帰の局所関数 | 11 | 32 | 32 | 0 |
| 再帰する局所関数 | 11 | 32 | 32 | 0 |

最後の列は循環の経路を切り分ける対照実験である。
実際の評価器で関数から戻るたびに表を消すと、外へ返したクロージャや中断した継続が後で必要とする束縛まで失う。
モジュール環境にも類似の構造があるが、今回の計測点は局所環境に限った [E1]。

### 回収方式を選ぶ条件

| 候補 | 今回の例に対する効果 | 費用と判断条件 |
| --- | --- | --- |
| 参照カウントを保ち、局所定義の所有関係を変える | 未評価の定義と局所関数からの戻り辺を除ける | 評価済みの値が環境を捕捉する場合は別途試験する |
| 評価ごとのアリーナと一括解放 | 評価内に閉じる循環をまとめて破棄できる | 長い評価の途中では空きが戻らず、外へ返す値の移送が必要になる |
| 参照カウントと循環候補の試行削除 [B1] | 候補部分グラフ内の参照を仮に引き、外部参照が残る部分を救える | 全ての所有辺の列挙と候補管理が要り、通常の Rust の `Rc` だけでは完結しない |
| 評価器内の非移動式マーク・スイープ | 到達不能になった相互参照を評価途中でも回収できる | ルート列挙、空き領域管理と停止時間の測定が必要になる |
| GHC 型の世代別コピーと並行回収 | 短命な値が多い場合に若い世代だけを回収できる | 移動時の参照更新、書き込みバリア、同期が必要で、生存率と停止時間の証拠が足りない |

最初の試作では束縛表に局所関数のテンプレートとサンクの式を置き、名前を解決した時点でその定義の環境を渡す。
呼び出し元の環境を使うと同名の変数を誤って参照するため、定義側のフレームを使う。
外へ出る部分適用値には強参照を残し、サンクの評価状態と結果は呼び出しごとの一つのセルで共有する。
`Done` が同じ環境を参照するクロージャを含む場合には再び循環し得るため、この試作で一般の循環を解決したとはみなせない。

次の候補では、評価器が所有するスロットを世代番号付きハンドルで参照し、割り当て量が一定値を超えた後の安全な CEK ステップ境界で回収する。
制御中の値、現在の環境、継続とハンドラー、評価中のサンク、モジュールキャッシュ、ホストの再入中に退避した値をルートに含める。
マークには明示的な作業リストを使い、無効なハンドルの再利用を検出する。
回収中にホストを呼び戻さず、他の評価器の停止も待たない。
時刻やスレッドの順序で回収を始めず、回収作業を言語の評価ステップと分ける。

## 再現と残る問い

### 局所環境の生存を調べる

Darwin arm64、rustc 1.100.0、既定機能で [E1] の作業用コピーに観測点を加えた。
`src/eval.rs` の `build_where_env` で `drop(map_ref);` の直後に次の一行を置き、同じファイルの末尾にテストを足す。
`Weak` 自体は管理領域を保持するため、数えたのは値に対して `upgrade` が成功した個数であり、解放バイト数ではない。

```rust
PROBE.with(|p| p.borrow_mut().push(Rc::downgrade(&where_env.0)));
```

```rust
thread_local! { static PROBE: RefCell<Vec<std::rc::Weak<EnvNode>>> = RefCell::new(Vec::new()); }
#[test]
fn probe_local_env() {
    for (label, body) in [
        ("forced", "a where { a = 11 }"),
        ("unused", "11 where { a = 12 }"),
        ("local", "f 10 where { f x = x + 1 }"),
        (
            "recursive",
            "f 10 where { f :: Int -> Int\n    f n = case n of { 0 -> 1; _ -> 1 + f (n - 1) } }",
        ),
    ] {
        let src = format!(
            "pub main :: Int\nmain = {}\n",
            body.replace("where { ", "\n  where {\n    ")
                .replace(" }", "\n  }")
        );
        for _ in 0..32 {
            let result =
                compile_and_eval("probe.emet", &src, "main", vec![], &EvalConfig::default())
                    .unwrap();
            assert_eq!(result.value, Value::Int(BigInt::from_i64(11)));
        }
        PROBE.with(|p| {
            let mut v = p.borrow_mut();
            println!(
                "{} total={} alive={}",
                label,
                v.len(),
                v.iter().filter(|w| w.upgrade().is_some()).count()
            );
            for w in v.iter() {
                if let Some(e) = w.upgrade() {
                    if let EnvNode::WhereFrame { bindings, .. } = &*e {
                        bindings.borrow_mut().clear();
                    }
                }
            }
            println!(
                "after={}",
                v.iter().filter(|w| w.upgrade().is_some()).count()
            );
            v.clear();
        });
    }
}
```

Emet の作業用コピーのルートで次を実行した。
後半の既存テストはそれぞれ 1 件が成功した。

```sh
export CARGO_PROFILE_TEST_OPT_LEVEL=0 CARGO_PROFILE_TEST_DEBUG=0
cargo test --locked --offline --lib probe_local_env -- --nocapture
cargo test --locked --offline --test adr0041 adr0041_i3
cargo test --locked --offline --test adr0001 adr0001_i2
```

観測用テストの出力を示す。

```text
forced total=32 alive=0
after=0
unused total=32 alive=32
after=0
local total=32 alive=32
after=0
recursive total=32 alive=32
after=0
```

### 次の比較で必要な証拠

同じ入力で現行版と試作版を比較し、上の四例で評価後に残る局所環境がゼロになることを最初に確かめる。
次に局所関数を返して後から呼ぶ例、相互再帰、サンクからクロージャを返す例、継続の再開、ホストの再入、エラー終了、凍結と復元を試す。
戻り値、効果の順序、メモ化回数、診断、ステップ上限の境界と出力バイト列を照合する [E2]。
評価を反復する場合と一度の長い評価を分け、最大生存量、割り当て量、停止時間の分布、経過時間を同じ入力で測る。
今回の試験だけでは実原稿での頻度、親環境の保持量、生成コードの循環、方式間の性能差は分からない。

## 参考文献

参照日はすべて 2026 年 12 月 13 日である。

- [E1] tett23, Emet `e0531110e8a89cf6205de4332e59423969b30a9c`、[評価器](../../src/eval.rs) 456–555、1167–1388、2701–2778、3873–3901、5008–5046、5268、13283 行以降、および [Cargo.lock](../../Cargo.lock)。
- [E2] Emet [ADR 0041](../adr/0041-cek-eval-non-cloning-ir-and-env-cache.md) I1–I3、[テスト](../../tests/adr0041.rs) 401 行以降、[ADR 0001 のテスト](../../tests/adr0001.rs) 113 行以降、[ADR 0025](../adr/0025-mimoid-library-backend-and-mcor-v2.md) I4。
- [M1] tett23, [mimoid 840acc99](https://github.com/tett23/mimoid/tree/840acc992e32eb277ff0b87a64a1049c68bde672)、docs/specifications.md 55–58、76 行、src/wasm.rs 868–869、1255–1402 行、src/wasm_embed.rs 458–480 行、src/native/aarch64.rs 932–1079 行、src/native/x86_64.rs 902–1051 行。
- [G1] GHC Team, [GHC 9.10.3 User’s Guide](https://downloads.haskell.org/ghc/9.10.3/docs/users_guide/runtime_control.html)、RTS の `--copying-gc` と `--nonmoving-gc`。
- [G2] GHC Team, [GHC 9c726e17](https://github.com/ghc/ghc/tree/9c726e1797e566a70ee889a72b36c94324b3709e/rts)、sm/Storage.c 78–86 行、sm/GC.c 503–556 行、sm/NonMoving.c 116–164 行、Schedule.c 2272–2382 行。
- [H1] tett23, [Capability の解放漏れの報告](https://github.com/tett23/ghc-setnumcapabilities-report/blob/10e583da1399b823d3ecaf7a3c12dfb962cf2efb/issue.md)、同版の [実験条件と集計](https://github.com/tett23/ghc-setnumcapabilities-report/blob/10e583da1399b823d3ecaf7a3c12dfb962cf2efb/evidence/verify-a/RESULTS.md) の Host 表、[修正案](https://github.com/tett23/ghc-setnumcapabilities-report/blob/10e583da1399b823d3ecaf7a3c12dfb962cf2efb/mr/rts-Schedule.c.patch)。
- [H2] tett23, [タイマー停止と同期遅延の報告](https://github.com/tett23/ghc-setnumcapabilities-report/blob/10e583da1399b823d3ecaf7a3c12dfb962cf2efb/issue-stoptimer.md)、Summary と再現条件。
- [U1] GHC GitLab [#28109](https://gitlab.haskell.org/ghc/ghc/-/issues/28109) と [#28110](https://gitlab.haskell.org/ghc/ghc/-/issues/28110) は Web の直接取得とページ内検索がともに内部エラーで、上流の議論を取得できなかった。
  再現条件と修正案は報告者自身の一次資料 [H1, H2] による。
- [R1] Rust Project, [The Rust Programming Language 第 15 章第 6 節](https://doc.rust-lang.org/book/ch15-06-reference-cycles.html)、強参照の循環と弱参照。
- [B1] David F. Bacon, V. T. Rajan, [Concurrent Cycle Collection in Reference Counted Systems](https://citeseerx.ist.psu.edu/document?doi=bbc24d224416a66bb0431194a85ea9139bd18ce6&repid=rep1&type=pdf)、ECOOP 2001、MarkGray、Scan、ScanBlack の手続き。
