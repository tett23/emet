# Emet から Haskell モジュールを直接 import する機能の実現可能性と仮ロードマップ

## 概要

本調査は、Emet のコードから Haskell（`.hs`）モジュールを直接 `import` して呼び出す機能について、技術的な実現可能性・設計上の障壁・実装までの仮ロードマップを検討した結果を記録する。

結論として、`tett23/mimoid` には既に Haskell フロントエンド（`languages/haskell`）と Emet 向け IR 接続（`mimoid-ir` の `FrontendCoreModule` / `MCOR`）が存在するため、GHC 拡張を評価せず Haskell 2010 準拠の無拡張サブセットを `mimoid-hs` 経由でそのまま `MCOR` 評価する方針であれば実装は現実的である [P1][P2]。Scala と Java が共通の JVM バイトコード上で相互運用するように、Emet と Haskell も共通の `MCOR` 上で相互再帰を許容しつつ自然に連携できる構成を目指す [P2]。`mimoid-hs` の型推論結果（`TypeInfo`）を自動取り込みして Emet 側の型注釈を原則不要とし、遅延評価は境界で透過的に force/wrap する thunk ラッパーで吸収する設計とする [P1][P2][P6]。一方、`mimoid` 側の `unescape_string`（`\969` 非対応）およびスタック消費の 2 点が前提課題となる [P3][P4]。

未確認事項として、`TypeInfo` から Emet 型スキームへの自動変換規則の詳細と、2 パス型解決時の相互再帰インターフェース表現は、実装着手前の ADR で決定する必要がある。

## 範囲と方法

調査対象は、Emet のマニフェスト・コンパイラ構造と `mimoid` の Haskell フロントエンドおよび共通 IR（`MCOR`）の接続点である。

- 基準の版: `tett23/emet` `origin/main`（`5f9c524788b85ddc43ee49636cf1f445d86f2fa8`）、`tett23/mimoid` `HEAD`（`ab3eedde576d1ca64f633fb4db03c3410158aa72`）
- 対象外: GHC ランタイム（`libHSrts`）の動的リンク、Cabal/Stack のビルドシステム実行、実測ベンチマークの採取
- 検索語と経路: `FrontendCoreModule`、`FrontendFunc`、`EmetManifest`、`BASE_LIBRARY`、`unescape_string` を `rg` で照合し、関連ファイルと [ADR 0071 調査報告](2026-12-17-adr0071-mimoid-parser-findings.md) を参照した

## 詳細

### 1. 共通 IR（`MCOR`）による統合経路

`emet` と `mimoid` の関係は、すでに共通の中間表現 `FrontendCoreModule`（バイナリ形式 `MCOR`）を共有している [P2][P3]。

```mermaid
flowchart LR
  EmetSrc["Emet (.emet)"] --> EmetFE["emet 型検査・QTT・エフェクト検査"]
  HsSrc["Haskell (.hs)"] --> MimoidHs["mimoid languages/haskell (型推論・降下)"]
  EmetFE --> MCOR["FrontendCoreModule / MCOR (funcs, ctors, builtins, host_effects)"]
  MimoidHs --> MCOR
  MCOR --> MimoidIR["mimoid-ir lower_frontend_core -> CoreProgram"]
  MimoidIR --> NativeWasm["Native / musl / wasm32-wasip1 (GHC RTS なし)"]
```

[ADR 0071](../adr/0071-embed-the-parser-compiled-by-mimoid.md) では、`peg-hs` が生成した Haskell パーサを `mimoid-hs` で `Emet.mcor` に変換し、`build.rs` 経由で静的リンクする経路が検証されている [P3]。一般の Haskell `import` は、この特定用途の仕組みを「パッケージ依存（`emet.toml`）およびモジュール解決（`src/module.rs`）の汎用経路」へ拡張する位置づけになる [P1][P3]。

### 2. 言語仕様・ランタイム境界の比較

| 比較項目 | Emet 側の前提 | Haskell（`mimoid-hs`）側の性質 | 境界での対処案 | 根拠 |
| --- | --- | --- | --- | --- |
| 実行時とバイナリ制約 | `no-libc` / 静的 musl / `wasm32-wasip1`（`hs_init` 禁止） | `mimoid` が `MCOR` を経て直接コード生成 | GHC コンパイルを使わず `mimoid-hs` 経由で `MCOR` 化する | [P2][P3] |
| 評価戦略 | 正格評価（Strict / CBV） | `mimoid-hs` が生成する `MCOR`（サンク含む） | Haskell モジュール内は `mimoid-hs` の結果のまま評価し、境界に透過的な thunk ラッパーを設けて遅延構造をそのまま扱えるようにする | [P2][P3] |
| GHC 拡張の扱い | 独自プラグマ・GHC 拡張は非対応 | Haskell 2010 コアを中心に受理 | GHC 拡張は評価せず、非対応構文は取り込み時に拒否する | [P2][P5] |
| 型システム・エフェクト | QTT 多重度（`%1`）、代数的エフェクト行（`<Eff>`） | `infer.rs` が多相型・クラス制約を推論し、`FrontendFunc` は消去後の型を持つ | `mimoid-hs` の `TypeInfo` をインターフェースとして自動取り込みし、Emet 側の型注釈を原則不要とする（Emet 固有のエフェクト行・QTT を付けたい場合のみ任意指定） | [P1][P2][P6] |
| データ型・FFI 表現 | `FrontendCtor` と `FrontendValType` | `BASE_LIBRARY` 含む Haskell ADT | `Int` / `Bool` / `String` / `List` / `Maybe` / タプル・直積直和の相互マッピング表を定義する | [P2] |
| 既知の `mimoid-hs` 課題 | 329 規則パーサ規模で `\969` 欠落・64 MiB スタック超過 | `unescape_string` の `u8` 制限と深い再帰 | 段階 0（前提条件）として `mimoid` 側のバグ修正を完了させる | [P3][P4] |

### 3. 取り込める Haskell サブセットと対象外

Haskell 側はなるべくそのまま評価しつつ、GHC 拡張や外部 RTS 依存は評価しない方針に基づき、取り込めるサブセットを次のとおり定義する。

- **取り込めるサブセット（`mimoid-hs` がそのまま `MCOR` へ降下・評価できる範囲）**:
  - **構文と定義**: Haskell 2010 コア構文（`module` / `import` / `data` / `newtype` / `type` / `class` / `instance`、`where` / `let` / `case` / `do` / ガード / リスト内包表記 / ラムダ式）。
  - **自動導出（`deriving`）**: `mimoid/languages/haskell/src/derive.rs` が実装する `Eq`、`Ord`、`Show`、`Enum`、`Bounded` の 5 クラス [P5]。
  - **標準ライブラリ（`BASE_LIBRARY`）**: `mimoid/languages/haskell/src/program.rs` に埋め込まれている範囲（`Prelude`、`Data.List`、`Data.Either`、`Data.Char`、`Data.Int`、`Data.Bits`、`Data.Map.Internal`、`Data.IntMap.Strict`、`Data.IntSet`、`Data.ByteString`、`Data.ByteString.Lazy`、`Data.Array.Unboxed`、`Control.Monad.ST`、`Control.Monad.State.Strict`、`Control.Arrow` 等） [P2][P5]。
- **取り込まない（評価しない）範囲**:
  - **GHC 言語拡張**: `LANGUAGE` プラグマを伴う拡張機能（`TypeFamilies`、`GADTs`、`RankNTypes`、`DataKinds`、`TemplateHaskell`、`UnboxedTuples`、`MagicHash` 等の GHC 独自拡張）。ただし `mimoid` 仕様上 `GHC.Exts` / `Unsafe.Coerce` の `Any`・`unsafeCoerce` 等、`mimoid-hs` 組み込みライブラリ内部で最小限使われるものを除く [P5]。
  - **GHC ランタイム・外部 C FFI**: `libHSrts` 前提のプリミティブ、任意の C ライブラリへの `foreign import ccall`（Emet の `no-libc` 制約に反するため）。

### 4. パッケージ宣言・Emet 側型注釈・モジュール解決の設計案

1. **マニフェスト拡張（`src/manifest.rs`）**:
   `DependencySpec`（`version`, `path`）に言語種別またはインポート元指定（例: `lang = "haskell"` または `haskell = { path = "..." }`）を追加し、既存の `.emet` パッケージ依存と区別する [P1]。
2. **コンパイル時シンボル取り込み**:
   対象 `.hs` ファイルを `mimoid-hs`（クレート API 経由、または事前コンパイル済み `.mcor`）で `FrontendCoreModule` へ変換し、`MCOR` 内の実装は書き換えずにそのまま保持する [P2]。
3. **自動型インターフェース取り込み（原則型注釈不要）**:
   `FrontendFunc` の `param_types` / `ret_type` は消去後の単相型であるため、多相関数（`forall a. [a] -> Int`）や型クラス制約付き関数を型注釈なしで扱えるよう、`mimoid-hs` の型推論器（`languages/haskell/src/infer.rs` の `TypeInfo`）が持つ多相スキームを自動エクスポートして Emet の型環境へ直接変換・登録する [P6]。Emet 側の型注釈は、Haskell 側に存在しないエフェクト行（`<Eff>`）や線形多重度（`%1`）を付けたい例外的な境界でのみ任意指定とする [P1][P2]。
4. **透過的 thunk ラッパーの境界設計**:
   Emet の型上は `Thunk a` / `Lazy a` のようなラッパー型を露出させず、通常の値型（`List a`, `Maybe a`, `Int` 等）のまま透過的に扱う。実行時の mSSA / `CoreProgram` 境界では次の規則で自動変換する:
   - **Haskell → Emet（値の消費点での自動 force）**: Haskell 側が返したサンク（`CoreExpr::Force` / 遅延コンストラクタ引数）は、Emet 側がパターンマッチ・プリミティブ演算・出力等で値を検査する直前に自動で WHNF まで force する。未消費のまま別関数や Haskell 側関数（例: `take 5 (repeat 1)`）へ渡される間はサンクのまま通過させる。
   - **Emet → Haskell（正格値の受け渡し）**: Emet 側の値はすでに評価済み（WHNF）であるため、追加の変換なし（または即時評価済みサンク）としてそのまま Haskell 側関数へ渡す。
5. **MCOR / mSSA 結合と相互再帰（Scala / Java モデル）**:
   Emet と Haskell が同じ `MCOR` を出力する性質を活かし、Scala と Java の相互参照のように **Emet ⇄ Haskell 間の相互再帰を許容**する。依存グラフに Emet モジュールと Haskell モジュールが混在する場合は、先に双方の型・シンボルインターフェース（Emet 型環境と `FrontendCoreModule` / 型注釈）を 2 パスで解決し、その後それぞれの実装を `CoreProgram` へ降下・結合して `mimoid` ランタイムでそのまま評価する [P2]。

## 実装までの仮ロードマップ

1. **Phase 0: `mimoid-hs` 基盤修正（[ADR 0071](../adr/0071-embed-the-parser-compiled-by-mimoid.md) 前提の解消）**
   - `mimoid` `languages/common/src/ir.rs` の `unescape_string` における Unicode 10 進エスケープ（`\969` 等）対応と、`Data.ByteString.Builder` 等のネイティブスタック消費削減を完了し、`ADR 0071`（`Emet.mcor`）を完了させる [P3][P4]。
2. **Phase 1: 最小 PoC（`.mcor` 静的ロードと純粋プリミティブ関数呼び出し）**
   - `emet.toml` に外部 `.mcor` または単一純粋 `.hs` ファイルを依存として指定する実験フラグを追加し、`Int` / `Bool` / `String` のみを引数・戻り値に持つ純粋 Haskell 関数を Emet から `import`・評価・ネイティブ/Wasm ビルドできることを確認する。
3. **Phase 2: ADT（`Maybe` / `List` / ユーザー定義直和型）と型署名検証**
   - `FrontendCoreModule.ctors` と Emet の `data` 宣言の表現対応（タグ番号・フィールド順）を定義し、Golem 型のようなホスト/外部型と衝突しない範囲で Haskell の代数的データ型を直接パターンマッチできるようにする。
4. **Phase 3: `mimoid-hs` クレート統合と `BASE_LIBRARY` 共有**
   - `build.rs` / コンパイラドライバから `mimoid-hs` を直接呼び出してキャッシュ付きインクリメンタルビルドを行い、`mimoid` の `BASE_LIBRARY`（`Data.List` 等）を複数モジュール間で重複展開せずにリンクする [P2]。
5. **Phase 4: 境界注釈（エフェクト・QTT ブリッジ）と診断品質**
   - `IO` / `ST` や部分関数を含む Haskell 関数を安全に隔離するため、Emet のエフェクト行（例: `<HsIO>`）や検査境界注釈を定義し、Haskell 側の型エラー・未サポート構文を Emet の診断位置・コード体系へマッピングする。

## 再現と残る問い

本調査は以下のローカル環境・リポジトリ状態から構造とコミットを直接確認した。

- `emet`: `git rev-parse origin/main` -> `5f9c524788b85ddc43ee49636cf1f445d86f2fa8`
- `mimoid`: `git rev-parse HEAD` -> `ab3eedde576d1ca64f633fb4db03c3410158aa72`

設計方針として確定した事項と残る問いは次のとおりである。

- **確定した設計方針**:
  1. **無拡張 Haskell の素直な動作**: GHC 拡張を評価せず、Haskell 2010 準拠のコードを `mimoid-hs` でそのまま動かすことを最優先にする。
  2. **原則型注釈不要の自動型取り込み（問い 1）**: `mimoid-hs` の `TypeInfo` を自動変換して Emet 型環境へ登録し、多相関数・型クラス制約を含めて原則型注釈なしでそのまま呼べるようにする（追加実装で対応）。
  3. **透過的 thunk ラッパー（問い 2）**: Emet の型には露出させず、境界で必要な消費点のみ自動 force し、Haskell 側へ戻る値はサンクのまま通す透過的ラッパーを採用する。
  4. **相互再帰の許容（問い 3・Scala と Java の関係）**: Emet と Haskell 間の相互 `import`・相互再帰を許容し、共通 `MCOR` 上で 2 パス型解決とリンクを行う。

- **残る問い**:
  1. `languages/haskell/src/infer.rs` の `TypeInfo` から Emet 型環境へ変換する際の、型クラス名・多相スキームの対応規則および任意型注釈（`<Eff>` / `%1` 付与時）の構文選定。
  2. 2 パス型解決において、Emet と Haskell が互いに型を定義・参照し合う場合のインターフェース表現と循環検出の境界仕様。

## 参考文献

- [P1] tett23、`tett23/emet` リポジトリ（`5f9c524788b85ddc43ee49636cf1f445d86f2fa8`）、`src/manifest.rs`（63–115 行目 `EmetManifest`, `DependencySpec`）、参照日: 2026-12-18。
- [P2] tett23、`tett23/mimoid` リポジトリ（`ab3eedde576d1ca64f633fb4db03c3410158aa72`）、`crates/mimoid-ir/src/frontend_ir.rs`（61–116 行目 `FrontendCoreModule`, `FrontendFunc`, `FrontendExpr`）、`languages/haskell/src/lib.rs`、`languages/haskell/src/program.rs`（1–40 行目 `BASE_LIBRARY`）、参照日: 2026-12-18。
- [P3] tett23、`tett23/emet` リポジトリ、[docs/adr/0071-embed-the-parser-compiled-by-mimoid.md](../adr/0071-embed-the-parser-compiled-by-mimoid.md) および [docs/research/2026-12-17-adr0071-mimoid-parser-findings.md](2026-12-17-adr0071-mimoid-parser-findings.md)、参照日: 2026-12-18。
- [P4] tett23、`tett23/mimoid` リポジトリ（`ab3eedde576d1ca64f633fb4db03c3410158aa72`）、`languages/common/src/ir.rs`（428–462 行目 `unescape_string`）、参照日: 2026-12-18。
- [P5] tett23、`tett23/mimoid` リポジトリ（`ab3eedde576d1ca64f633fb4db03c3410158aa72`）、`languages/haskell/src/derive.rs`（78–253 行目 `derive_eq`〜`derive_bounded`）、`languages/haskell/src/program.rs`（41–90 行目 `BASE_LIBRARY`）、`docs/specifications.md`（179–216 行目）、参照日: 2026-12-18。
- [P6] tett23、`tett23/mimoid` リポジトリ（`ab3eedde576d1ca64f633fb4db03c3410158aa72`）、`languages/haskell/src/infer.rs`（`TypeInfo`）および `languages/haskell/src/program.rs`（8–9 行目 `TypeInfo` 参照）、参照日: 2026-12-18。
