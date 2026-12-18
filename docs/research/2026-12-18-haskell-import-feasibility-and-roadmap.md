# Emet から Haskell モジュールを直接 import する機能の実現可能性と仮ロードマップ

## 概要

本調査は、Emet のコードから Haskell（`.hs`）モジュールを直接 `import` して呼び出す機能について、技術的な実現可能性・設計上の障壁・実装までの仮ロードマップを検討した結果を記録する。

結論として、`tett23/mimoid` には既に Haskell フロントエンド（`languages/haskell`）と Emet 向け IR 接続（`mimoid-ir` の `FrontendCoreModule` / `MCOR`）が存在するため、GHC RTS（`hs_init`）に依存しない純粋サブセットに限定すれば実装は現実的である [P1][P2]。一方、遅延評価と正格評価の差、エフェクト行・QTT 多重度の境界設計、`mimoid` 側の `unescape_string`（`\969` 非対応）およびスタック消費の 2 点が主要な課題となる [P3]。

未確認事項として、GHC 独自拡張を多用する外部 Haskell パッケージのサポート範囲および相互再帰（Emet と Haskell 間の相互参照）を許容するかは、実装着手前の ADR で決定する必要がある。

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
| 評価戦略 | 正格評価（Strict / CBV） | 遅延評価（サンク・無限データ構造） | `mimoid-hs` の正格/有限サブセットに制限し、無限構造や未強制サンクを禁止・明示変換する | [P2][P3] |
| 型システム・エフェクト | QTT 多重度（`%1`）、代数的エフェクト行（`<Eff>`） | エフェクト行・QTT なし（`IO` / `ST` / 純粋） | 初期は純粋関数（エフェクト `<>`）のみ公開し、必要時は Emet 側に境界シグネチャ注釈を置く | [P1][P2] |
| データ型・FFI 表現 | `FrontendCtor` と `FrontendValType` | `BASE_LIBRARY` 含む Haskell ADT | `Int` / `Bool` / `String` / `List` / `Maybe` / タプル・直積直和の相互マッピング表を定義する | [P2] |
| 既知の `mimoid-hs` 課題 | 329 規則パーサ規模で `\969` 欠落・64 MiB スタック超過 | `unescape_string` の `u8` 制限と深い再帰 | 段階 0（前提条件）として `mimoid` 側のバグ修正を完了させる | [P3][P4] |

### 3. パッケージ宣言とモジュール解決の設計案

1. **マニフェスト拡張（`src/manifest.rs`）**:
   `DependencySpec`（`version`, `path`）に言語種別またはインポート元指定（例: `lang = "haskell"` または `haskell = { path = "..." }`）を追加し、既存の `.emet` パッケージ依存と区別する [P1]。
2. **コンパイル時シンボル取り込み**:
   対象 `.hs` ファイルを `mimoid-hs`（クレート API 経由、または事前コンパイル済み `.mcor`）で `FrontendCoreModule` へ変換し、`FrontendCoreModule.funcs` と `ctors` からエクスポート型（`param_types`, `ret_type`）とシンボル名を読み取る [P2]。
3. **Emet 型環境への登録と検証**:
   取り込んだ Haskell 関数・型を Emet のモジュール名前空間（例: `import haskell::Data.Foo` や依存パッケージ名 `import foo::Bar`）に登録し、Emet の型検査・エフェクト検査では純粋（エフェクト空・通常多重度）として扱う。
4. **MCOR / mSSA 結合**:
   Emet モジュールの降下時に、参照された Haskell 側 `FrontendFunc` / `FrontendCtor` を名前衝突しないプレフィックス付きで `CoreProgram`（またはリンク対象 `MCOR`）へマージする [P2]。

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

残る問いは次の 3 点である。

1. `FrontendValType`（単相化・消去後）だけでは多相な Haskell 関数（`forall a. [a] -> Int` 等）を Emet の多相型検査へそのまま戻せないため、`mimoid-hs` の型推論結果（`languages/haskell/src/infer.rs` の `TypeInfo`）をインターフェースファイルとして受け渡すか、Emet 側に型注釈を要求するかの選定。
2. Emet の正格評価下で、Haskell の遅延評価に依存する標準関数（`repeat`, `iterate`, `foldr` の早期停止等）をコンパイル時エラーにするか、明示的なサンクラッパーを導入するかの設計。
3. Emet と Haskell 間の相互再帰（Haskell から Emet を呼ぶ逆方向 import）を禁止するか、2 パス解決とするかの決定。

## 参考文献

- [P1] tett23、`tett23/emet` リポジトリ（`5f9c524788b85ddc43ee49636cf1f445d86f2fa8`）、`src/manifest.rs`（63–115 行目 `EmetManifest`, `DependencySpec`）、参照日: 2026-12-18。
- [P2] tett23、`tett23/mimoid` リポジトリ（`ab3eedde576d1ca64f633fb4db03c3410158aa72`）、`crates/mimoid-ir/src/frontend_ir.rs`（61–116 行目 `FrontendCoreModule`, `FrontendFunc`, `FrontendExpr`）、`languages/haskell/src/lib.rs`、`languages/haskell/src/program.rs`（1–40 行目 `BASE_LIBRARY`）、参照日: 2026-12-18。
- [P3] tett23、`tett23/emet` リポジトリ、[docs/adr/0071-embed-the-parser-compiled-by-mimoid.md](../adr/0071-embed-the-parser-compiled-by-mimoid.md) および [docs/research/2026-12-17-adr0071-mimoid-parser-findings.md](2026-12-17-adr0071-mimoid-parser-findings.md)、参照日: 2026-12-18。
- [P4] tett23、`tett23/mimoid` リポジトリ（`ab3eedde576d1ca64f633fb4db03c3410158aa72`）、`languages/common/src/ir.rs`（428–462 行目 `unescape_string`）、参照日: 2026-12-18。
