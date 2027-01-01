# emet

[![Docs](https://github.com/tett23/emet/actions/workflows/docs.yml/badge.svg)](https://github.com/tett23/emet/actions/workflows/docs.yml)

`emet` は、Rust で実装する Haskell ライクな関数型プログラミング言語である。

[English README](README.md)

英語版が正である。
README.ja.md はその日本語訳である。

## 状態

初期の[言語仕様書](docs/specifications.md)と基礎 ADR（`docs/adr/` 配下、すべて `accepted`）を採択し、言語核、評価器、コンパイラ基盤、標準ライブラリ、テストランナー、および CLI の基礎実装を完了している。
今後の計画と未決事項は [docs/roadmap.md](docs/roadmap.md) で管理し、既存リポジトリから抽出した調査資料と設計提案は `docs/research/` に置いている。

- [tett23/golem における Emet 言語仕様の抽出](docs/research/golem-emet-specification.md)
- [tett23/mimoid における Emet 拡張仕様とバックエンド要件の抽出](docs/research/mimoid-emet-extensions-and-backend.md)
- [Emet 言語仕様の提案](docs/research/language-specification-proposal.md)
- [emet CLI 仕様の提案](docs/research/cli-specification-proposal.md)
- [標準ライブラリの仕様調査（Haskell 準拠 API と Go 準拠の libc 非依存および OpenSSL 非依存基盤）](docs/research/standard-library-specification.md)
- [標準テストライブラリの仕様調査（Haskell テストライブラリ群の統合と過去ログ最適化並列ランナー）](docs/research/testing-library-specification.md)

- [形式検証対象モデルの境界と実装対応](docs/research/formal-verification-models.md)
- [`tasty` と `falsify` および依存型前提テスト基盤の比較調査](docs/research/2026-12-16-tasty-falsify-dependent-pbt-and-test-libraries.md)

CST と AST の取得では [tett23/peg-hs](https://github.com/tett23/peg-hs) rc7 JSON と rc8 CBOR の復号に加え、rc10 の `libpeghs` C ABI によるインプロセス解析（`--libpeghs`、`LIBPEGHS`、`PEGHS_LIB_DIR`、および任意の `--features peghs`、crates.io 依存追加なし）に対応し、Rust 製の木構造評価器と `mCore`、`mSSA`、WebAssembly への段階的コンパイル基盤（差動比較テスト付き）を実装している。
外部 `peg-hs` CLI を使うときは、子プロセスの標準出力を読みながら CBOR を復号する。

Emet は、実行ファイルに埋め込んだ文法 [grammar/Emet.hpeg](grammar/Emet.hpeg) と peg-hs で `.emet` のソースを解析する。
コマンド、埋め込みライブラリ、C ABI、整形器、LSP は、どれもこの方法で解析する。
そのため、テストの実行と、ソースに対する Emet の実行には peg-hs が必要である。
Emet は、プロセスで使える解析の手段のうち最初のものを使う。
順に、ホストが C ABI（`emet_set_parser_callback`）で登録したコールバック、libpeghs、`PEG_HS` か `PATH` で見つけた外部の `peg-hs parse --interpret` である。
静的リンクの musl のビルドは外部 CLI を使う。
`wasm32-wasip1` のビルドは子プロセスを起動できず libpeghs も読めないので、ホストのコールバックでだけ解析する。
どれも無いときは、解析は `E01014` を返す。
詳しくは[仕様書](docs/specifications.md)と [Emet ADR 0063](docs/adr/0063-parse-sources-with-peg-hs.md) にある。

Emet で検証する peg-hs を用意するには、まだ存在しない配置先をセットアップスクリプトに渡す。
ビルドには Git、Cabal と、上流のプロジェクトが指定する GHC が必要である。
Linux では `patchelf` も必要になる。

```sh
scripts/setup-peg-hs.sh "$HOME/.local/opt/emet-peg-hs-b4d5179"
```

スクリプトは `b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` から CLI と libpeghs をビルドし、そのコミットを `REVISION` に記録する。
`LIBPEGHS` に `lib/shared/` にある共有ライブラリ（`libpeghs.so`、macOS では `libpeghs.dylib`）を、または `PEG_HS` に配置先の `bin/peg-hs` を設定する。
`emet::peg_json` を呼び出す側は、どちらのパスも `PegHsConfig` で選べる。

また、コンパイラ停止性モデル（`formal/Termination.lean`）および並列テストスケジューラ仕様（`formal/TestScheduler.tla` および有界設定 `formal/TestScheduler.cfg`）を定義し、`lean-toolchain` で版を固定している。

[帰納的契約の試作](docs/adr/0048-check-inductive-contracts.md)は、自然数上の純粋関数の数学的モデルに対する明示的な証明を検査する。
Rust のテストから内部 API を使い、結果はモデルに対してのみ有効である。

## 概要

Emet は、組版システム [tett23/golem](https://github.com/tett23/golem) の内部で純粋関数型の拡張言語として生まれた。
本プロジェクトでは、Emet を切り出して独立した Haskell ライクのプログラミング言語として Rust で実装および発展させることを目指す。

初期の Emet 仕様から引き継ぐ主な特徴は、次のとおりである。

- **字下げに依存しない構文と宣言注釈**：オフサイドルールやセミコロンを持たず改行によって宣言、`where` の束縛、および `case` の分岐を区切り、コンパイラプラグマ構文（`{-# ... #-}` および `#pragma`）を禁止して連鎖エラーなしの単一診断コード `E01015` で拒否しつつ、ホスト固有修飾語を予約せずに最上位宣言の前に積載可能な意味論非干渉の宣言注釈 `@ident` および `@ident(...)` を備える。
  ラムダ `\x y -> e` は、書いた場所で見える変数を捕捉し、本体はできるだけ右へ伸びる。関数の引数や演算子の項に置くときは、`map (\x -> x + 1) xs` のように括弧で囲む。
- **静的型検査、Hindley-Milner 型推論、高階カインド、GADTs、および依存精製型**：最上位の型シグネチャを必須としつつ局所束縛の型を推論し、34 の標準型クラス、高階カインド多相（HKT）、および GADTs を採用するとともに、依存型、精製型、および `assume` を最初から導入する。
  型の内側でも `forall` で量化できる。`(forall a. a -> a) -> (Int, Bool)` のようなランク N の型（型とエフェクト行を束縛できる）はシグネチャを手がかりに双方向で検査し、深い包摂はしない。引数のそろわない型シノニムは型演算子として、高階の型の引数に渡せる。
  エフェクト行はカインド `Row` を持つので、`data Task e a = Task (Unit -> <|e> a)` のように行をパラメータに取る型を書け、`Task (<Ask>) Int` のように括弧で囲んだ行を型の適用の引数に渡せる。
  データ型と型クラスの宣言は、推論で決まらないパラメータのカインドを先頭で一般化し（宣言の先頭で量化するカインド多相）、`data Proxy (t :: k) = Proxy` のように小文字のカインドの変数も書けるため、`data Proxy t = Proxy` のカインドは `forall k. k -> *` になり、`Proxy Int` と `Proxy Maybe` で同じ型構築子を使える。
- **埋め込み `.emet` 標準ライブラリと固定幅数値演算**：70 モジュールの `.emet` 標準ライブラリ実体（`stdlib/`）を `OnceLock` 解析済みキャッシュ付きでバイナリへ埋め込み、外部ファイル非依存の `MemorySourceProvider` 解決、124 個の無修飾 `Prelude` 関数（`last`、`init`、`takeWhile`、`dropWhile`、`unzip`、`replicate`、`lines`、`unlines`、`words`、`unwords`、`apply`、`until`、`subtract`、`quotRem`、`divMod`、`realToFrac`、`enumFromTo`、`enumFromThenTo`、`scanl`、`scanr`、`splitAt`、`span`、`break`、`lookup`、`zip3`、`unzip3`、全域 `Maybe` 返却の `minimum` と `maximum`、および `mapM`、`sequence`、`mapM_`、`sequence_` を含む）、評価器でもネイティブと wasm でも同じ値になる任意の大きさの `Int` と `Nat`、あふれると止まる `Int8`..`Int64` と `Word8`..`Word64` の固定幅演算、名前で選ぶ折り返しの関数（`Int.wrappingAdd8`、`Word.wrappingMul32`、`Int.wrapToInt64`、`Bits.wrappingShiftL`）、`Ratio` の演算、Golem 連携向けの `List` および `String` 関数群（`List.at`、`List.foldl`、`List.isEmpty`、`List.range`、`String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、`String.toNat`、`String.toInt`、`String.all`、`String.any`）、および `Inline` や `Block` などのホスト固有型を予約しない汎用名前空間を提供する。
  `Float` と `Double` は binary32 と binary64 の数で、リテラル、`+`、`-`、`*`、`/`、比較、`show`、`read`、および `std::Float` と `std::Double` の関数を持つ。全ての経路で動く。ただし、`Rat` との間の変換は、ネイティブと wasm のビルドが拒む。
  `Bytes.slice` は直接評価器と mSSA VM で元のバイトバッファを共有する。
  不変バイト列には `ByteString` を使い、Unicode スカラ値で数える UTF-8 テキストには `Text` を使う。
  文字列リテラルは `Text.pack` で変換し、UTF-8 の符号化と復号には `Text.Encoding` を使う。
  `ByteString.fromBytes` と `ByteString.toBytes` は変換前のバイトバッファを共有する。
  `ByteString.Char8` は Latin-1 の文字を受け付ける。
  標準コンテナおよび配列として、永続 AVL 木ベースの `Map`、`Set`、`IntMap`、`IntSet`、`Sequence`、`Tree`、`Graph`、`Ix` 付き全域 `Array` / `DenseArray`、ランク N 型 `runST` で領域脱出を静的に防ぐ `ST` / `STArray`、開いた可変領域 `Mut` / `MutArray`、および依存型およびカインド多相向けの `Vec`、`Fin`、`Proxy`、`EqType` を備える（[ADR 0085](docs/adr/0085-containers-arrays-and-effectful-mutable-collections.md)）。
  さらに Haskell `base` 互換拡張として、標準代数的エフェクトの `std::Effect`（`Reader`、`State`、`Writer`、`Except`）、`std::Bool`、空データ型 `std::Void`（`absurd`、`vacuous`）、`Ord.Down` と `Ord.comparing`、シングルトン自然数 `Fin.SNat`、全域の `List`（`sortOn`、`partition`、`group`、`mapMaybe`、`unfoldr` 等）、`NonEmpty`、`Vec`、`Char`、および `Read.readMaybe` を提供する（[ADR 0091](docs/adr/0091-haskell-base-stdlib-parity-for-emet.md)）。
  あわせて `Maybe.maybe`、`Either.either`、`Tuple.curry` と `uncurry`、`Functor.void` と `replace`、`Applicative.when` と `unless`、`Monad.filterM` 群、`Foldable.traverse_` 群、ならびに `Function.bracket` と `bracketEither` と `bracketExcept` と `withLinear` と `withLinearEither` は開放エフェクト行 `<|e>` を伝播し、無修飾 `Prelude` は 124 関数のまま維持する。
- **Rust 準拠のプロジェクト構成、可視性、およびモジュール解決**：`emet.toml` を起点に Rust に合わせたモジュール解決、相対取り込み（`import "<path>"`）、検証専用の空の取り込み（`import M ()`、`import "<path>" ()`）、重複および矛盾検査（`E03009`, `E03010`）、明示的非修飾取り込みの衝突診断（`E03011`, `E03012`）、閉包限定解決 `closure_only`、ならびに `pub` 可視性制御を行い、モジュール間の循環参照はコンパイル時エラーとする。
- **無拡張 Haskell 2010 モジュールと `peg-hs` コアパッケージ群の直接 `import`**：`emet.toml` で `lang = "haskell"` のパス依存を指定すると、`mimoid-hs`（`StrictHaskell2010`）経由で多相関数と ADT を原則型注釈なしで取り込める。
  GHC 言語拡張と C FFI はコンパイル時診断で拒否して `hs_init`（GHC RTS）を持ち込まず、Haskell の引数と結果を Haskell と同じ時点で評価し（[ADR 0142](docs/adr/0142-follow-haskell-evaluation-at-the-boundary.md)）、2 パス解決で Emet と Haskell の相互再帰を実現する（[ADR 0103](docs/adr/0103-import-haskell-modules-via-mimoid.md)）。
  Haskell の型は Emet の型と別の型であり（`hs::Prelude::Int` は `Int` ではない）、`std::Haskell` の関数で変換する（[ADR 0153](docs/adr/0153-keep-haskell-types-distinct.md)）。

  ```emet
  import std::Haskell
  import h::{area}   -- Haskell の area :: Int -> Int -> Int

  pub rectArea :: Int -> Int -> Int
  rectArea w h = Haskell.toInt (area (Haskell.fromInt w) (Haskell.fromInt h))
  ```

  文字列とリストのラッパーの例は、[仕様書](docs/specifications.md)に載せる。
  複数の `lang = "haskell"` 依存は `CombinedHaskellProgram` で単一のモジュール解決空間に統合され（モジュール名重複および `peg-clib`、`peg-hooks`、`peg-cli` は `E03006` で拒否）、無改造の `peg-runtime`、`peg-grammar`、`peg-codegen`、および `peg-lsp` 純粋部（`Interpret`、`Json`、`JsonParser`、`Rpc`）をネイティブと GHC RTS 非混入の `wasm32-wasip1` で実行できる（[ADR 0118](docs/adr/0118-peg-hs-core-packages-e2e-integration.md)、[ADR 0127](docs/adr/0127-mimoid-qualified-haskell-fn-symbols-sync.md)）。
  スタンドアロンの `wasm32-wasip1` プログラムは、入口から届くホスト効果が WASI で扱える範囲に収まるとき、Haskell の標準入出力、引数、環境変数、待ちを WASI で実行する。ファイルなどの効果に届くプログラムは、従来どおり `golem_host` を読み込む（[ADR 0175](docs/adr/0175-write-haskell-output-through-wasi.md)）。
  Wasm のサンク強制ループ反復化、`Force(LetThunk)` 簡約、飽和 `Prelude.seq` 直接降下、ならびに `Data.Text` と `Prelude.lengthFrom` の正格反復化により、`Peg.Codegen.generateFromSource` と `Peg.Codegen.Rust.generateRustFromSource` の双方ともスタック上限を引き上げずネイティブ既定 `8 MiB` スタックおよび `wasmtime` 既定スタックで動作する（[ADR 0128](docs/adr/0128-mimoid-deep-thunk-force-stack-sync.md)）。
- **決定的な一括診断（`tett23/golem` の設計原則）**：1 つの原因に 1 つのエラーコードを対応づけ、ワーカー数や実行環境によらない diagnostics の決定性を保証し、派生エラーで水増しすることなく一回の実行で独立した全エラーを報告する（もぐらの数がわからないもぐら叩きをさせない）。
- **正格評価と `lazy` による明示的遅延評価**：関数の引数を既定で左から右へ正格に評価し、引数なしの `where` 束縛に加え、遅延評価したい箇所には明示的に `lazy` キーワードを付けて初回参照時評価およびメモ化（循環検出付き）を行う。
  引数なしの `where` 束縛の名前を構築子のフィールドか引数に書くと、値を置く前に束縛を評価する（[ADR 0188](docs/adr/0188-evaluate-where-bindings-in-fields-and-arguments.md)）。
  `lazy` のサンクは `xs = 1 : lazy xs` の尾のように置いた場所でサンクのまま保つため、生産的なストリームを書ける。正格評価は最も外側の値で止まり、`lazy xs = 1 : xs` のように束縛に付けた `lazy` は束縛だけを遅らせて値を作れないままとし、値の型を持つトップレベルの 0 引数束縛は一つの実行で一度だけ評価する CAF とする（[ADR 0134](docs/adr/0134-keep-explicit-lazy-thunks.md)）。`k a (lazy b)` のパターンかトップレベルの型注釈の `lazy T` で `lazy` と宣言した引数は、関数を名前で呼ぶ呼び出しでは、どのバックエンドでも呼び出しの時点で評価しない（[ADR 0137](docs/adr/0137-defer-lazy-parameters-in-mcore.md)）。
  型検査（`emet check`、`build`、`test`、LSP）は、`x = x + 1`、`xs = 1 : xs`、`a = b; b = a` のように値を作る前に必ず自分を要求する 0 引数束縛を、循環の経路と、経路が構築子のフィールドを通るときは `lazy` のヒントを添えた `E02126` として拒む。条件、関数の本体、または `lazy` を通るために検査が証明できない循環は実行時の `E04102` とし、木構造評価器ではその文面に束縛の名前を含める。ネイティブの実行ファイルと wasm32-wasip1 のコマンドは、同じ診断を束縛のファイルと位置とともに標準エラー出力に書き、終了コード `70` で終わる（[ADR 0135](docs/adr/0135-diagnose-non-productive-cycles.md)）。
  直接評価器では、未使用の局所 `where` 定義だけで定義環境が残ることを防ぐ。
  戻り値として渡した局所関数は、後の呼び出しに必要な束縛を保持する。
- **Koka 風の代数的エフェクト**：`IO` モナドと `unsafePerformIO` を持たず、副作用を関数型の矢印上の明示的エフェクト行（`<|e>` や `<E1 | e>`）で表し、対応するハンドラが定義されていないエフェクトはコンパイル時エラーとする。
- **引数つきのエフェクト行の要素**：要素は、リテラル、リテラルのタプル、依存関数の引数のどれかを引数に一つ取れる（`<File "data/words.tsv">`、`<Http ("GET", "example.com", 443)>`、`(path :: String) -> <File path> String`）。引数なしの `File` は `File` と `File "s"` の両方の要求を満たし、`File "s"` は `File "s"` の要求だけを満たす。同じラベルの重複は `E04003` とする。`ExportInfo` と C ABI は、この要素を `File "a"` の形の文字列で渡す。
- **網羅的パターンマッチと末尾呼び出し保証**：パターンの網羅性を静的に検査し（`absurd` パターン `()`、`OrPatterns`、`with` 抽象を含む）、QTT 数量（`0` 消去、`1` 線形性、`ω`、高階 `%1 ->` 検査と線形クロージャ捕捉検査、[ADR 0087](docs/adr/0087-qtt-multiplicities-and-dependent-pattern-extensions.md)、[ADR 0092](docs/adr/0092-higher-order-qtt-function-multiplicities.md)）、どの経路でも同じ値になる行多相レコード `{ x :: Int | r }`（[ADR 0149](docs/adr/0149-lower-structural-records-to-mimoid.md)）と `DerivingVia` / `Generic`（[ADR 0086](docs/adr/0086-row-polymorphic-records-and-deriving-via.md)）、ならびに mimoid が下げる代数的エフェクト（[ADR 0161](docs/adr/0161-leave-effect-handlers-to-mimoid.md)）と Perceus 参照カウント再利用最適化（[ADR 0088](docs/adr/0088-evidence-passing-effects-and-perceus-reuse.md)）を備え、ループ構文の代わりに相互再帰を含む末尾呼び出し最適化を言語仕様として保証する。

[Typeclassopedia のモジュール](docs/adr/0044-typeclassopedia-hierarchy.md)は、選択やコモナドやアローの標準コンビネータを提供する。
コンビネータやラッパ型は、対応するモジュールを取り込んで使う。
たとえば `import std::Control::Arrow` で `arr`、`loopA`、`Kleisli` を使える。
`std::Arrow` のように短いモジュール名でも取り込める。

## CLI

`emet` コマンドは `emet.toml` によるプロジェクト設定と Rust のツールチェーンにならったサブコマンド構成を採り、次のサブコマンドを備えている（[CLI 仕様の提案](docs/research/cli-specification-proposal.md) を参照）。

- `emet build`：内蔵 `mimoid` バックエンド（`MCOR` v1/v2 経由で Wasm、Component、ネイティブ実行形式、オブジェクト、および静的および共有ライブラリを生成、`--concurrency single-thread|multi-thread` に対応）または任意の外部ドライバ（`--mimoid` / `--emetc`）を用いて `.emet` ソースおよび `--link-mcor` で指定した `.mcor` モジュール群をビルドする。
- `emet check`：`.emet` ソースまたは `emet.toml` プロジェクトが `mCore` および `mcore-ir` 降下までコンパイルできるかを、`mimoid` によるコード生成と成果物ファイルの書き出しなしで検査する（[ADR 0101](docs/adr/0101-add-check-subcommand.md)）。
  mcore-ir に下ろすときは、演算の型が決まらない未使用の非公開関数と、それを呼ぶ未使用の非公開関数を除く（[ADR 0177](docs/adr/0177-judge-comparison-cost-by-instructions.md)）。
- `emet test`：標準テスト、ゴールデンテスト（`--accept` / `--no-create`）、プロパティテスト（`SampleTree` 内部統合縮小、`Selective`、`Fun`、LIA 精製型および GADT 導出、`--falsify-replay`）、`StateMachine` 並列線形化検査、および `-- >>>` ドキュメントテストを、`IsTest` / `Ingredient` / `localOption` / 遅延 `WithResource` とバイナリ実行履歴最適化付きのマルチスレッド（`--timeout`、`emet test timings`）で実行する。プロジェクトの `import` は `emet check` と同じ規則で解決する（[ADR 0145](docs/adr/0145-resolve-project-modules-in-emet-test.md)、[ADR 0084](docs/adr/0084-tasty-falsify-dependent-pbt-and-test-framework.md)）。
- `emet repl`：対話的な評価セッションを起動する。
- `emet lint`：静的 lint 検査を実行する。
- `emet fmt`：ソースコードを損失なく整形する（`--check` に対応）。
- `emet lsp`：Language Server Protocol サーバーを起動する。
- `emet explain`：診断およびエラーコードの一覧や詳細解説を表示する。
- `emet help`：ルートおよびネストしたサブコマンド（例：`emet help test timings --ai`）の人間向けヘルプまたは `--ai` 構造化 JSON ヘルプを表示する（[ADR 0107](docs/adr/0107-cli-help-human-and-ai-json.md)）。

[実行できる見本](examples/tests)には、単体テスト、プロパティテスト、ドキュメントテストがある。
リポジトリのルートで `emet test examples/tests/Double.emet --seed 7 --no-history --format json` を実行すると、[単体テストの見本](examples/tests/Double.emet)を試せる。
失敗を確認するには、ファイルを一時ディレクトリにコピーして期待値を `4` から `5` に変え、コマンドにコピー先のパスを渡す。
コピー先の値を `4` に戻すと、両方のテストが成功する。

失敗やタイムアウトだけを個別に追うには、`emet test` に `--format ai` を渡す。
失敗とタイムアウトを一件一行で出力し、最後に集計を一行付ける。
失敗の詳細を読むには、シード値、並列度、テストの選択をそろえて `--format human` で再実行する。

また、`build`、`test`、`repl`、`lint`、`fmt`、および `lsp` の各サブコマンドは `--profile` および `--profile-json`（`stdout` へ混入させず `stderr` へのみ整形表または単一行 JSON を出力し、無効時はオーバーヘッドなし）を受け付ける。
これらの経路では、すべての言語意味論を維持したまま、`OnceLock` による型および降下固定テーブル共有とモジュール単位オーバーレイ、フォーマッタ無変更時の検証短絡、重複走査を省いたインプレース `mCore` 最適化、LSP の `semanticTokens/full` キャッシュ、LSP の文書の更新での変わっていない最上位の宣言の解析の使い回し、ならびに CEK 評価器の共有不変 `EvalExpr` IR、スライスカーソル継続、`cached_top_env`、`EvalWhereTemplate`、`Rc<str>` キー `SmallScope` フレーム、および `is_local` 静的スコープ判定で高速化している。

## 組み込みライブラリと C ABI

`emet` は外部クレート依存ゼロの `mimoid`（および既定 feature `haskell-import` 下の任意依存 `mimoid-hs`）のみをリンクして `rlib`、`staticlib`、および `cdylib`（`include/emet.h`）としてビルドでき、`emet::embed`（`MemorySourceProvider`、`EmbedEngine`、`LoadedProgram`、`LoadedProgram::compile`、`EmbedEngine::link_and_compile_mcore_binaries`、`EmbedCompileOptions::enable_profiling` と `CompiledProgramArtifact::profile`、`EvalConfig::enable_profiling` と `EvalStats::profile`、`Value::HostOpaque`、展開上限、`closure_only` 読み込み、ロード時 `allowed_effects` 検査の `E04010`、`TypeStruct` と `AnnotationInfo` を含む構造化 `ExportInfo`、パッケージの公開データ型を表す `DataTypeInfo`、および純粋 IDE クエリ）と CBOR ベースの C ABI（`emet_bytes_new`、`EmetHostFnCallback` 付きの `emet_engine_register_host_module_cbor`、`emet_engine_unregister_host_module`、`emet_engine_clear_host_modules`、`emet_program_exports_cbor`、`$data.module` 出力付きの `emet_call_cbor`、`emet_compile_cbor`、`annotations`、`exports`、`imports`、`explain`、および注釈付き `document_symbols` に対応した `emet_ide_query_cbor`、ならびに `emet_explain_cbor`）を提供する。
さらに外部の WASI クレートや `wasi-libc` に依存せず、`cargo build --target wasm32-wasip1 --lib --locked` で `wasm32-wasip1` 向け `staticlib`（`target/wasm32-wasip1/{debug,release}/libemet.a`）も構築でき、Windows ネイティブターゲット（`x86_64-pc-windows-gnu` の `libemet.a` および `x86_64-pc-windows-msvc` の `emet.lib`）向け `staticlib` ビルドにも対応しており、内蔵 `mimoid` との `CompileOptions::default()` 同期により `AbiManifest` は到達可能なコンストラクタのみ（未使用の組込や内部コンストラクタを除外）を保持する。

内蔵コンパイラバックエンドは mimoid の `fb775e01a6c0bed3d04fa6cf4c68834269005757` に固定している。更新および `--concurrency`（`ConcurrencyMode::MultiThread`）、複数モジュール並列パース、`mimoid-hs` 連携、Windows ネイティブ対応、`mcore-ir` の `ValType` タグ `6..=8` 対応、`PatternGuards`、`PatternSynonyms`、および `ViewPatterns` 対応、`System.Directory` および `System.IO.Error` の `BASE_LIBRARY` 追従、`peg-hs` 向け純粋標準ライブラリシンボル（`Data.Text`、`Data.Map.Strict`、`Data.Set`、`Data.Char`、`Data.List`、および純粋 `Data.ByteString`）の補完、スタンドアロンネイティブのホストディスパッチ、`Data.ByteString.{readFile,hGetSome,hPut}`、`is_lib: true` による `hs::System::Directory` 直接ロード、Unix ネイティブ実行形式出力時の実行権限付与（`0o755`）、`Prelude.scanl`/`scanl1`/`scanr`/`scanr1`、`OverloadedStrings` 文字列リテラルパターン、複数モジュール Haskell 診断の元エラー一致判定による失敗ファイル帰属と推移的インポート閉包によるインターフェース収集、4..15 要素タプルの `Eq`/`Ord`、ASCII 制御名エスケープ（`'\DEL'` 等）、`.cabal` 無名メイン `library` の `hs-source-dirs` 範囲制限、`Prelude.traverse`/`Foldable`/`Traversable`、`Functor ((,) a)`、`Data.Map` の `Functor`/`Foldable`/`Traversable`/`mapMaybe`/`(!)`、`Data.Text.map`、Mach-O の `__DATA`/`__DATA_CONST` 動的セグメントサイズ化（`16 KiB` ページ超過対応）、大規模モジュール向け `64 MiB` コンパイルワーカースタック確保、公開 Haskell トップレベル関数シンボルの常時モジュール修飾、深いサンク強制と文字列連結のスタック消費削減（Wasm `build_rt_force` の反復化、`Force(LetThunk)` 簡約、飽和 `Prelude.seq` 直接降下、および `Data.Text` と `Prelude.lengthFrom` の正格反復化）、ネイティブ `__mimoid_thunk_id` の子サンク返却前の参照カウント増加、ネイティブ `__mimoid_is_string` と `__mimoid_reset_heap` の複数アリーナ対応、mcore-ir の循環の出自と CAF セルによるネイティブと wasm32-wasip1 の実行ファイルの `E04102`（終了コード `70`）、コード生成が実装しない組み込みを `E09008` で拒むネイティブと wasm のビルド、ならびに照合の失敗、絶対値が `2^4096` 以上の整数、およびスカラー値でない Haskell の文字に終了コード `70` で止まる実行ファイルの経緯は [Emet ADR 0098](docs/adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md)、[ADR 0103](docs/adr/0103-import-haskell-modules-via-mimoid.md)、[ADR 0105](docs/adr/0105-windows-native-and-slash-import-paths.md)、[ADR 0108](docs/adr/0108-sync-mimoid-and-peg-hs-head.md)、[ADR 0113](docs/adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)、[ADR 0116](docs/adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](docs/adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0119](docs/adr/0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0120](docs/adr/0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)、[ADR 0121](docs/adr/0121-mimoid-scanl-overloaded-strings-patterns-and-hs-diag.md)、[ADR 0123](docs/adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0124](docs/adr/0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md)、[ADR 0126](docs/adr/0126-mimoid-macho-data-segment-and-stack-sync.md)、[ADR 0127](docs/adr/0127-mimoid-qualified-haskell-fn-symbols-sync.md)、[ADR 0128](docs/adr/0128-mimoid-deep-thunk-force-stack-sync.md)、[ADR 0131](docs/adr/0131-mimoid-multi-arena-is-string-sync.md)、[ADR 0133](docs/adr/0133-mimoid-thunk-yield-strictlen-sync.md)、[ADR 0134](docs/adr/0134-keep-explicit-lazy-thunks.md)、[ADR 0135](docs/adr/0135-diagnose-non-productive-cycles.md)、および [ADR 0136](docs/adr/0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md) を参照。

## 開発

[adr-guard](https://github.com/tett23/adr-guard) の v0.14.0 以降をインストールし、クローンごとに Git のフックを有効化する。
フックの設定はクローンごとに保存されるため、クローンした環境ごとに実行する。

```sh
cargo install --git https://github.com/tett23/adr-guard --tag v0.14.0
git config core.hooksPath .githooks
```

フックは手元で次の二つの規則を検査する。

- `.githooks/pre-commit` は `adr-guard` を使って、確定済みの ADR がステータス行とリンクを除いて書き換えられていないかと、ADR への参照にリンクが付いているかを確かめる。
- `.githooks/commit-msg` は、`README.md` を変えたコミットが同じコミット内で `README.ja.md` も更新しているかを確かめる。翻訳に影響しない変更では、コミットメッセージの最後の段落に `Translation-Unchanged: <理由>` を書く。

ネイティブ CI は、lint、単体テスト、二つの結合テストのグループ、二つの WASI 結合テストのグループ、および LSP の予算検査を並列に実行する。
WASI コア検査は単独の Rust テストバイナリで実行し、LSP の予算はリリースバイナリで検査する。
ネイティブ CI は静的 `musl`、`wasm32-wasip1` の `libemet.a`、および Windows（`x86_64-pc-windows-gnu` の `libemet.a` と `x86_64-pc-windows-msvc` の `emet.lib`）のビルドも検証する（[CI ワークフロー](.github/workflows/ci.yml)）。

Budget CI は、LSP の応答中央値 16 ms、PR CI の第 95 百分位 300 s、および `emet check` の最大常駐メモリー 1,000,000,000 バイトの予算に対して収集、計測、報告を行い、毎日実行する。手動起動した CI は全試験を動かし、失敗したジョブは Issue に報告する（[Budget CI ワークフロー](.github/workflows/budget-ci.yml)、[CI 失敗の報告ワークフロー](.github/workflows/ci-failure.yml)、[docs/budgets.md](docs/budgets.md)）。

一回限りの[Emet ADR 0177 比較ワークフロー](.github/workflows/adr0177-comparison.yml)は、macOS で命令数を計り、失敗または未判定を `ci-failure` Issue に記録する（[Emet ADR 0179](docs/adr/0179-report-comparison-instruction-benchmark-failures.md)）。

Docs ワークフローは文書と ADR を検査する。
Formal CI は文書限定でないプルリクエストと夜間実行で Lean 4 の証明と TLC のモデルを検査する。
定期ファジングは毎日 03:23 JST に隔離された `fuzz/` ワークスペースの全 14 ターゲットをビルドして実行する。
各ターゲットを 600 秒ずつ実行し、ビルドと実行の時間を別々のステップで記録する。
メンテナーは対象の ref を選んで手動でも実行できる（[Docs ワークフロー](.github/workflows/docs.yml)、[Formal ワークフロー](.github/workflows/formal.yml)、[定期ファジングワークフロー](.github/workflows/fuzz-scheduled.yml)）。

変更判定スクリプト（`scripts/ci/classify-changes.sh`）により、ルートの文書と標準の `docs/` 配下の文書だけを更新したときは Rust のビルドとテストを省略する。

全テストスイートは、[状態](#状態)の節のとおり `LIBPEGHS` か `PEG_HS` を設定して、次のコマンドで実行できる。

```sh
cargo test --locked --all-targets
```

CI の単体テスト、結合テスト、WASI の回帰テスト、LSP の予算検査のジョブと、Budget CI の計測のジョブは、`scripts/ci/peg-hs-env.sh` で固定した版の peg-hs を用意する。
このスクリプトは、キャッシュに peg-hs が無いときだけビルドする。

## ライセンス

[MIT](LICENSE)
