# ADR 0031: 標準ライブラリの拡充および Golem 固有型の非予約化

Status: superseded [{"part":"結合テストの hover の応答時間の上限の確かめ","by":["docs/adr/0073-report-lsp-budget-overruns-without-failing-ci.md"],"kind":"replace"},{"part":"固定幅の関数","by":["docs/adr/0144-lower-int-and-nat-to-exact-integers.md"],"kind":"supplement","note":"固定幅の関数があふれたときに止まることと、折り返す関数を決める"}]

## 文脈

`emet` の標準ライブラリは [ADR 0007](0007-standard-library-and-independent-runtime.md) で Haskell 準拠のモジュール構成と公開シグネチャ群を定めたが、現行リポジトリには `.emet` で記述された標準ライブラリ実体が 1 本も存在しない。
加えて、`src/typesys.rs` が型クラスおよびインスタンスとして登録しているのは `Eq`、`Ord`、および `Show` の 3 つのみであり、残る 16 の標準型クラスの定義、多相メソッド、固定幅整数演算、および一部の評価器関数が欠けている。

一方、`emet` は組版システム `tett23/golem` から独立した汎用純粋関数型言語として設計されている（[ADR 0001](0001-language-core-syntax-and-evaluation.md)、[ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md)、[ADR 0028](0028-empty-import-syntax-and-semantics.md)）。
しかし、現行実装は `tett23/golem` 側の組版 IR（Intermediate Representation、中間表現）型である `Inline`、`Block`、`Layout.Drawing`、および `Host` と公開修飾語 `pub inline`、`pub block`、`pub filter`、`pub fn` を `E01013` 診断で一律に禁止および予約排除している。
組み込みホストである Golem 側が `HostModuleSpec`（[ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md)）を通じて `Golem::Inline` や `Golem::Block` などのホストモジュールを注入する際や、一般利用者が自身のプログラムで `Inline` や `Block` という名の型を定義する際、言語本体がこれらを予約または禁止していてはならない。

そのため、本 ADR は `tett23/golem` の ADR および実在の `.emet` ファイルから判明するすべての Golem 固有型を `emet` 本体で予約しない方針を確定し（[ADR 0001](0001-language-core-syntax-and-evaluation.md) の該当箇所を置き換える）、あわせて `.emet` 標準ライブラリ実装および欠落型クラスと評価器実装を補完する仕様を定める。

## 調査した事項

現行 `emet`（`7424989`）および `tett23/golem` のソース、ADR、ならびに全 `.emet` ファイルを調査し、次の一次事実を確かめた。

- **現行標準ライブラリの実装範囲と欠落（[src/stdlib.rs](../../src/stdlib.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/eval.rs](../../src/eval.rs)）**：
  - リポジトリ内に `.emet` 形式の標準ライブラリファイルは `0` 件であり、`ALL_STD_MODULES`（[src/stdlib.rs](../../src/stdlib.rs) 20–76 行、計 55 モジュール）と `STD_EXPORTS`（272–2596 行）が署名メタデータとしてハードコードされている。
  - [src/typesys.rs](../../src/typesys.rs)（1316–1547 行）で `ClassInfo` および `InstanceInfo` が登録されている型クラスは `Eq`、`Ord`、および `Show` の 3 つだけである。残る 16 クラス（`Read`、`Enum`、`Bounded`、`Num`、`Real`、`Integral`、`Fractional`、`RealFrac`、`Semigroup`、`Monoid`、`Functor`、`Applicative`、`Monad`、`MonadFail`、`Foldable`、`Traversable`）は型クラス定義および多相メソッドを持たず、`src/stdlib.rs`（596–743 行）に具体型向けの個別関数（`Bounded.minInt64` 正準名 `"Int.minBound64"`、`Bounded.maxInt64` 正準名 `"Int.maxBound64"`、`Functor.fmap`、`Applicative.pureMaybe`、`Monad.bindMaybe` 等）のみを置いている。
  - 署名表に存在する `Monad.bindMaybe`（正準名 `"Maybe.bind"`、[src/stdlib.rs](../../src/stdlib.rs) 713–719 行）は [src/eval.rs](../../src/eval.rs) に評価実装がなく、呼び出し時に `E02101` となる。固定幅型 `Word8`、`Word16`、`Word32`、`Word64`、`Int8`、`Int16`、`Int32`、`Int64`、および `Ratio` は [src/typesys.rs](../../src/typesys.rs)（984–992、1445–1453 行）に型名と `Eq`/`Ord`/`Show` インスタンスのみが登録されており、固有の算術または境界演算を持たない（`Word.toWord8` から `Word.toWord64` 等の一部変換のみ存在する）。
  - Emet の字句解析および構文解析（[src/syntax.rs](../../src/syntax.rs) 548–593, 627–633, 2501, 3609–3615, 3898–3911, 3977–4075 行）では、無名ラムダ（`\x ->`）、式内型注釈、演算子セクション、および記号列のメソッド定義は採用しておらず、`class` メソッド名は小文字始まり識別子（`TokKind::Lower`、末尾 `'` 可、例 `foldl'`）で書く契約になっている。
- **現行 `emet` の Golem 型予約禁止実装（[src/typesys.rs](../../src/typesys.rs)、[src/syntax.rs](../../src/syntax.rs)、[src/eval.rs](../../src/eval.rs)、[tests/adr0001.rs](../../tests/adr0001.rs)）**：
  - [src/typesys.rs](../../src/typesys.rs)（5645–5711 行）の `is_golem_ir_path`（先頭要素 `Inline` と `Block`、および `Layout.Drawing`）、`is_golem_ir_name`（`Host`）、および `check_type_expr_golem` は、宣言の型検査 10 箇所（6143, 6211, 6244, 6289, 6402, 6491, 6580, 6637, 6790, 7108 行）および式検査（3597–3607、3647–3654 行）でこれらが出現すると `E01013` エラーとして拒否している。
  - [src/syntax.rs](../../src/syntax.rs)（1869–1881 行）は `pub` 直後の `inline`、`block`、`filter`、および `fn` に対し `E01013` を発行している。[src/eval.rs](../../src/eval.rs)（2582–2585 行）にも未対応修飾識別子に対する `E01013` 返却が残っている。[tests/adr0001.rs](../../tests/adr0001.rs)（825–838 行）は `pub inline` と `Inline.Inline` に対する `E01013` 発生を検証している。一方、`HostModuleSpec`（[src/module.rs](../../src/module.rs) 137, 1389 行、[src/typesys.rs](../../src/typesys.rs) 6034 行）は `::` 結合名でホストモジュールを参照し、テストでは `"Golem"`（[tests/adr0024.rs](../../tests/adr0024.rs) 312–313 行）が利用可能である。
- **`tett23/golem` リポジトリの ADR と全 60 本の `.emet` に現れる Golem 固有型**：
  - 核モジュールおよび E02104 予約名（`modules/golem-emet/src/Golem/Emet/Check.hs` 190–244, 609–610, 836 行、`docs/golem-emet/specifications.md` 65, 69, 140 行）：Golem 側の Emet 統合実装では `Inline`、`Block`、`Layout`、`Pdf`、`File`、`Setting`、`Inlines`、`Blocks`、および `Varargs` を Golem 予約名とし、さらに公開種別語 `inline`、`block`、`filter`、`fn`、および `book` を用いている。
  - Golem ライブラリ群（`Builtins.hs` 38–540 行、`Host.hs` 86–106 行、`docs/adr/0579`、`0580`、`0586`、`0610`、`0614`、`0616`）：`Golem.Inline`（`Inline.Inline`、別名 `Inlines`、`QuoteSide`、`UnitClass`、`UnitVertical`、`FontFallbackRole`、`RubyAnnotation`、`CiteItem`、`Locator`、`LocatorValue`、`IndexKind`、`SeeKind`、`TcyContent`、`NumberStyle`、`KentenShape`、`RefKind`、`AkiAmount`、`FontAxis`、`Deferred`、`Span`、`Arg` 等）、`Golem.Block`（`Block.Block`、別名 `Blocks`、`PathRef`、`PathFill`、`StyleKey`、`StyleValue`、`HeadingAttrs`、`ListItem`、`DefGroup`、`Alignment`、`Table`、`ColumnWidth`、`Code`、`CodeLine`、`DiffMark`、`Figure`、`Wrap`、`Channel`、`BreakKind`、`PageControl` 等）、`Golem.Layout`（`Drawing`、`Item`、`Fill`、`Stroke`、`Segment`、`Transform`）、`Golem.Pdf`（`Program`、`Point`、`Operator`、`Fill`、`Cap`、`Join`、`Transform`、`Shading`）、`Golem.File`、および `Golem.Setting`（`WritingMode`、`VerticalNumbers`）が存在する。
  - 同梱命令用の非公開ホストモジュール（`Host`、`Builtins.hs` 79–103 行、`ADR 0616` 151–152 行）：`ImportSite`、`ImportExports`、`ImportLookup`、`TableSource`、`Diagnostic`、`TableMaterial`、`TableRead`、`VariableSource`、`BodySource`、`FrameSource`、`PrintingSource`、`NoteSource` 等の型および操作を備えている。
  - リポジトリ内の `.emet` 実例 60 本（`examples/driver/emet-samples/fn/filters.emet`、`examples/emet-generative-art/functions/shape.emet`、`extensions/aa.emet`、`manual/functions/book.emet`、`scripts/bench/path-drawing/art.emet` 等）：実コードでは主に `Golem.Inline`、`Golem.Block`、`Golem.Layout`、および `Golem.File` をインポートして利用している。

## 実装すること

### 1. Golem 固有型の非予約化と `E01013` 排除の撤廃（`src/typesys.rs`, `src/syntax.rs`, `src/eval.rs`, `src/explain.rs`, `tests/adr0001.rs`）

`tett23/golem` 由来のすべての組版およびホスト型名、モジュール名、ならびに修飾語（`Inline`、`Block`、`Inlines`、`Blocks`、`Varargs`、`Layout`、`Pdf`、`Setting`、`Drawing`、`Program`、`Host`、`Golem.Inline`、`Golem.Block`、`Golem.Layout`、`Golem.Pdf`、`Golem.File`、`Golem.Setting`、`inline`、`block`、`filter`、`fn`、`book`、およびこれら配下のすべてのコンストラクタと補助型名）について、`emet` 言語本体での組み込み定義、名前予約、および使用禁止を一切行わない。

- **型および式チェックでの拒否撤廃（[src/typesys.rs](../../src/typesys.rs)）**：`is_golem_ir_path`、`is_golem_ir_name`、および `check_type_expr_golem`（5645–5711 行）と、宣言検査 10 箇所（6143, 6211, 6244, 6289, 6402, 6491, 6580, 6637, 6790, 7108 行）および式検査（3597–3607、3647–3654 行）の呼出をすべて削除する。これにより、`data Inline = ...` や `type Blocks = List Inline`、あるいは `Host` や `Layout.Drawing` の定義と参照が通常の識別子やユーザー型として受理され、`HostModuleSpec` 経由でホストが `Golem::Inline` 等を提供する際も言語本体と衝突しない。
- **`pub` 装飾語専用拒否と評価時残存コードの撤廃（[src/syntax.rs](../../src/syntax.rs), [src/eval.rs](../../src/eval.rs)）**：[src/syntax.rs](../../src/syntax.rs)（1869–1881 行）の `pub inline`、`pub block`、`pub filter`、`pub fn` に対する `E01013` 専用エラー検査を削除する。撤廃後、`parse_visibility` は非括弧トークンに対し `VisibilitySpec::Pub` を返すため、`pub inline :: Int -> Int` に続く `inline x = x` の定義は通常の公開宣言 `inline` として受理され、宣言開始として成立しない不正トークン列や型シグネチャを持たない等式直付けの `pub inline x = x` 等（[src/syntax.rs](../../src/syntax.rs) 2724–2730 行）のみ後続の `parse_top_decl` が `E01009` として報告する。合わせて [src/eval.rs](../../src/eval.rs)（2582–2585 行）の残存 `"E01013"` 返却を `E02101` へ置き換え、`E01013` を発行する箇所を全ソースからゼロにする。
- **診断コード互換性（[src/explain.rs](../../src/explain.rs)）**：[ADR 0005](0005-diagnostic-principles-and-explain.md) のコード不変原則に基づき `E01013` の番号自体は他用途へ再利用せず、解説文を「かつて Golem 固有要素の除外に割り当てられていた廃止コード」へ更新する。なお、[src/effects.rs](../../src/effects.rs) の `File`（11 種の保護組込ホストエフェクトの 1 つ）は `emet` 標準ライブラリ固有のファイルシステム作用エフェクトであり、Golem 側の `Golem.File` とは別名空間であるため既存の `PROTECTED_HOST_EFFECTS` を維持する。
- **ADR 間の整合**：採択時に [ADR 0001](0001-language-core-syntax-and-evaluation.md)（3 行目）の `Status: superseded [...]` 変更配列へ `{"part":"実装すること","by":["docs/adr/0031-complete-stdlib-and-unreserve-golem-types.md"],"kind":"replace","note":"Golem固有修飾語および組版IR型E01013除外の撤廃"}` 相当の変更を記録し、[tests/adr0001.rs](../../tests/adr0001.rs) の該当アサーション（825–838 行）を本 ADR の不変条件整合へ更新する。

### 2. 埋め込み `.emet` 標準ライブラリの実装（`stdlib/*.emet`, `src/stdlib.rs`）

これまで署名メタデータのみであった純粋標準ライブラリモジュール群について、実際の `.emet` ソースモジュールを `stdlib/` 配下へ実装し、`include_str!` によってコンパイル時バイナリへ静的に埋め込む。

- **ゼロディスク依存およびキャッシュ**：`stdlib/` の `.emet` 群はコンパイル時にバイナリへ埋め込み、起動時のディスク参照や `musl` 静的リンクおよび `MemorySourceProvider`（[ADR 0024](0024-embeddable-library-api-vfs-and-golem-c-abi.md)）の自己完結性を損なわない。さらに `std::sync::OnceLock` による事前パース済みモジュールキャッシュを備え、毎回の型検査および LSP（Language Server Protocol）更新で標準ライブラリ文字列を再パースせず、[ADR 0030](0030-lsp-and-ci-performance-budgets.md) で定める 16 ms の応答予算と両立させる。
- **収録モジュールと実装層**：`stdlib/` に少なくとも `Prelude.emet`、`Eq.emet`、`Ord.emet`、`Show.emet`、`Read.emet`、`Enum.emet`、`Bounded.emet`、`Num.emet`、`Real.emet`、`Integral.emet`、`Fractional.emet`、`RealFrac.emet`、`Semigroup.emet`、`Monoid.emet`、`Functor.emet`、`Applicative.emet`、`Monad.emet`、`MonadFail.emet`、`Foldable.emet`、`Traversable.emet`、`List.emet`、`NonEmpty.emet`、`Maybe.emet`、`Either.emet`、`Function.emet`、`Tuple.emet`、`Char.emet`、`String.emet`、`Symbol.emet`、`Bytes.emet`、`Map.emet`、`Set.emet`、`Int.emet`、`Word.emet`、`Bits.emet`、および `Ratio.emet` の純粋宣言と高階関数定義を実装し、`src/stdlib.rs` の公開カタログと整合させる。システムプリミティブや文字エンコードおよび暗号と接続するプリミティブは既存の組込プリミティブまたは `stdlib/*.emet` からの再公開として統一し、純粋関数で書ける高階コンビネータ、データ型ヘルパ、および標準型クラスインスタンスは `.emet` ソースで定義する。

### 3. 残り 16 型クラスの登録、欠落評価器実装、および固定幅数値演算（`src/typesys.rs`, `src/eval.rs`, `src/stdlib.rs`, `src/compiler/`）

- **全 19 標準型クラスの `ClassInfo` および `InstanceInfo` 完備（[src/typesys.rs](../../src/typesys.rs)）**：既存の `Eq`、`Ord`、`Show` に加え、`Read`、`Enum`、`Bounded`、`Num`、`Real`、`Integral`、`Fractional`、`RealFrac`、`Semigroup`、`Monoid`、`Functor`、`Applicative`、`Monad`、`MonadFail`、`Foldable`、および `Traversable` を組込型クラスとして登録し、スーパークラス制約（例：`Eq a => Ord a`、`Functor f => Applicative f => Monad f`）と主要データ型（`Nat`、`Int`、`Rat`、`Bool`、`Char`、`String`、`Ordering`、`Unit`、`List`、`Maybe`、`Either`、タプル等）の標準インスタンスおよび Emet 構文（`TokKind::Lower` 識別子）による多相メソッド（`fmap`、`mapConst`、`pure`、`ap`、`liftA2`、`bind`、`seq`、`fail`、`append`、`mempty`、`mconcat`、`foldMap`、`foldr`、`foldl'`、`traverse`、`sequenceA`、`minBound`、`maxBound`、`toEnum`、`fromEnum`、`properFraction`、`read`）を定義する。既存の具体型ヘルパ（`Bounded.minInt64` 正準名 `"Int.minBound64"`、`Bounded.maxInt64` 正準名 `"Int.maxBound64"`、`Applicative.pureMaybe`、`Monad.bindMaybe`、`MonadFail.failMaybe`、`Traversable.mapMaybe`）も互換のため維持する。
- **欠落ランタイム関数の実装（[src/eval.rs](../../src/eval.rs)、[src/compiler/](../../src/compiler/mod.rs)）**：未実装であった `Monad.bindMaybe`（正準名 `"Maybe.bind"`）を評価器とコンパイラ降下へ実装し、`STD_EXPORTS`（`src/stdlib.rs` 272–2596 行）内のすべての正準シンボルが呼び出し時に未実装 `E02101` とならないよう 1 対 1 接続を検証する。
- **固定幅数値と `Ratio` 演算の実装（[src/stdlib.rs](../../src/stdlib.rs)、[src/typesys.rs](../../src/typesys.rs)、[src/eval.rs](../../src/eval.rs)）**：既に型名が登録されている `Int8`、`Int16`、`Int32`、`Int64`、`Word8`、`Word16`、`Word32`、`Word64`、および `Ratio` について、それぞれの `Bounded` インスタンス、ビットおよび算術基本操作（`Int.minBound64`/`Int.maxBound64` および `Word.toWord8`..`Word.toWord64` 互換を含む）、および有理数変換を整え、`Double`、`Float`、`Floating`、`RealFloat`、`IO`、および `unsafePerformIO` は引き続き除外する（[ADR 0001](0001-language-core-syntax-and-evaluation.md)、[ADR 0007](0007-standard-library-and-independent-runtime.md)）。

## 実装しないこと

- `Golem.Inline`、`Golem.Block`、`Golem.Layout`、`Golem.Pdf`、`Golem.Setting`、`Inlines`、`Blocks`、`Varargs`、および `Host` の `emet` 本体組み込み型や標準ライブラリとしての定義および予約。
- 浮動小数点数（`Float`、`Double`、`Floating`、`RealFloat`）および `IO` モナドと `unsafePerformIO` の導入。
- 未導入の並行プリミティブモジュール `Control.Concurrent` および `stm` の実装（別 ADR とし、本 ADR の範囲外とする）。

## 不変条件

- I1: Golem 固有の型名およびモジュール名（`Inline`、`Block`、`Inlines`、`Blocks`、`Varargs`、`Layout`、`Pdf`、`Setting`、`Drawing`、`Program`、`Host`、ならびに `Inline.Text` や `Layout.Drawing` 等の修飾形式）および `inline`、`block`、`filter`、`fn`、`book` という小文字識別子は、ユーザー宣言（`data`、`type`、関数名、仮引数名）および `HostModuleSpec` で `E01013` エラーなく自由に使用できる。
- I2: 組み込み済み全 19 の標準型クラス（`Eq`、`Ord`、`Show`、`Read`、`Enum`、`Bounded`、`Num`、`Real`、`Integral`、`Fractional`、`RealFrac`、`Semigroup`、`Monoid`、`Functor`、`Applicative`、`Monad`、`MonadFail`、`Foldable`、`Traversable`）は型検査環境で有効であり、標準インスタンス上の多相関数呼び出しが正しい型推論結果および評価値を返す。
- I3: `stdlib/*.emet` で構成された標準ライブラリは外部ファイルへのパス依存なしに `include_str!` で解決でき、`STD_EXPORTS` に列挙されたすべての純粋および組込関数（`Monad.bindMaybe` 含む）が `E02101` による未実装エラーを起こさずに評価および降下できる。
- I4: 標準ライブラリ追加後も、`emet lsp --stdio` による [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の応答時間上限（`<= 16` ms）および `x86_64-unknown-linux-musl` + `+crt-static` 静的ビルド契約（外部クレート依存 `mimoid` のみ）が損なわれない。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `data Inline = Text String`、`type Blocks = List Inline`、`data Host = MkHost Int`、`pub inline :: Int -> Int` に続く `inline x = x` | いずれも `E01013` を出さず構文解析および型検査を通過する | I1 |
| `HostModuleSpec` でモジュール `"Golem::Inline"` と型 `Inline`、および `"Golem::Block"` を注入し `import Golem::Inline` と `import Golem::Block` を記述 | 言語本体と衝突せず `Golem::Inline` 由来の値と型を利用できる | I1 |
| `inc :: Int -> Int; inc x = x + 1` に対する `fmap inc (Just 2)`、`val :: Maybe Int; val = pure 3`、`foldr add 0 [1, 2, 3]`、および `b :: Int8; b = minBound` | 対応する型クラス制約を解決し、`Just 3`、`Just 3`、`6`、および `-128` を返す | I2 |
| 作業ディレクトリに `stdlib/` を置かない隔離ディレクトリまたは `MemorySourceProvider` からの `import std::List` および `Monad.bindMaybe` 実行 | バイナリ埋め込みソースと組込実装により解決および評価に成功する | I3 |
| 標準ライブラリ統合状態で `sh scripts/bench/lsp-budget.sh` および `musl` ビルドを実行 | LSP 各操作 `<= 16` ms かつ `Cargo.toml` 依存は `mimoid` のみでビルド成功する | I4 |

## 受けいれ条件

- A1: `src/typesys.rs`、`src/syntax.rs`、および `src/eval.rs` から Golem 固有の予約排除検査（`E01013`）が撤廃され、`Golem` の `.emet` 実例および ADR に現れる全 Golem 固有型名と一般識別子をユーザーコードおよび `HostModuleSpec` で定義と参照でき、[ADR 0001](0001-language-core-syntax-and-evaluation.md) の変更記録と `tests/adr0001.rs` が整合している。
- A2: `stdlib/*.emet`（コンパイル時埋め込みと `OnceLock` キャッシュ）、全 19 標準型クラスの `ClassInfo` と `InstanceInfo`、固定幅数値演算、`Monad.bindMaybe` を含む欠落評価器実装、ならびに `STD_EXPORTS` 全関数の評価および `src/compiler/mcore_ir.rs`（`MCOR` 中間表現バイナリ生成）への降下接続が完了している。
- A3: [docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) が最新化され、`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked --all-targets`、および静的 `musl` ビルドと [ADR 0030](0030-lsp-and-ci-performance-budgets.md) の予算検査（導入後 `16` ms 以下維持）が通過する。

## テスト設計

- 統合テスト `tests/adr0031.rs` で次の識別子名のテストを実装し、あわせて既存の [tests/adr0001.rs](../../tests/adr0001.rs)、[tests/adr0007.rs](../../tests/adr0007.rs)、および予算計測を実行して確認する。
  - `adr0031_i1_golem_types_and_identifiers_unreserved_for_user_and_host`（`Inline`、`Block`、`Inlines`、`Blocks`、`Varargs`、`Layout`、`Drawing`、`Pdf`、`Setting`、`Host`、および `inline`、`block`、`filter`、`fn`、`book` のユーザー定義と `"Golem::Inline"` の `HostModuleSpec` 注入が `E01013` なしで通過することを検証）
  - `adr0031_i2_all_nineteen_typeclasses_registered_with_polymorphic_methods`（`Eq` から `Traversable` まで全 19 型クラスの型検査、スーパークラス制約、標準インスタンス、および多相評価を検証）
  - `adr0031_i3_embedded_stdlib_emet_modules_and_eval_complete_coverage`（外部ディスクの `stdlib/` 不在環境および `MemorySourceProvider` 下での全 `stdlib/*.emet` 解決、`STD_EXPORTS` 純粋および組込全項目の評価成功、ならびに `Monad.bindMaybe` の動作を検証）
  - `adr0031_i4_stdlib_preserves_lsp_16ms_budget_and_static_musl_contract`（標準ライブラリ統合下での LSP キャッシュ動作と予算計測、`Cargo.toml` 依存不変を検証）
  - `adr0031_a1_e01013_removed_from_syntax_typesys_eval_and_adr0001_updated`（`src/syntax.rs`、`src/typesys.rs`、`src/eval.rs`、`src/explain.rs`、[ADR 0001](0001-language-core-syntax-and-evaluation.md)、および `tests/adr0001.rs` の更新整合を検証）
  - `adr0031_a2_stdlib_emet_files_fixed_width_numeric_and_compiler_lowering`（`stdlib/*.emet` 群のパース、`Int8`..`Int64`/`Word8`..`Word64`/`Ratio` 演算、および `src/compiler/mcore_ir.rs` への降下通過を検証）
  - `adr0031_a3_docs_specs_readme_roadmap_and_full_ci_synced`（[docs/specifications.md](../specifications.md)、[docs/roadmap.md](../roadmap.md)、[README.md](../../README.md)、および [README.ja.md](../../README.ja.md) の整合と全検査通過を検証）

## トレードオフ

- **`.emet` 埋め込みと Rust 組み込みの二層維持**：純粋関数をすべて Rust 組み込みに残す方がコンパイル時バイナリはわずかに小さいが、`stdlib/*.emet` を埋め込むことで型定義、クラスインスタンス、および LSP の定義元ジャンプやホバー情報に標準コードそのものを提示でき、テストと意味論の自己一貫性が高まる。
- **`E01013` の撤廃と過去互換テスト更新**：[ADR 0001](0001-language-core-syntax-and-evaluation.md) で一時導入された `E01013` 検査を撤廃してテストを更新する手間は生じるが、汎用言語としての純粋性と Golem 側 `HostModuleSpec` 統合時の自由度を回復する利点が大きい。

## 参考文献

- `tett23/golem` `modules/golem-emet/src/Golem/Emet/{Builtins,Check,Host,Types}.hs`、`docs/golem-emet/specifications.md`、`docs/adr/0579`、`0580`、`0586`、`0610`、`0614`、`0616`
- `docs/research/standard-library-specification.md`（Haskell `base-4.22.0.0` 対応設計）
