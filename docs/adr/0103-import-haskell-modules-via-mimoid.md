# ADR 0103: mimoid 経由での無拡張 Haskell モジュール直接 import と相互再帰

Status: superseded [{"part":"実装すること / 原則型注釈不要の型環境取り込み","by":["docs/adr/0141-convert-or-reject-haskell-boundary-types.md"],"kind":"replace","note":"型クラス制約を持つ関数を Emet から呼べるとする部分を、E03006 での拒否に置き換える"},{"part":"実装すること 4","by":["docs/adr/0142-follow-haskell-evaluation-at-the-boundary.md"],"kind":"supplement","note":"Haskell の値を遅延のまま受け取り、Haskell の関数の引数の評価を遅らせる規則を具体的に定める"},{"part":"実装すること 3、4","by":["docs/adr/0153-keep-haskell-types-distinct.md"],"kind":"replace","note":"Haskell の型を Emet の型に自動で変換せず、別の型として見せる"}]

## 文脈

[調査報告（2026-12-18）](../research/2026-12-18-haskell-import-feasibility-and-roadmap.md) で検討したとおり、`tett23/mimoid` は Haskell（`languages/haskell`）と Emet の双方を共通の `FrontendCoreModule`（`MCOR`）へ降下できる。Scala と Java が共通の JVM バイトコード上で互いに呼び合えるように、Emet と GHC 拡張を使わない純粋な Haskell 2010 モジュールが共通 `MCOR` 上で自然に相互運用できる仕組みを導入する。

## 調査した事項

- [src/manifest.rs](../../src/manifest.rs#L63-L106) の `EmetManifest` / `DependencySpec` は現在 `.emet` パッケージ（`version`, `path`）のみを扱う。
- `tett23/mimoid` の `languages/haskell/src/infer.rs` は多相スキームと型クラス制約を含む `TypeInfo` を推論しているが、`FrontendCoreModule.funcs`（`FrontendFunc`）は消去・単相化後の `FrontendValType` のみを持つ。
- Emet は正格評価（Strict / CBV）である一方、`mimoid-hs` が生成する `MCOR` は遅延評価のサンク（`CoreExpr::Force` / `CycleMode`）を含む。

## 実装すること

1. **マニフェストと依存解決の拡張**:
   `src/manifest.rs` の `DependencySpec` に `lang = "haskell"`（または同等指定）を追加し、`.hs` モジュール群を依存パッケージとして解決できるようにする。
2. **無拡張 Haskell 2010 サブセットの取り込みと拒否条件**:
   GHC 拡張（`LANGUAGE` プラグマを伴う `TypeFamilies`, `GADTs`, `RankNTypes`, `TemplateHaskell` 等）および `libHSrts` / 外部 C FFI は評価せず、取り込み時に診断エラーで拒否する。`mimoid` の `BASE_LIBRARY` および `deriving (Eq, Ord, Show, Enum, Bounded)` を含む Haskell 2010 コアを対象とする。
3. **原則型注釈不要の型環境取り込み（`mimoid ADR 0118` 連携）**:
   `mimoid-hs` が出力する `TypeInfo` インターフェースを自動変換して Emet の型環境へ登録し、多相関数・型クラス制約付き関数を Emet 側で型注釈を書かずに呼び出せるようにする。エフェクト行（`<Eff>`）または QTT 多重度（`%1`）を付与したい場合のみ任意で境界注釈を書けるようにする。
4. **透過的 thunk ラッパー境界**:
   Emet 側の型には `Thunk a` / `Lazy a` を露出させず通常の値型として扱い、mSSA / `CoreProgram` 境界で Emet が値を消費する地点（パターンマッチ、プリミティブ演算、出力）でのみ自動 force し、Haskell 側へ渡る間はサンクのまま通過させる。
5. **相互再帰（2 パス解決）**:
   Emet ⇄ Haskell 間の相互 `import` を許可し、1 パス目で双方の型・シンボルインターフェースを確定した上で 2 パス目に実装を `MCOR` / `CoreProgram` へ降下・結合する。

## 実装しないこと

- GHC（`ghc` / `libHSrts`）の呼び出し・リンク、および `cabal` / `stack` ビルドシステムの統合。
- GHC 独自言語拡張の評価。

## 型とデータ構造

- `DependencySpec`（[src/manifest.rs](../../src/manifest.rs#L103-L106)）に言語種別フィールド `pub lang: Option<DependencyLang>`（`Emet` | `Haskell`）を追加する。
- モジュールローダ（`src/module.rs`）に Haskell インターフェース（`mimoid ADR 0118` の型スキームと `FrontendCoreModule`）を保持するエントリを追加し、2 パス解決グラフで Emet モジュールと統一的に扱う。

## 不変条件

- I1: Haskell 2010 コア構文で書かれた純粋・多相関数を含む `.hs` モジュールを、Emet 側の型注釈なしで `import`・型検査・実行できる。
- I2: GHC 言語拡張（`LANGUAGE` プラグマ等）または外部 C FFI を含む `.hs` モジュールは、評価されずにコンパイル時診断で拒否される。
- I3: Haskell 側の遅延リスト（`repeat`, `iterate` 等）を境界の透過的 thunk ラッパー経由で受け渡し、`take` 等の有限消費で停止・一致する。
- I4: Emet モジュールと Haskell モジュールが互いに相手を `import` して呼び出す相互再帰プログラムが型検査・コンパイル・実行を通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| Haskell 2010 の多相関数 `len :: [a] -> Int` を型注釈なしで `import` | 型検査・実行が通る | I1 |
| `{-# LANGUAGE TypeFamilies #-}` を含む `.hs` | コンパイル時診断で拒否される | I2 |
| `take 5 (repeat 1)` を Haskell から受け取り Emet で消費 | `[1, 1, 1, 1, 1]` を返し停止する | I3 |
| Emet の `even` と Haskell の `odd` が相互に `import` して呼ぶ | コンパイルと実行が通る | I4 |

## 受けいれ条件

- A1: `tests/adr0103.rs` が `I1`〜`I4` を検証し、`cargo test --locked` 全テストが通過する。
- A2: 生成された静的バイナリおよび `wasm32-wasip1` 出力に `hs_init`（GHC RTS）および `libc` 依存が混入しない。

## テスト設計

`tests/adr0103.rs` に `adr0103_i1_haskell2010_polymorphic_import_without_annotations`、`adr0103_i2_reject_ghc_extensions_and_c_ffi`、`adr0103_i3_transparent_thunk_lazy_list_termination`、`adr0103_i4_mutual_recursion_emet_and_haskell`、および `adr0103_a2_no_ghc_rts_in_outputs` を実装する。

## トレードオフ

`FrontendValType` のみを使う方式よりも `mimoid ADR 0118` の `TypeInfo` 変換と 2 パス解決の実装コストは増えるが、Emet 利用者が境界ごとに冗長な型注釈を書く手間をなくし、Scala と Java に近い自然な相互運用を実現できる。

## 参考文献

- [調査報告: Emet から Haskell モジュールを直接 import する機能の実現可能性と仮ロードマップ](../research/2026-12-18-haskell-import-feasibility-and-roadmap.md)
- `tett23/mimoid` `ADR 0118`（`TypeInfo` インターフェース出力と透過的 thunk 境界）
- [ADR 0071: mimoid でコンパイルした peg-hs のパーサーを組み込む](0071-embed-the-parser-compiled-by-mimoid.md)
