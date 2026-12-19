# ADR 0116: mimoid（PatternGuards、PatternSynonyms、ViewPatterns 対応）への Emet 追従と統合検証

Status: accepted-pending

## 文脈

[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) では、`StrictHaskell2010` の安全性を保ったまま `tett23/peg-hs` の実用パッケージを取り込めるよう、`PatternSynonyms` と `ViewPatterns` を Emet の安全な構文糖衣（`SAFE_SUGAR_EXTENSIONS`）としてすでに許可している。
また、先行する [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) では、`peg-runtime` を無改造で取り込むための拡張許可と境界エクスポート制御を定めている。

しかし、Emet が現在固定している `mimoid` リビジョン（`6400689533a338eaba29d94586e0162152977d61`）は、Haskell 2010 標準の `PatternGuards` および [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) で許可済みの `PatternSynonyms` と `ViewPatterns` に未対応であるため、`peg-grammar`、`peg-codegen`、および `peg-lsp` を取り込めない。
言語文法および `mimoid-hs` コンパイラ本体の設計と実装は `tett23/mimoid ADR 0136` として `mimoid` 側で進めるため、本 ADR では `tett23/mimoid ADR 0136` の完了後に行う Emet 側の依存固定更新と統合テストの要件を定める。

## 調査した事項

`peg-hs` の 3 パッケージ（`peg-grammar` 23 ファイル、`peg-codegen` 1 ファイル、`peg-lsp` 6 ファイル、計 30 ファイル）に対し、Emet が固定している `mimoid` リビジョン（`6400689533a338eaba29d94586e0162152977d61`）の `languages/haskell/grammar/Haskell.hpeg` を用いて `$HOME/.local/opt/emet-peg-hs-3ec8b81/bin/peg-hs parse --interpret <Haskell.hpeg> --format json <file>` を実行した結果、14 ファイルが成功し、16 ファイルが失敗した（`peg-grammar` 13 件、`peg-codegen` 1 件、`peg-lsp` 2 件）。

トップレベル宣言ごとに失敗箇所を切り分けた結果、`Peg/Grammar.hs:248` の Haddock コメントや `Peg/Grammar/Types.hs:244-245` の `let ... in ...` や `Peg/Codegen.hs:466` 付近は現行 `Haskell.hpeg` で単独パースに成功した。
実際の失敗原因は `PatternGuards`（`Peg/Grammar/Assemble.hs:75, 83, 488-490`、`Peg/Lsp/Interpret.hs:70`、`Peg/Grammar.hs:397-398`、`Peg/Grammar/Types.hs:281-284, 322-327, 427`、`Peg/Codegen.hs:637, 984`）、`PatternSynonyms`（`Peg/Grammar.hs:275-276`）、および `ViewPatterns`（`Peg/Grammar.hs:276`）に限定される。

Emet 側では、[Cargo.toml](../../Cargo.toml#L14-L15) と [Cargo.lock](../../Cargo.lock) が `mimoid` および `mimoid-hs` を `6400689533a338eaba29d94586e0162152977d61` に固定している。
一方で、[src/haskell_import.rs](../../src/haskell_import.rs#L44-L45) は [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) に基づき `PatternSynonyms` と `ViewPatterns` をすでに許可リストに含めているため、Emet 側の構文拡張ポリシー自体の追加変更は不要である。

## 実装すること

1. **`tett23/mimoid` 依存リビジョンの更新**:
   `tett23/mimoid ADR 0136` が `mimoid` の `main` へ実装およびマージされた後、Emet の [Cargo.toml](../../Cargo.toml#L14-L15) の `mimoid` および `mimoid-hs` の `rev` を該当コミットへ更新し、[Cargo.lock](../../Cargo.lock) と [fuzz/Cargo.lock](../../fuzz/Cargo.lock) を `--locked` 整合状態で再生成する。

2. **文書およびテストの同期**:
   [README.md](../../README.md)、[README.ja.md](../../README.ja.md)、および [docs/specifications.md](../../docs/specifications.md) の固定 `mimoid` リビジョン表記と仕様一覧を更新する。
   あわせて、統合テスト `tests/adr0116.rs` を追加し、Emet の `lang = "haskell"` 依存として `PatternGuards`、`PatternSynonyms`、および `ViewPatterns` を使う Haskell モジュールを取り込み、コンパイルおよび実行できることを検証する。

## 実装しないこと

- `mimoid` 側の `Haskell.hpeg` 文法および `mimoid-hs`（`program.rs`、`infer.rs`、`lower.rs`）の実装（`tett23/mimoid ADR 0136` で実施する）。
- [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md) および [ADR 0115](0115-peg-runtime-unboxed-extensions-and-boundary-export.md) で許可対象外の拡張（`ForeignFunctionInterface`、`CPP`、`StaticPointers`、`TypeFamilies`、`TemplateHaskell` 等）の許可。
- `peg-grammar` が不足している `System.Directory` および `System.IO.Error` への追従（提案中の `docs/adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md` で実施する）。

## 型とデータ構造

Emet 側の型定義や IR スキーマに変更はない。
更新後の `mimoid` および `mimoid-hs` クレートから出力される `FrontendCoreModule` は既存の `src/haskell_import.rs` の境界ラッパーおよび `src/compiler/mcore_ir.rs` の降下パスとそのまま互換である。

## 不変条件

- `I1`: Emet の `lang = "haskell"` 依存において、カンマ区切りの複数ガード、`pat <- expr` パターンガード、および `let` ガードを含む Haskell モジュールを取り込んでコンパイルおよび実行したとき、`pat <- expr` の照合失敗時は次のガード節へフォールバックする。
- `I2`: `PatternSynonyms`（型注釈、`<-` 単方向、`=` 双方向、および `{...}` レコード形式）および `ViewPatterns`（`(expr -> pat)`）を含む Haskell モジュールは、`StrictHaskell2010SafeSugar` ポリシー下で Emet から取り込みおよび実行できる。
- `I3`: Emet の [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、および [fuzz/Cargo.lock](../../fuzz/Cargo.lock) が参照する `mimoid` と `mimoid-hs` のリビジョンが一致し、`cargo test --locked` で `tests/adr0116.rs` を含む全テストが通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `Just x <- m, x > 0` を持つ `case` または関数ガードを含む Haskell 依存 | 取り込みと実行に成功し、`m = Just 0` では次のガード節へフォールバックする | `I1` |
| `let d = f x` を含む複数ガード（`Assemble.hs:84, 489` 形式） | `d` が後続ガードと本体で束縛されて正しい結果を返す | `I1` |
| `pattern Diagnostic :: ...` と `(render -> msg)` を含む Haskell 依存 | `StrictHaskell2010SafeSugar` を通過し、照合時にビュー関数が評価される | `I2` |
| [Cargo.toml](../../Cargo.toml) と [Cargo.lock](../../Cargo.lock) の `mimoid` リビジョン検査 | 両ファイルの `mimoid` と `mimoid-hs` のリビジョンが一致し全テストが通る | `I3` |

## 受けいれ条件

- `A1`: `tett23/mimoid ADR 0136` が `mimoid` 側で `accepted` かつ実装完了し、`peg-grammar`、`peg-codegen`、および `peg-lsp` の全 30 `.hs` ファイルが更新後の `Haskell.hpeg` で構文エラーなくパースできる。
- `A2`: Emet の [Cargo.toml](../../Cargo.toml#L14-L15)、[Cargo.lock](../../Cargo.lock)、および [fuzz/Cargo.lock](../../fuzz/Cargo.lock) が `tett23/mimoid ADR 0136` を含むリビジョンへ更新され、関連文書の記述が同期されている。
- `A3`: `tests/adr0116.rs` が不変条件 `I1` から `I3` を検証し、`cargo test --locked` の全テストが通過する。

## テスト設計

`tests/adr0116.rs` に次のテストを実装する。

- `adr0116_i1_pattern_guards_and_let_guards`: `pat <- expr` ガード、カンマ区切り複数ガード、および `let` ガードを含む Haskell モジュールを Emet から `import` し、照合成功および次ガード節へのフォールバックを検証する（`I1`）。
- `adr0116_i2_pattern_synonyms_and_view_patterns`: `PatternSynonyms`（レコード形式を含む）と `ViewPatterns` を使う Haskell モジュールを `import` し、パターン照合とビュー評価が正しく動作することを検証する（`I2`）。
- `adr0116_i3_mimoid_revision_consistency`: `Cargo.toml` と `Cargo.lock` の `mimoid` および `mimoid-hs` リビジョンが一致することを検証する（`I3`）。

## トレードオフ

`mimoid` 側の設計詳細を `tett23/mimoid ADR 0136` へ委譲し、Emet 側の ADR を依存追従と Emet 境界での統合検証に限定することで、両リポジトリ間で不変条件や文法規則が二重管理されるのを防げる。
一方で、`tett23/mimoid ADR 0136` が完了するまで本 ADR は `accepted` へ進められないが、前提依存が明確であり手戻りを抑えられる。

## 参考文献

- [ADR 0111: Haskell import における安全な構文糖衣の許可、.cabal 参照、および依存パス指定の整理](0111-haskell-import-safe-sugar-and-cabal-config.md)
- [ADR 0113: mimoid を 6400689 へ更新し mcore-ir の ValType タグ 6..=8 に対応する](0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)
- [ADR 0115: peg-runtime 無改造取り込みのための非ボックス化拡張と RankNTypes の許可および境界エクスポート制御](0115-peg-runtime-unboxed-extensions-and-boundary-export.md)
- 提案中: `docs/adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md`（`mimoid` の `System.Directory` と `System.IO.Error` 補完への Emet 追従と `hs::` 統合）
- [調査報告: peg-hs の Emet Haskell import 到達範囲調査（2026-12-18）](../research/2026-12-18-peg-hs-haskell-import-coverage.md)
- `tett23/mimoid` `ADR 0136`: `docs/adr/0136-haskell-pattern-guards-pattern-synonyms-and-view-patterns.md`
