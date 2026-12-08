# `tett23/mimoid` における Emet 拡張仕様とバックエンド要件の抽出

本資料は、`tett23/mimoid` リポジトリから抽出した Emet 関連のコンパイラ要件、最適化基盤の仕様案、および拡張構文案のまとめである。
参照した一次資料は、`tett23/mimoid` にコミット済みの調査文書（`README.md`、`docs/research/llvm-optimizations-and-purity.md`、`docs/research/target-languages-and-backend-architecture.md`）に加え、調査時点（`HEAD: 7720024`）の作業ツリーに未追跡または未コミットで存在する最適化調査、バックエンド仕様案、および PoC 草案（`docs/research/optimization-techniques-and-llvm-triage.md`、`docs/research/backend-specification-draft.md`、`docs/adr/0002-emet-wasm-poc.md`、`grammar/Emet.hpeg`、`examples/showcase.emet`）である。
確定した仕様ではなく調査資料および試作案であるため、本資料では確定事項と設計案および未コミットの PoC 案を明確に分けて記録する。

## `mimoid` における Emet の位置づけ

`mimoid` は、LLVM に依存せず純粋 Rust で実装される関数型言語特化の最適化コンパイラバックエンドとして立ち上げられたリポジトリである（`tett23/mimoid` `README.md:3-4`）。
初期対象言語として Emet（`tett23/golem` 内の関数型言語）、Haskell、Scala の 3 言語が掲げられており、この構成は `tett23/golem` `docs/roadmap.md:36-37` の「LLVM を使わず純粋関数を前提に最適化するコンパイラ基盤を自作する」方針に由来する（`docs/research/target-languages-and-backend-architecture.md:11,20,25`）。

`mimoid` 側の分析では、現行の `tett23/golem` における Emet 実行系（CEK 相当のインタプリタ）には以下の負荷要因があると整理されている（`docs/research/optimization-techniques-and-llvm-triage.md:10-16`）。

- 型検査済み `Core`（`CFun`, `CBind`, `CExpr`, `CPat`）をインタプリタが直接解釈しており、IR コンパイルや最適化パスが存在しない。
- `List.map`、`List.foldl`、`List.foldr`、`List.select` などの標準高階関数が `Builtins.hs` 内で末尾再帰 `.emet` として実装されており、リスト 1 要素ごとに継続フレーム生成、環境検索、およびステップ加算が発生する。
- `where` の 0 引数束縛ごとに `Pending | Busy | Done` の状態検査が走り、`tett23/golem` の意味論 IR モジュール（`IR.hs`）で用いられる不透明な退避データ（`$in` 添字 `Carried` 等）の受け渡しが重荷になっている。

## 2 段階 IR と 4 段階純粋性階層

`tett23/mimoid` のバックエンド仕様案（未コミット文書 `docs/research/backend-specification-draft.md`）では、Emet を含む純粋関数型言語を高効率にコンパイルするため、高レベル純粋 IR `mCore` と中レベル SSA IR `mSSA` の 2 段階パイプラインを提案している。

### 高レベル純粋 IR（`mCore`）

`mCore` は型付き A-Normal Form（Typed ANF）に Join Point を加えた表現であり、以下の要素によって Emet の意味論を表現する（`docs/research/backend-specification-draft.md:40-71,149-154`）。

- **評価戦略の写像**: 関数引数は左から右へ正格に `Let` 束縛し、`&&` と `||` のみを `Case` に展開して短絡評価を保つ。`where` の 0 引数束縛は初期状態で `LetThunk(StrictCycleError)` とし、需要解析で必ず到達かつ自己循環しないことが証明されたものだけを正格 `Let` へ昇格させて状態検査を除去する。自己循環の可能性がある束縛には状態検査を残して `E04102` を保存する。
- **制御合流と末尾呼び出し**: 末尾位置の合流点は `Join` と `Jump` で表し、相互再帰を含む末尾呼び出しは明示的な `TailApp` として表現する。
- **拡張機能の表現**: 型クラスは辞書渡しへの脱糖後に単相化と `SpecConstr` で解消する想定とし、依存型は型検査後に `Erased` として消去しつつ値制約だけを `Assume` ノードに残して後段へ渡す。ユーザー定義の Algebraic Effect は `Perform` と `Handle` として受理する。

### 4 段階の純粋性属性（Purity Lattice）

`mimoid` は、副作用がないことと「エラーや非停止を起こさず投機実行や削除が安全であること」を厳密に分離するため、すべての関数と演算に次の 4 段階属性を付与する設計としている（`docs/research/backend-specification-draft.md:72-84,154`）。

| 属性 | 書き込みと I/O | トラップ、非停止、循環 | 死滅コード除去（DCE）、投機移動、分岐なし化 | Emet における該当要素 |
| --- | --- | --- | --- | --- |
| `TotalPure` | なし | 起こさない（停止を保証） | 安全に実行可能 | 停止性が証明された全関数と安全演算 |
| `PartialPure` | なし | 起こし得る | 死滅コード除去（DCE）や未到達分岐への投機移動は不可 | ゼロ除算、$2^{4096}$ 超過、非停止、`E04102`、`E04100`、`E04101` |
| `ReadOnlyEffect` | 読取のみ | 起こし得る | 不変区間内の共通部分式除去（CSE）のみ可 | `File.read`（最大 64 MiB）、Golem 原稿範囲取得（`Inline.spanOf`、`Block.spanOf`） |
| `MutOrHostEffect` | あり | 起こし得る | 不可（直列化） | 診断出力（`Inline.unknownEmojiShortcode` 等）、`Host.*` 同梱コマンド効果 |

この階層により、Emet の純粋関数であってもゼロ除算や循環エラー `E04102` を起こし得る計算が分岐削除や投機実行によって誤ったエラーを出さないよう保護している。

## メモリ管理、数値表現、およびターゲット要件

中レベル IR `mSSA` は、LLVM の `phi` 命令ではなくブロック引数形式の CFG-SSA を採り、メモリモデルと数値表現を純粋言語向けに特化させている（`docs/research/backend-specification-draft.md:86-118`）。

- **不変参照と可変参照の分離**: ヒープ参照を不変参照 `ImmRef<T>` と隔離可変参照 `MutRef<T>` に型レベルで分離し、`ImmRef<T>` に対するロードはエイリアス解析や `MemorySSA` の追跡から外す。
- **Perceus 参照カウントと FBIP**: トレーシング GC のライトバリア分岐を避けるため、引数所有権モード（`Owned` と `Borrowed`）に基づく借用推論を行い、`dup`、`drop`、`drop_reuse`、および `alloc_reuse` による破壊的再利用（FBIP: Functional But In-Place）を挿入する。Golem IR 由来の `Carried` 退避データのような不透明値は `Borrowed` の `ImmRef` としてコピーなしで通過させる。
- **任意精度数値のタグ付きハイブリッド表現**: Emet の `Nat <: Int <: Rat`（分子および分母 $2^{4096}$ 未満）は `ExactInt` と `ExactRat` へ写像し、既定では 64 ビットワードの最下位ビット（LSB）をタグに使う案としている。LSB が `0` なら上位 63 ビットを符号付き整数即値（$-2^{62} \dots 2^{62}-1$）、LSB が `1` ならヒープの多倍長または有理数 `ImmRef` ポインタとし、範囲解析で 63 ビットに収まる式は生 `I64` 演算へ落とす。
- **TCO と WebAssembly ターゲット**: ネイティブ 4 ターゲット（`x86_64` Linux gnu/musl、`aarch64` Linux gnu、Apple Silicon macOS）では専用の内部末尾呼び出し規約 `TailCC` を用い、WebAssembly 3 ターゲット（`wasm32-unknown-unknown`、`wasip1`、`wasip2`）では Stackifier 系制御構造化と Tail Call 拡張命令 `return_call`（オペコード `0x12`）による相互末尾再帰を基本とする。線形メモリ上の Perceus RC を主軸とすることで、3 つの Wasm ターゲットおよび `wasip2` Canonical ABI 境界でヒープ表現を共有できる構成としている（`docs/research/target-languages-and-backend-architecture.md:45-65`、`docs/research/backend-specification-draft.md:175-198`）。

## 決定論的計量モードと検証ゲート

`tett23/golem` との意味論的整合性を保つため、`mimoid` の仕様案では決定論的計量に二つの動作モードと Differential Testing を定めている（`docs/research/backend-specification-draft.md:155-157,203-207`）。

1. **`ExactMetered` モード**: `tett23/golem` の `Eval.hs` と同じステップ消費単位、通常 `100,000,000`（フィルタは `min(Int64::MAX, 100,000,000 + 10,000 * bytes)`）の上限、および非末尾深さ上限 `10,000`（`E04101`）を厳密に保持する。ステップ境界をまたぐ移動や融合を行わず、非ボックス化、Small-Int 即値化、Perceus 再利用、分岐なし命令選択（`cmov`/`csel`）のみで高速化する。
2. **`AggregatedMetered` モード**: 純粋式の融合や DCE を全面的に許可し、ループ先頭、関数入口、再帰呼び出し境界に重み付きステップ加算を集約する。

正しさの検証基準としては、各最適化パス前後の IR 不変条件検証器に加え、`tett23/golem` の `Eval.hs` を参照系として `ExactMetered` モードとの戻り値、診断コード（`E04100`, `E04101`, `E04102` 等）、および消費ステップ数を照合する Differential Testing が挙げられている。

## PoC 草案における Emet 拡張構文（未コミット作業ツリー）

`tett23/mimoid` の調査時点の作業ツリーには、未提出および未コミットの `docs/adr/0002-emet-wasm-poc.md`（`Status: proposed`）、`grammar/Emet.hpeg`（763 行）、および `examples/showcase.emet` が存在する。
これらは `tett23/golem` の `Emet.hpeg`（589 行）をベースに、`peg-hs` と外部クレート依存なしの純粋 Rust バックエンド（`json.rs`, `ast.rs`, `mcore.rs`, `mssa.rs`, `wasm.rs`）を接続する実験的 PoC であり、将来の Emet 拡張の具体案を含んでいる。

PoC 草案で追加が試みられている主な言語拡張は次の三つである（`tett23/mimoid` 未コミット `docs/adr/0002-emet-wasm-poc.md:22-40,55-62`、`backend-specification-draft.md:138-152`）。

- **型クラス**: `class C a { m :: a -> a }`（または `where { ... }`）、`instance C Int where { ... }`、およびシグネチャの制約矢印 `C a => ...` を受理する。バックエンドでは辞書引数へ脱糖したのち、単相化と `SpecConstr` により静的型確定箇所の辞書引きを消滅させる。
- **依存型と精製型**: `data` の型引数に `(n :: Int)` のような値種別パラメータを許し、型位置の型レベル演算 `Vec (n + 1) a`、依存引数 `(n :: Int) -> ...`、精製型制約 `{n :: Int | n > 0}`、および表面構文 `assume p in e` を受理する（`grammar/Emet.hpeg:309-311,389-390,428,500`）。型検査後に値引数や証明項を `Erased` として消去しつつ、述語制約だけを `Assume` に残して `mSSA` の `ConstraintElimination` による境界検査分岐削除へ渡す。
- **ユーザー定義 Algebraic Effect**: `effect Name param* { op :: ArgTy -> RetTy ... }`、`perform Name.op arg...`、`handle expr with { return x -> ...; op arg... -> ... }`、および `resume expr` を受理する。`resume` の出現位置と回数によって三種類へ分類低下し、閉じた純粋ハンドラでは Effect Masking によって `TotalPure` または `PartialPure` へ純粋性を回復する。
  - **`TailResumptive`**: 末尾位置で 1 回のみ `resume` を呼ぶハンドラ（`State`、`Reader` 等）は継続オブジェクトを作らず直接呼び出しや状態引数渡しへ低下する。
  - **`Abortive`**: `resume` を呼ばないハンドラは直和型による早期脱出へ低下する。
  - **`GeneralCont`（複数回 `resume` を含む）**: 非末尾または複数回 `resume` を呼ぶハンドラ（`Choice` 等）は CPS 限定継続クロージャと Perceus `dup` による共有管理へ低下する。

ただし、この PoC 実装は `tett23/mimoid` でも未採択の試行段階であり、多倍長有理数の代わりに `i64` とタグ付きヒープ参照のみを扱う簡略化を含んでいる（`docs/adr/0002-emet-wasm-poc.md:48-53`）。
本リポジトリ（`tett23/emet`）でこれらの拡張を取り入れるかは、今後の ADR によって個別に判断する必要がある。

## 未決事項と `tett23/emet` への示唆

`tett23/mimoid` にはバックエンド側の未決事項として次の項目が残されている（`docs/research/backend-specification-draft.md:216-224`、`docs/adr/0002-emet-wasm-poc.md:89-90`）。

1. ターゲットコード生成における純粋 Rust 既存クレート利用と完全自前実装の境界。
2. Emet 向け既定計量モードとして `ExactMetered` と `AggregatedMetered` のどちらを採るか。
3. 循環データ構造（遅延自己参照や可変循環参照）に対する回収器または型境界隔離の選択。
4. Small-Int タグ配置（LSB の意味づけと Wasm32 での 31 ビット / 64 ビット幅の選択）。
5. 比較対象ベンチマークと目標性能基準の定量化。
6. Tail Call 拡張を持たない Wasm 環境向けのトランポリン生成。

`tett23/emet` を独立した Haskell ライクな言語処理系として立ち上げるにあたっては、`tett23/golem` 由来の言語核（改行区切り PEG 文法、正格評価と遅延 `where`、Maranget 網羅性検査、Koka 風エフェクト行、任意精度数と TCO）を土台としつつ、汎用言語として不要な Golem 組版 IR 依存を切り離し、型クラス、拡張エフェクト、およびターゲット実行方式（インタプリタ、バイトコード VM、あるいは `mimoid` 相当バックエンドや Wasm 生成）を順次 ADR で定めていくことが課題となる。
