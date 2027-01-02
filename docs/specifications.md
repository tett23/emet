# emet 言語仕様書

この仕様書は、Rust で実装する Haskell ライクな純粋関数型プログラミング言語 `emet` の言語核、型およびエフェクト体系、標準ライブラリ、標準テストライブラリ、ならびに `emet` CLI（Command Line Interface、コマンドラインインターフェース）の規範仕様を定める。
初期の言語核、型およびエフェクト体系、標準ライブラリ、標準テストライブラリ、ならびに `emet` CLI の各基礎 ADR（`docs/adr/`）はすべて採択および実装済み（`Status: accepted`）であり、今後の拡張計画と未決事項は [docs/roadmap.md](roadmap.md) で管理する。
本仕様書と ADR の記述が食い違うときは ADR が正であり、どの節も対応する ADR から再構成できる粒度で記述する。

## 設計原則

`emet` の言語、処理系、およびツールチェーン全体の設計は、次の八つの原則に従う（[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)、[ADR 0005](adr/0005-diagnostic-principles-and-explain.md)）。

1. **字下げに依存しない構文**：オフサイドルールおよび文末セミコロンを持たず、括弧の入れ子と継続トークンに基づく改行判定のみで宣言とブロックを区切る。
2. **純粋第一級と Algebraic Effect への統一**：`IO` モナド、抜け道関数 `unsafePerformIO`、代入、可変変数、および言語例外を廃し、すべての作用を Koka 風のエフェクト行で静的に追跡する。
3. **正格評価を基本とした予測可能性と明示的 `lazy`**：関数引数を左から右へ正格に評価し、`where` 内の 0 引数束縛および明示的に `lazy` キーワードを付けた対象を呼び出し単位の遅延メモ化（循環検出付き）とする。
4. **厳密数値と末尾呼び出し保証**：`Nat`、`Int`、`Rat` は正確な数で、浮動小数点数（`Float`、`Double`）へ暗黙に変わらない任意精度階層（`Nat <: Int <: Rat`）と、相互再帰を含む末尾呼び出し最適化（TCO: Tail Call Optimization）を言語仕様として保証する。
5. **型クラス、高階カインド、GADTs、および依存精製型の最初から導入**：高階カインド（HKT: Higher-Kinded Types）、型クラス、および GADTs（Generalized Algebraic Data Types、一般化代数的データ型）に加え、依存型、精製型、および `assume` を言語の基礎として最初から組み込む。
6. **一つの原因に一つのエラーコード**：異なる原因の誤りを一つの診断コードにまとめず、利用者が診断コードから修正方法を一意に引けるよう原因ごとにコードを分ける。
7. **diagnostics の決定性**：同じ入力ソースと設定からは、ワーカースレッド数、実行順序、マシン、および実行環境によらず、常に同じコード、メッセージ、スパン、並び順で診断を出力する。
8. **もぐらの数がわからないもぐら叩きをさせない**：一回の実行で判定できる独立した誤り（回復可能な構文エラー、複数宣言および複数ファイル間の型、エフェクト、網羅性、lint、テスト失敗）は最初の誤りで停止せずすべて報告し、一つの根本原因から生じた派生エラーを重ねて件数を水増ししない。

## プロジェクト構成とモジュール解決

プロジェクト構成とモジュール解決は、Rust（Cargo）の規則にならって統一し、モジュール間の循環参照を静的エラーとして防ぐ（[ADR 0002](adr/0002-project-manifest-and-module-resolution.md)）。

- **プロジェクトマニフェスト（`emet.toml`）**：パッケージ名、バージョン、エントリポイント、ターゲット既定値、依存パッケージ、およびテスト設定をパッケージルートの `emet.toml` で管理する。
サブディレクトリから CLI を実行した場合でも、親階層を辿って最寄りの `emet.toml` を基準にパッケージツリーを一意に解決する。
`[package].entry` に絶対パス、親ディレクトリ参照 `..`、およびパッケージルート外を指すシンボリックリンクが指定された場合は解決段階で拒否し、TOML パーサには配列、インラインテーブル、およびドット区切りキーの再帰深度上限（`128`）を設ける（[ADR 0009](adr/0009-sandbox-path-containment-and-recursion-bounds.md)）。
  `emet.toml` の `entry` と `dependencies.<name>.path` および相対 `import` パスは全プラットフォームで `/` 区切りのみを受理し、`\` を含む指定は診断エラーで拒否する（[ADR 0105](adr/0105-windows-native-and-slash-import-paths.md)）。
  Windows の verbatim パス（`\\?\C:\...` および `\\?\UNC\...`）と `file:///C:/...` の LSP URI はプレフィックス除去と `/` 統一で相互変換する（[ADR 0105](adr/0105-windows-native-and-slash-import-paths.md)）。
- **1 ファイル 1 モジュール**：各 `.emet` ファイルが 1 つのモジュールを構成し、ソース先頭に `module` 宣言を書かない（[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)）。
- **可視性（Rust 準拠 `pub`）**：修飾のない宣言は既定でプライベート（現モジュールおよび子孫モジュール内から可視）とする。
可視範囲を広げる際は Rust に合わせて `pub`（全体公開）、`pub(package)`（パッケージ内公開）、`pub(super)`（親モジュール公開）、および `pub(in <path>)`（指定祖先モジュール配下公開）を用い、データ型やレコードのフィールド可視性も同じ規則に従う（[ADR 0002](adr/0002-project-manifest-and-module-resolution.md)）。
権限範囲を超えた越境アクセスは静的エラーとする。
- **循環参照の禁止**：モジュール間の参照有向グラフを構築し、自己参照または 2 モジュール以上にまたがる閉路を検出した場合は、コンパイル時エラーとして拒否する。
- **相対パス取り込みと空の取り込み（`import M ()` と `import "<path>" ()`）**：`import "<path>"` は呼び出し元ファイルの親ディレクトリを起点に相対パスを解決し、パッケージルート外越境とシンボリックリンク逸脱を `E03006` で拒否したうえで対象ファイルを依存循環検査（`E03001`）と型検査へ含める（[ADR 0009](adr/0009-sandbox-path-containment-and-recursion-bounds.md)、[ADR 0028](adr/0028-empty-import-syntax-and-semantics.md)）。
  末尾に空の括弧 `()`（間の空白と `--` 行コメントを許容）を付けた `import M ()` と `import "<path>" ()` は対象モジュールやファイルの存在、依存循環、および型診断を検査しつつ、公開定義、修飾別名、`std::` 記号、`HostModuleSpec`、および REPL 記号を一切導入せず他モジュールへも推移させない。
  括弧内に識別子や記号を記述する形式（`import M (a)`）、閉じ括弧欠落、ならびに `::{...}` または `::*` との併用は `E01009` で拒否する。
  同一ファイル内で同一対象を同じ形で 2 回以上取り込んだ場合は 2 行目以降に重複取り込み `E03009` を報告し、通常取り込みと空の取り込みを混在させた場合は対象ごとに後出形の先頭行へ矛盾取り込み `E03010` を報告する。
- **明示取り込み衝突、別モジュール親環境解決、および閉包検査（`closure_only`）**：非修飾名を持ち込む明示取り込み（`import M::*` および `import M::{...}`）について、異なる元モジュール間の同名前空間衝突を `E03011`、同一モジュール内のローカル宣言との衝突を `E03012` で診断し、暗黙 `Prelude`、修飾専用 `import M`、空の取り込み `import M ()`、およびレコードフィールド名は対象外とする（[ADR 0035](adr/0035-module-imports-exhaustiveness-and-load-time-effects.md)）。
  評価器の `Program::from_modules_and_host` は読み込んだ各モジュール自身の解決済み `ModuleImports` に基づき別モジュール内の関数、クラス既定実装、`instance` メソッド、およびクロージャの親環境を解決する。
  `EvalConfig::closure_only` が `true` の場合は依存パッケージ配下の `.emet` ファイルを全走査せず、エントリファイル起点の探索閉包へ到達するモジュールのみを読み込みおよび検査の対象とする。
- **安全な構文糖衣付き Haskell モジュールの直接 `import`（`lang = "haskell"`）**：`emet.toml` の `[dependencies]` で `lang = "haskell"` を指定したパス依存は、`default-features = false` の `mimoid-hs`（既定有効 feature `haskell-import`）と Emet 自身の CBOR CST パーサー（`peg_json::parse_grammar_cbor_bytes`）によって `StrictHaskell2010SafeSugar` 検証付きでコンパイルし、許可リスト外の GHC 言語拡張と外部 C FFI（`foreign import` および `foreign export`）および `hs_init`（GHC RTS）の混入を診断コード `E03006` で拒否しつつ取り込む（[ADR 0103](adr/0103-import-haskell-modules-via-mimoid.md)、[ADR 0111](adr/0111-haskell-import-safe-sugar-and-cabal-config.md)、[ADR 0115](adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md)、[ADR 0116](adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)）。
  許可リストに含める構文糖衣は `OverloadedStrings`、`LambdaCase`、`BangPatterns`、`ScopedTypeVariables`、`MultiWayIf`、`TupleSections`、`PatternSynonyms`、`ViewPatterns`、`MagicHash`、`UnboxedTuples`、`UnboxedSums`、`RankNTypes`、ならびに `NoImplicitPrelude` 等の無害な否定プラグマおよび `Haskell2010` とする。
  依存パスは空文字列、バックスラッシュ、`NUL` 文字、および絶対パスを拒否したうえで `..` を含む `/` 区切りの相対パスをプロジェクトルート基準で解決し（不正な `path` 値に対して `must specify path` の重複エラーを出さない）、依存パスがディレクトリならその直下と 1 階層上、単一の `.hs` ファイルならその親ディレクトリとさらに 1 階層上にある単一の `.cabal` ファイルから `default-extensions` と `default-language: GHC2021`（許可リストに含まれる `BangPatterns` と `TupleSections` のみ有効化）を読み取って検証と伝播を行う。
  同じ `.cabal` の字下げの無い欄 `name` と `version` も読み、依存の Haskell のモジュールは、cabal が作る `Paths_<名前>` モジュールを import できる（[ADR 0167](adr/0167-pass-cabal-package-versions-to-mimoid.md)）。
  `version` が 9 桁までの数を `.` でつないだ形でないときと、同じ名前のパッケージが二つの版を持つときは、`.cabal` のパスを示して `E03006` で拒む。
  `name` か `version` が無いか、`name` が ASCII の英数字の並び（どれにも英字がある）を `-` でつないだ形でなければ、`Paths_<名前>` は使えない。
  1 パス目で Emet 側の公開関数シグネチャを `HaskellExternalSymbol` として `mimoid-hs` へ注入し、2 パス目で得られた多相 `HaskellInterface` の関数および ADT を、Haskell の型のまま Emet の型環境へ登録する。型の扱いと評価は「Haskell の型と値」の節で定める。
  非ボックス化型およびアンリフテッド型（`Int#`、`State#`、`_UTuple*`、`_USum*` 等）、ランク 2 多相消去型 `GHC.Exts.Any`、エフェクトモナドおよび低レベル I/O 抽象型（`IO`、`ST`、`Handle`、`IORef`、`STRef`、`MutableArray`、`SmallMutableArray`、`Ptr`、`ForeignPtr`）、ならびに低レベル不透明型（`Data.Array.Byte.ByteArray` 等）を含む関数とデータ型と、型クラスの制約を持つ関数は、Emet 境界のラッパー生成と公開対象から除外し、同一バンドル内の Haskell モジュール間での参照を許容しつつ、Emet 側からの名前指定 `import` または修飾参照時のみ診断コード `E03006` で拒否する（[ADR 0115](adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md)）。
- **Haskell 標準ライブラリ名前空間 `hs::`**：`PackageOrigin::HsStd` により先頭セグメント `hs` を `mimoid_hs::program::BASE_LIBRARY` に対する最長一致で解決し、`emet.toml` への依存宣言なしに `hs::Data::List` や `hs::Data::Map::Strict` 等を取り込める（[ADR 0112](adr/0112-haskell-stdlib-namespace.md)）。
  `RESERVED_PACKAGE_NAMES` に `"hs"` を追加して `[package].name` および `[dependencies]` での `"hs"` 指定を拒否し、`BASE_LIBRARY` 由来モジュールには `__hs_std__<sanitized_module>__` プレフィックスを付与して `std::...` および外部依存と分離する。
  Haskell 側の型は正規 `qualified_name` へ写像し、`lang = "haskell"` 依存と同じ型として扱う。`std::...` 等の Emet の型とは別の型である。

### Haskell の型と値

この節は [ADR 0142](adr/0142-follow-haskell-evaluation-at-the-boundary.md)、[ADR 0151](adr/0151-check-unexported-haskell-constructors.md)、[ADR 0153](adr/0153-keep-haskell-types-distinct.md)、[ADR 0163](adr/0163-hide-symbolic-haskell-constructors.md) による。
Haskell のモジュールか Haskell の標準ライブラリが定義する型と、それを Haskell の型に適用した型を、Haskell の型と呼ぶ。
Haskell の型は Emet の型と別の型であり、値は暗黙に変換されない。

**型の名前**：Haskell の型は、その型を公開するモジュールの名前で修飾して書く。

| Haskell の型 | Emet での名前 |
| --- | --- |
| `Int`、`Word`、`Integer`、`Double`、`Float`、`Char`、`Bool`、`Ordering` | `hs::Prelude::Int` など |
| `Int8` から `Int64`、`Word8` から `Word64` | `hs::Data::Int::Int8`、`hs::Data::Word::Word8` など |
| `Natural` | `hs::Numeric::Natural::Natural` |
| `String`、`Maybe a`、`Either a b` | `hs::Prelude::String`、`hs::Prelude::Maybe a`、`hs::Prelude::Either a b` |
| `[a]` | `hs::Prelude::List a` |
| `()` | `hs::Prelude::Unit` |
| `(a, b)`、`(a, b, c)`、… | `hs::Prelude::Tuple2 a b`、`hs::Prelude::Tuple3 a b c`、… |
| `a -> b` | `hs::Prelude::Fn a b` |
| `Text`、`ByteString`、`Map k v` | `hs::Data::Text::Text`、`hs::Data::ByteString::ByteString`、`hs::Data::Map::Map k v` |
| 依存 `h` のモジュール `M` の型 `T` | `h::M::T` |

`hs::` の型の名前は、モジュールを import しなくても書ける。
無い名前は `E02102` で拒む。
Haskell の標準ライブラリの型の別名は展開し、再公開された型はどのモジュールの名前で書いても同じ型である。
依存 `h` のモジュールが宣言した型の別名は、mimoid が公開しないので `E02102` になる。元の型の名前を書く。
import した関数の一番外側の `->` だけは Emet の関数の矢印になり、引数やフィールドの中の関数の型は `Fn` になる。
診断と、言語サーバーが示す型も、この名前で書く。

**変換の関数**：標準ライブラリの `std::Haskell` が、Emet の型と Haskell の型を変換する。

| 関数 | 変換する型 |
| --- | --- |
| `fromInt`、`toInt` | `Int` と `hs::Prelude::Int` |
| `fromInteger`、`toInteger` | `Int` と `hs::Prelude::Integer`。大きさの限りが無く、値はいつも同じである |
| `fromDouble`、`toDouble` | `Double` と `hs::Prelude::Double`。値を変えない |
| `fromFloat`、`toFloat` | `Float` と `hs::Prelude::Float`。値を変えない |
| `fromChar`、`toChar` | `Char` と `hs::Prelude::Char` |
| `fromBool`、`toBool` | `Bool` と `hs::Prelude::Bool` |
| `fromOrdering`、`toOrdering` | `Int` と `hs::Prelude::Ordering`。`LT`、`EQ`、`GT` が `-1`、`0`、`1` になり、負の数、`0`、正の数が `LT`、`EQ`、`GT` になる |
| `fromUnit`、`toUnit` | `()` と `hs::Prelude::Unit` |
| `fromString`、`toString` | `String` と `hs::Prelude::String` |
| `fromText`、`toText` | `Text` と `hs::Data::Text::Text` |
| `fromByteString`、`toByteString` | `ByteString` と `hs::Data::ByteString::ByteString` |
| `fromList`、`toList` | `List a` と `hs::Prelude::List a` |
| `uncons` | `hs::Prelude::List a` から `Maybe (a, hs::Prelude::List a)` |
| `fromMaybe`、`toMaybe` | `Maybe a` と `hs::Prelude::Maybe a` |
| `fromEither`、`toEither` | `Either a b` と `hs::Prelude::Either a b` |
| `fromPair`、`toPair` | `(a, b)` と `hs::Prelude::Tuple2 a b` |
| `fromTriple`、`toTriple` | `(a, b, c)` と `hs::Prelude::Tuple3 a b c` |
| `fromFun`、`toFun` | `a -> b` と `hs::Prelude::Fn a b` |
| `fromFun2`、`toFun2` | `a -> b -> c` と `hs::Prelude::Fn a (hs::Prelude::Fn b c)` |

型変数を持つ関数は外側の形だけを変え、要素の型は変えない。
`to…` は引数を最も外側まで評価し、`toMaybe`、`toEither`、`toPair`、`toTriple`、`uncons` は中の値を評価しない。
`toList` はリストの終わりまでたどり、要素は評価しない。`toString`、`toText`、`toByteString` は全体を評価する。
`fromByteString` はバイト列を写さない。`toByteString` は、Haskell が切り出した値のときだけ、使う部分を写す（[ADR 0160](adr/0160-convert-haskell-bytestring-with-offset.md)）。
切り出した値は、Haskell の側では元のバイト列を全て残す。小さい部分だけを長く持つときは、`Data.ByteString` の `copy` を通すと避けられる。
`toChar` と `toString` は、Unicode のスカラー値でない数（負の数、`0x10FFFF` より大きい数、サロゲート）を評価すると、`mimoid: runtime error 13: character is not a Unicode scalar value` を標準エラー出力に書き、終了コード `70` で止まる。
`Word`、`Natural`、`Int8` などの固定幅の型には、変換の関数が無い。
これらの型を使う関数は、`Int` か `Integer` で受け渡しする関数を Haskell の側に書いて使う。
Haskell の `Rational` は `Ratio Integer` の別名で、正確な分数である。変換の関数が無いので、分子と分母を `Integer` で受け渡しする関数を Haskell の側に書く。

次は、Emet の型だけの関数にするラッパーの例である。

```haskell
module Area (area) where
area :: Int -> Int -> Int
area w h = w * h
```

```emet
import std::Haskell
import h::{area}

pub rectArea :: Int -> Int -> Int
rectArea w h = Haskell.toInt (area (Haskell.fromInt w) (Haskell.fromInt h))
```

リストでは、要素と外側を別に変換する。

```haskell
module SortInts (sortInts) where
import Data.List (sort)
sortInts :: [Int] -> [Int]
sortInts = sort
```

```emet
import std::Haskell
import std::List
import h::{sortInts}

pub sorted :: List Int -> List Int
sorted xs =
  List.map Haskell.toInt (Haskell.toList (sortInts (Haskell.fromList (List.map Haskell.fromInt xs))))
```

文字列は `fromString` と `toString` で変換する。

```haskell
module Shout (shout) where
import Data.Char (toUpper)
shout :: String -> String
shout s = map toUpper s ++ "!"
```

```emet
import std::Haskell
import h::{shout}

pub shoutText :: String -> String
shoutText s = Haskell.toString (shout (Haskell.fromString s))
```

**データ型**：コンストラクタを公開した Haskell のデータ型は、Emet がそのまま作り、照合できる。
両側で変換せずに使う型は、Haskell のモジュールにこの形で書く。
コンストラクタを公開しない型は、受け取り、保存し、Haskell の関数に渡すことだけができる。
`Bool` のコンストラクタは見せない。
存在型のコンストラクタと、`:+` のように Emet のコンストラクタの名前として読めないものも見せず、公開していないコンストラクタと同じに扱う。
リテラルとパターンのリテラルは Emet の型の値であり、Haskell の型は Emet の型クラスのインスタンスを持たない。

**網羅性の検査**：Haskell のデータ型を分ける `case`、関数の等式、ラムダ式は、公開したコンストラクタの全てを調べる。
同じ型を公開するモジュールが複数あれば、読み込んだ全てのモジュールの一覧を合わせ、宣言の順に並べる。
import したかどうかと、どのモジュールから import したかでは、判定は変わらない。
公開していないコンストラクタがある型と、Emet で使えるコンストラクタが一つも無い型（`Int` や `Bool`、コンストラクタを公開しない型、値の無い型）には、`_` か変数のパターンが要る。
無ければ、漏れを `_` と示す `E02103` に、次のどちらかの help を付ける。
公開していないコンストラクタの名前は、診断、補完、ホバーに出さない。

- コンストラクタの一部が使えるとき：``Haskell type `h::M::T` has constructors that Emet cannot match; add a `_` branch``
- 一つも使えないとき：``Haskell type `h::M::T` has no constructors that Emet can match; add a `_` branch``。`std::Haskell` に変換の関数がある型では、``convert with `Haskell.toBool` from `std::Haskell`, or add a `_` branch`` のように、その関数も示す。

**型変数**：Haskell の関数とコンストラクタの型変数には、Haskell の型だけが入る。
Emet の関数の型変数のうち Haskell の型構築子の引数に現れるものと、Emet のデータ型の引数のうちフィールドの型でその位置に現れるものも、Haskell の型を表す。
型クラスのメソッドの型変数は、クラスの宣言の型で判定する。
この位置に Emet の型か、Emet の型でありうる型変数が入ると `E03006` で拒む。

**Haskell から使う Emet の関数**：Haskell のモジュールが import する Emet の関数の型には、Haskell の型か型変数だけを書ける。ほかの型があれば、import の位置で `E03006` を出す。

**評価**：

- Haskell の関数の呼び出しを評価すると、結果を最も外側のコンストラクタまで評価し、フィールドは評価しない。
- 名前で呼び出す Haskell の関数の引数は、Haskell が使うときに評価する。エフェクトを起こしうる式は、呼び出しの前に評価する。
- Emet が Haskell のコンストラクタで作る値のフィールドも同じに扱い、正格と宣言されたフィールドだけを、値を作るときに評価する。
- Haskell から来た値を Emet の関数の引数か Emet のコンストラクタのフィールドに置くと、最も外側まで評価する。`lazy e` と直接書いた式は評価しない。
- Haskell が Emet の関数を呼ぶと、`lazy` と宣言していない引数を、本体の前に最も外側まで評価する。
- 引数の無い Haskell の一番上の値は、使ったときに一度だけ評価し、結果を覚える。例外で終わった値は、次に使うときに評価し直す（[ADR 0159](adr/0159-evaluate-imported-haskell-values-once.md)）。

一度だけ評価する値は、次の範囲で共有する。

- `lang = "haskell"` の依存は、全てが同じモジュールの値を共有する。
- `hs::` のモジュールは、モジュールごとに別の値を持つ。`hs::Data::Map` の値と、依存が使う `Data.Map` の値は、別に一度ずつ評価する。

自分自身の値に依る値を使うと、ネイティブと wasm32-wasip1 の実行ファイルは次の文面を標準エラー出力に書き、終了コード `70` で終わる。

| 循環する値 | 文面 |
| --- | --- |
| Emet の束縛 | `error[E04102]: cyclic evaluation detected: …` と、ソースの位置 |
| Haskell の束縛（モジュール `Caf` の `x`） | `mimoid: Caf.x depends on its own value` |

**診断**：型を取り違えた `E02101` と、被演算子に Haskell の型がある算術の `E02101` と `E02114` は、使う変換の関数を help に示す。表に無い組では、Haskell の側にラッパーを書くことを示す。

## 字句、レイアウト、および構文規則

ソースコードの解析入力として、`tett23/peg-hs` rc8（`tett23/peg-hs ADR 0107` および `tett23/peg-hs ADR 0108`）が `peg-hs parse --format cbor` で出力する CBOR 形式の `{ cst, ast, errors }`、および既存の rc7 互換 `--format json` 出力を使用する（[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)、[ADR 0018](adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md)）。
CBOR 復号器（`src/cbor.rs`）は外部クレートに依存しない純粋 Rust 実装とし、RFC 8949 第 4.1 節（Preferred Serialization）に適合する主の型 `0`（`u64`）、`1`（`i64` 範囲の負の整数）、`3`（有効な UTF-8 テキスト文字列）、`4`（定長配列）、`5`（メンバ順を保持する UTF-8 文字列鍵の定長写像）、および単純値 `0xf4`（`false`）、`0xf5`（`true`）、`0xf6`（`null`）のみを受理する。
非最短の整数または長さ符号化、不定長（`info == 31`）、バイト列（主の型 `2`）、タグ（主の型 `6`）、浮動小数点数（`0xf9`、`0xfa`、`0xfb`）、単純値 `20..=22` 以外の単純値と予約 `info`（`28..=30`）、非文字列の写像鍵、不正 UTF-8、途中切れ EOF、先頭データ項目後の余剰バイト、ネスト深度上限 `DEFAULT_MAX_CBOR_DEPTH = 256` の超過（peg-hs の構文解析の結果を除く。この節の後の、深さを制限しない復号器の段落を参照）、および `peg-hs` スキーマ違反はパニックせず診断コード `E01014` で拒否する（[ADR 0018](adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md)）。
外部 `peg-hs` CLI との連携（`PegHsConfig`、`resolve_peg_hs_bin`、`run_peg_hs_parse_cbor`）は `--peg-hs`、環境変数 `PEG_HS`、および `PATH` の順に実行ファイルを解決し、`peg-hs parse --format cbor`（必要時 `--interpret`、`--entry`、`--ghc-arg` を付与）を起動する。
標準出力を固定容量のバッファを通して逐次復号し、標準エラーを並行して読み取る。
CBOR データ項目を一つ復号した後に EOF と子プロセスの終了状態を確認する（[ADR 0056](adr/0056-read-peg-cbor-as-stream.md)）。
解析結果は、`tett23/peg-hs ADR 0108` に従う開始規則配下の末尾 `ERROR` 子ノードを含む部分エラー CST と `ast: null` についても構造を損なわず `extract_doctests_from_cst` と診断報告へ接続する（[ADR 0018](adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md)）。

さらに `tett23/peg-hs` rc10 の `libpeghs` C ABI（`peghs_grammar_load`、`peghs_grammar_free`、`peghs_parse`、`peghs_free`、`peghs_version`）によるインプロセス解析として、`src/peg_json.rs` に外部クレート非依存の `LibPegHs` と `LoadedPegGrammar`（`Send + Sync` および RAII 解放）、`PegHsConfig::libpeghs_path`、および `--libpeghs` フラグを備える（[ADR 0026](adr/0026-peg-hs-rc10-libpeghs-integration.md)）。
既定の Unix 非 `musl` ビルドおよび Windows ビルドでは実行時に `libpeghs`（`dlopen` または `LoadLibraryW`）を動的ロードし、Unix で任意 feature `peghs` 有効時（`musl` と `wasm32` は `build.rs` で拒否）は `PEGHS_LIB_DIR`（`PEGHS_STATIC=1` 時は静的リンク）へ直接リンクする一方、`musl` と `wasm32` の既定ビルドでは `LibPegHs::open` が `E01014` を返し既存の外部 CLI 経路と静的リンク契約を維持する（[ADR 0105](adr/0105-windows-native-and-slash-import-paths.md)）。
`run_peg_hs_parse_cbor` は `--libpeghs` 明示時にインプロセス実行のみを行い、`peg_hs_path` 明示時は外部 CLI を呼び出し、両方未指定時は `LibPegHs::open(None)`（`feature = "peghs"` の直接リンク、次いで `LIBPEGHS`、`PEGHS_LIB_DIR`、実行ファイル隣と `shared/`、`$HOME/.local/lib`、macOS の `/opt/homebrew/lib`、`/usr/local/lib`、標準検索）を試みて環境変数明示設定の失敗はフォールバックせず `E01014` とし、未設定かつ未発見時のみ外部 CLI へフォールバックする。
インプロセス読み込み時は文法内の `%import` を `/` 区切りの相対パス（先頭 `/`、`.`、`..`、およびシンボリックリンク経由を禁止し各要素が `[A-Za-z0-9_.-]+` かつ末尾 `.hpeg`）に限定してルート文法ディレクトリ配下から収集し、`peghs_grammar_load` と `peghs_parse` の全終了コード（`0`、`1`、`2`、`-1`、`-2`）と非 UTF-8 位置エラーを `E01014` として処理する。
外部 PEG 解析を使う場合は、`scripts/setup-peg-hs.sh <PREFIX>` で peg-hs の `b4d51798e4fbe344ccf54e8e5231fa6a3d793d49` から CLI と libpeghs をビルドできる。スクリプトは未使用の配置先に `bin/peg-hs`、ヘッダーと静的・共有ライブラリ、および `REVISION` を置く。配置先は `emet::peg_json` の `PegHsConfig` か既存の環境変数で選ぶ（[Emet ADR 0062](adr/0062-sync-peg-hs-and-mimoid-head.md)、[ADR 0096](adr/0096-sync-peg-hs-head-and-highlight-generation.md)、[ADR 0100](adr/0100-sync-peg-hs-3ed752b.md)、[ADR 0104](adr/0104-sync-peg-hs-15f8709.md)、[ADR 0106](adr/0106-sync-peg-hs-7b924e0.md)、[ADR 0108](adr/0108-sync-mimoid-and-peg-hs-head.md)、[ADR 0125](adr/0125-sync-peg-hs-758ba17.md)、[ADR 0176](adr/0176-sync-peg-hs-b4d5179.md)）。

`.emet` のソースは、実行ファイルに埋め込んだ文法 `grammar/Emet.hpeg` で peg-hs が解析し、`cst_to_module`（`src/cst.rs`）がその構文木を `Module` と診断に変える（[ADR 0063](adr/0063-parse-sources-with-peg-hs.md)）。
コマンド、埋め込みライブラリ、C ABI、標準ライブラリの読み込み、整形器、および LSP は、どれも同じ解析の手段（`src/parser_backend.rs`）で解析する。
型検査は、標準ライブラリが公開する関数の型シグネチャを、重複を除いて `_std<i> :: <シグネチャ>` の行につないだ一つのソースにし、一度にまとめて解析する。
まとめた解析が診断を返すか、どれかのシグネチャが結果にないときは、シグネチャを一つずつ解析する（[ADR 0138](adr/0138-parse-stdlib-signatures-in-one-pass.md)）。
ソースから `Module` への変換は、自由関数 `parse_module` と、標準ライブラリの読み込みが使う `try_parse_module`（`src/cst.rs`）が受け持つ。
手書きの字句解析器と構文解析器は持たない。
解析の手段はプロセスに一つの設定であり、解析の呼び出しごとに、次の順で最初に使えるものを選ぶ。

1. ホストが C ABI の `emet_set_parser_callback` で登録した解析のコールバック。コールバックは UTF-8 のソースを受け取り、`emet_grammar_source` が返す文法で解析した `{ cst, ast, errors }` の CBOR を返す。`emet_clear_parser_callback` で登録を外す。
2. libpeghs。`run_peg_hs_parse_cbor` の段落に書いた `LibPegHs::open(None)` の順で探し、埋め込んだ文法をプロセスに一度だけ読む。読み込みの成否はプロセスで一度だけ判定する。`LIBPEGHS` か `PEGHS_LIB_DIR` で明示した libpeghs の読み込みに失敗したときは、外部 CLI へ進まずに `E01014` を返す（[ADR 0026](adr/0026-peg-hs-rc10-libpeghs-integration.md) I3）。どちらも設定せず libpeghs が見つからないときだけ、次の手段へ進む。`musl` と `wasm32` では libpeghs を使えないので、二つの環境変数を読まずに次の手段へ進む。`peghs_parse` は AST を作らない形式 `PEGHS_CBOR_CST`（3）で呼ぶ。-1 が返ったとき（この形式を持たない古い libpeghs）は、同じ入力を `PEGHS_CBOR` で呼び直し、以後その文法では `PEGHS_CBOR` を使う（[Emet ADR 0072](adr/0072-reuse-parses-of-top-level-declarations-in-the-language-server.md)）。
3. 外部の `peg-hs parse --interpret --format cbor`。実行ファイルは環境変数 `PEG_HS`、次いで `PATH` から探す。埋め込んだ文法は、一時ディレクトリの `emet-grammar/Emet-<ハッシュ>.hpeg` に、一時名で書いてから `rename` で置く。同じ文法を使う並行のプロセスは、このファイルを共有する。

コールバックで解析したソースの `Module` は、コールバックの登録ごとに、ソースの文字列をキーにした表に残す（[ADR 0180](adr/0180-share-parsed-modules-between-entry-points.md)）。
同じ登録の間に同じソースから `Module` を得るときは、ファイル名やエンジンが違っても、コールバックを呼ばずに表の `Module` を使う。
表に残すのは、解析と `Module` への変換で診断が一つも出なかったソースだけである。
表のソースの長さの合計は 2 MiB（2,097,152 バイト）までとし、超えたら最後に使ったのが古いものから捨てる。
一つで 2 MiB を超えるソースは残さない。
コールバックを登録し直すか外すと、表も捨てる。
libpeghs と外部 CLI で解析したソースの `Module` は残さない。
表は構文木と字句を持たないので、それらを使う整形と LSP の問い合わせは、`Module` が表にあるソースでもコールバックを呼ぶことがある。

使える手段が無いときは、解析は `E01014` の診断を返し、パニックしない。
このとき `parsed_stdlib_modules` も `E01014` を含む診断を返して何も保持せず、後からコールバックを登録すれば次の呼び出しで解析をやり直す。
静的リンクの `musl` のビルドは、libpeghs のインプロセス読み込みを行わず、ホストが登録したコールバックまたは外部 CLI で解析する。
Windows ターゲットは `libpeghs.dll`（`LoadLibraryW`）が配置されていればインプロセスで読み込み、未配置時は `peg-hs.exe` へフォールバックする（[ADR 0105](adr/0105-windows-native-and-slash-import-paths.md)）。
`wasm32-wasip1` では子プロセスを起動できず libpeghs も使えないので、ホストがコールバックを登録したときだけ解析できる。
整形器と LSP の字句は、構文木のトークンから得る。
構文木は `%trivia` の規則で空白、改行、およびコメントのトークンを持ち、トークンのテキストをつなぐとソースに戻る。
回復で読み飛ばした範囲（`TEXT`）と、拒否する字句（`Pragma`、`BadDot`、`BadByte`、`BadStr`）のトークンは、空白とタブで切った断片を種類のない字句とし、改行は改行の字句として残す。
Emet のテストを動かすとき、またはソースを読むコマンドを使うときは、`scripts/setup-peg-hs.sh <PREFIX>` で peg-hs を用意し、`LIBPEGHS` に `<PREFIX>/lib/shared/libpeghs.so`（macOS では `libpeghs.dylib`）を、または `PEG_HS` に `<PREFIX>/bin/peg-hs` を設定する。
CI の単体テスト、結合テスト、WASI の回帰テスト、LSP の予算検査、`musl` のテスト、および Budget CI の計測のジョブと、定期ファジングの各ターゲットのジョブは、`scripts/ci/peg-hs-env.sh` で peg-hs を用意する。
このスクリプトは、キャッシュに固定した版が無いときだけ peg-hs をビルドする。
`musl` のジョブは libpeghs を使えないので、引数 `cli` で `PEG_HS` だけを渡す。
ほかのジョブは、引数 `all` で `PEG_HS` と `LIBPEGHS` を渡す（[Emet ADR 0070](adr/0070-fit-peg-hs-into-ci-and-fuzzing.md)）。

エディタ用のシンタックスハイライト定義は、`grammar/Emet.hpeg` の `%highlight` 注釈から `scripts/gen-highlight.sh` で生成し、`editors/textmate/emet.tmLanguage.json` と `editors/tree-sitter-emet/` に置く（[ADR 0096](adr/0096-sync-peg-hs-head-and-highlight-generation.md)）。
生成するときは `PEG_HS` に `peg-hs` 実行ファイルのパスを指定して `sh scripts/gen-highlight.sh` を実行し、TextMate 文法ファイルならびに tree-sitter の `grammar.js`、`src/scanner.c`、`queries/highlights.scm`、`queries/injections.scm`、および `tree-sitter.json` を出力する。
`tree-sitter generate` による `src/parser.c` の生成物と `src/lsp.rs` の LSP `semantic_tokens` 実装は、この生成処理の対象に含めない。

peg-hs の構文解析の結果（`{ cst, ast, errors }`）の CBOR は、深さを制限しない復号器 `parse_unbounded_cbor` と `parse_unbounded_cbor_reader`（`src/cbor.rs`）で復号する（[ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)）。
この復号器は、読みかけの配列と写像をヒープ上のスタックに積み、再帰を使わない。
受理する形と `E01014` で拒否する形は、深さの上限が無いことを除いて `parse_cbor` と同じである。
`decode_peg_cbor`、`decode_peg_payload`、`decode_peg_auto`、外部 CLI の逐次復号、libpeghs、およびホストの解析コールバックの経路がこの復号器を使う。
復号した構文木の `CstNode` への変換、`cst_to_module` による変換、構文木を使う整形、および構文木の破棄も明示的なスタックでたどるので、解析のために大きなスタックを持つスレッドを作らない。
`decode_peg_cbor` は、まず、peg-hs が構文エラーの無い結果を書くときの決まった形（キーの順、`null` の `ast`、空の `errors`、最短の整数と長さ）だけを受け付ける復号器（`src/cst_cbor.rs`）で、`CstNode` の木を直接読む。
この復号器も再帰を使わない。
形が一つでも違えば、上の復号器で読み直し、同じ結果と診断を返す（[ADR 0180](adr/0180-share-parsed-modules-between-entry-points.md)）。
深さの上限 `256` の復号器は、C ABI の要求など、peg-hs の構文解析の結果を除く CBOR の復号に使う。

手書きの構文解析器を消す前（[ADR 0063](adr/0063-parse-sources-with-peg-hs.md) の最初の段）に、手書きの構文解析器の結果を記録として `tests/fixtures/adr0063/records` に残した。
今の解析の結果は、ソースに構文の誤りがあるかで記録との一致の範囲が変わる。
ここで誤りのあるソースは、記録に一つ以上の診断があるソースであり、誤りのないソースは記録に診断が無いソースである。
誤りのないソースでは、解析は記録と同じ `Module`、診断、および整形の結果を返す。
誤りのあるソースでは、解析は手書きの構文解析器と回復の細部を合わせない（[ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)）。
解析は一つ以上の診断を出し、診断のコードの集合は記録と等しく、最初の診断を記録の最初の診断より後に置かない。
2 つ目以降の診断の個数と位置、および回復の後の `Module` と整形の結果は、記録と異なることがある。
ただし、手書きの構文解析器が診断を出さずに入力を捨てたソース（`broken syntax ((((` だけのソースなど）では、解析は `E01009` を出す。

構文エラーからの回復は、誤りを最上位の宣言ごとに閉じ込め、どのソースでも構文木の根を `Module` にする（[ADR 0074](adr/0074-keep-syntax-recovery-from-failing-the-whole-module.md)）。
構文エラーのある最上位の宣言は、括弧の外の次の改行か入力の終わりまで読み飛ばし、後ろの宣言から解析を続ける（[ADR 0063](adr/0063-parse-sources-with-peg-hs.md)）。
読み飛ばす範囲の括弧は、対応する閉じ括弧か入力の終わりで閉じるほか、別の種類の閉じ括弧の前でも閉じ、その閉じ括弧を外側に残す。
外側に残った `)` と `]` は、読み飛ばしの続きとして読む。
最上位に残った `}` は、その `}` の位置から始まる `E01009`（`syntax error`）の診断を一つ出して読む。
`import std::List}` のように宣言の後ろに `}` が残っても、その宣言と後ろの宣言は誤りを含まない宣言として構文木に残る。
ただし、閉じていない開き括弧は入力の終わりまで読むので、後ろの宣言は誤りのある宣言に含まれる。
構文エラーの無いソースの構文木と構文エラーは、この二つの回復を足す前の文法の結果と等しい。

### 文字コード、コメント、識別子、および予約語

- **文字コードと改行**：ソースファイルは BOM なしの UTF-8 とし、改行コードは LF のみを受理する。
先頭 BOM、不正な UTF-8 バイト列、および CR を含む改行は読み込み段階で構文前のエラーとする。
- **コメント**：`--` から行末までの単一行コメントのみを持ち、ブロックコメントは持たない。
- **プラグマの禁止**：言語拡張の切り替え、最適化指示、または検査挙動の変更を行うコンパイラプラグマ構文（`{-# ... #-}`、`#pragma` 等）を持たず、コメントおよびリテラルの外に現れた場合は字句解析段階で断片トークンを生成せずに単一の診断コード `E01015` で拒否する（[ADR 0050](adr/0050-disallow-compiler-pragmas.md)）。
  `{-#` に対しては同じファイル内の終端 `#-}`（存在しない場合は現在行の改行 `\n` の直前）までを、`#pragma` に続いて識別子継続文字以外の境界が来る場合は現在行の改行 `\n` の直前までを 1 件の `E01015` として消費し、後続宣言の解析を独立に継続する。
  なお、単語 `pragma` 自体の識別子利用、宣言注釈 `@pragma`、単独の `#`（`E01009`）、ならびにホスト環境向けのメタデータには言語意味論へ干渉しない宣言注釈 `@ident` および `@ident(...)`（[ADR 0033](adr/0033-declaration-annotations-and-structured-ide-queries.md)）のみを用いる。
- **識別子**：ASCII 英字、数字、および `_` からなり、識別子内に `-` は書けない。
小文字または `_` で始まる識別子は値、関数、型変数、およびエフェクト行変数を表し、大文字で始まる識別子は型、データコンストラクタ、およびエフェクト名を表す。
一文字の `_` はパターンのワイルドカードとする。
- **予約語**：
  - 構文キーワード：`pub`, `data`, `type`, `import`, `where`, `case`, `of`, `otherwise`, `class`, `instance`, `deriving`, `default`, `effect`, `perform`, `handle`, `with`, `resume`, `assume`, `in`（`assume ... in` 構文の一部）, `lazy`（明示的遅延評価の指定）, `forall`（型の全称量化、[ADR 0076](adr/0076-add-rank-n-types-and-type-operators.md)）。
なお、`handle ... with` の `return` 節と `Monad` の衝突回避規則は型クラス細部仕様で確定する。
  - 非採用の予約語（診断対象）：`as`, `if`, `then`, `else`, `for`, `while`, `let`（および `assume ... in` 以外の文脈における単独の `in`）。
誤って記述された場合は専用診断として報告する。
  - `tett23/golem` 固有型（`Inline`、`Block`、`Layout`、`Drawing`、`Pdf`、`File`、`Setting`、`Inlines`、`Blocks`、`Varargs`、`Host`）および公開修飾語（`inline`、`block`、`filter`、`book`、`fn`）は汎用言語核で予約または禁止せず、一般定義および `HostModuleSpec`（[ADR 0024](adr/0024-embeddable-library-api-vfs-and-golem-c-abi.md)）からの注入を許容し、旧診断コード `E01013` は廃止コードとして欠番保持する（[ADR 0031](adr/0031-complete-stdlib-and-unreserve-golem-types.md)）。

### リテラルと演算子

- **数リテラル**：数字列（`[0-9]+`）は `Nat`、小数点 `.` または小文字指数 `e` を含む数値は任意精度有理数 `Rat` として解析する。
  リテラルの値は、65536 語（`2^4194304` 未満、約 126 万桁）までとする（[ADR 0158](adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md)）。`Rat` では、約分した後の分子と分母のそれぞれに、この限りを当てる。
  超えるリテラルは、注釈と型の位置のものも含めて、`emet check` を含む全ての経路で `E09001` になる。桁数と指数から先に調べ、値は作らない。文面には、リテラルの桁を書かない。
`Float` か `Double` が期待される場所では、どちらの形もその型の値になる（「浮動小数点数」の節）。
`1.`、`.5`、大文字 `1E3`、および負の数リテラル自体は認めず、負数は単項 `-` または負数パターンとして扱う。
- **文字と文字列**：文字列は `"`、文字は `'` で囲み、直接の改行は認めない。
エスケープは `\"`、`\'`、`\\`、`\n`、`\t`、および `\u{16進数}` のみに限定し、閉じ引用符欠落やサロゲートおよび `U+10FFFF` 超過は構文エラーとする。
- **単位値と記号**：単位型 `Unit` の値とパターンとして `()` を持ち、`Symbol` リテラル（`:name`、`: "文字列"`）を持つ。
- **演算子順位と結合性**：1 関数適用（左結合）、2 `**`（右結合）、3 単項 `-`（前置）、4 `*` および `/` および `%`（左結合）、5 `+` および `-`（左結合）、6 `++` および `:`（右結合）、7 `==`、`/=`、`<`、`<=`、`>`、`>=`（非結合、`1 < x < 3` の連鎖はエラー）、8 `&&`（右結合、短絡評価）、9 `||`（右結合、短絡評価）、10 `? :`（偽の枝で右結合、真の枝で括弧なし `:` と `?` を禁止）。
- **冪**：`**` の結果は、底の値の作られ方でなく、型検査が決めた底の型で決まる（[ADR 0186](adr/0186-use-the-static-type-of-the-base-of-a-power.md)）。
  底の型が `Rat` なら有理数で計算し、`x ** (0 - n)` は `1 / x ** n` になる。底が `0` で指数が負なら `E04103` で止まる。底の型が型変数なら、呼び出しで決まった型を使う。
  底の型が `Nat` か `Int` で指数が負なら、式に求められる型が `Rat` でも `E02101` で止まり、底を `Rat` で書く help を付ける。`2 ** (0 - 2)` は止まり、`2.0 ** (0 - 2)` は `1/4` になる。

### 改行区切り（レイアウト非依存）

トークン種別と括弧の入れ子によって、改行を項目の区切り `SepNl` と空白 `Nl` に分類する（[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)）。
構文パーサには再帰深度上限（`256`）を設け、深いネスト入力に対してスタックオーバーフローを起こさず診断エラーを返す（[ADR 0009](adr/0009-sandbox-path-containment-and-recursion-bounds.md)）。
`grammar/Emet.hpeg` で解析する経路（[ADR 0063](adr/0063-parse-sources-with-peg-hs.md)）では、この上限を構文木の CBOR の段数でなく構文の入れ子の段数で数える（[ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)）。
構文の入れ子の段数は、[ADR 0063](adr/0063-parse-sources-with-peg-hs.md) の基準の版の手書きの構文解析器が `with_depth` か `enter_depth` で一段を数えた構文に入るたびに一段増える。
その構文は、式では括弧、タプル、リストの各要素、`? :` の二つの枝、`||`、`&&`、`++`、`:` の右の被演算子、単項 `-` の被演算子、`**` の右辺、`lazy` の後の項、`case`、`perform`、`handle` の全体、ラムダの全体（[ADR 0079](adr/0079-lambda-expressions.md)）、および `assume` の条件と本体である。
型では括弧とタプルの各要素、`->` と `=>` の右辺、効果行の後の型（型別名の本体を含む）、依存関数型の引数と結果、精緻型の基底型と述語、型の `-` と `lazy` の後の型、および効果引数の括弧内の型である。
パターンでは括弧、タプル、リストの各要素、`:` の尾、`lazy` の後のパターン、およびレコードパターンの `=` の後のパターンである。
そのほかは、種の括弧の内側と `->` の右辺、注釈値のリストとタプルの各要素、および関数等式の各 `where` ブロックである。
257 段目に入るときは、その構文の最初のトークンの位置に、メッセージ `syntax nesting depth exceeds maximum of 256` の `E01009` を一度だけ出す。

- 最上位の宣言、`where { ... }` 内の束縛、および `case ... of { ... }` 内の選択肢は `SepNl` で区切る。
- `( )`、`[ ]`、`{ }`、および型文脈の `< >` の内部の改行は常に空白 `Nl` として読む。
- 二項演算子、`=`、`->`、`=>`、`::`、`,`、`?`、`:` の直後の改行、ならびに `|`、`-` を除く二項演算子、`?`、`:`、`where`、`->`、`=>` の直前の改行は `Nl` とする。
- 二項演算子 `-` は直前の改行を読まず、行頭の `-` は負数または新しい項目として扱う。

### 最上位宣言、局所束縛、および網羅性

- **最上位宣言**：取り込み（`import`、構文 AST 上で `ImportItems` により `Module`、`All`、`Named`、および `Empty` を区別）、代数的データ型（`data`、レコード構文、および GADTs を含む）、型別名（`type`）、型クラス（`class`）、インスタンス（`instance`）、エフェクト（`effect`）、最上位型シグネチャ（必須、欠落はエラー）、および等式の八種類からなる。
- **宣言注釈（`@ident` と `@ident(...)`）**：任意の最上位宣言（`TypeSig`、`FunEq`、`Data`、`TypeAlias`、`Class`、`Instance`、`Effect`、`Import`、および `Default`）の直前に 0 個以上の宣言注釈 `@ident` または `@ident(<arg>, ...)` を縦に積んで前置できる（[ADR 0033](adr/0033-declaration-annotations-and-structured-ide-queries.md)）。
  注釈名には `@` の直後に空白なしで続く小文字識別子 `TokKind::Lower` のみを受理し、`@123`、`@Upper`、`@data`、空白挟み `@ f`、括弧欠落、後続宣言欠落、および式や型式の内部への `@` 配置は `E01009` で拒否する。
  引数は位置引数 `<val>` または `key = <val>`（`key` は小文字識別子または文字列リテラル）で記述し、`AnnotationValue`（識別子、整数、単項負数、有理数、文字列、文字、真偽値 `True` と `False`、シンボル、ユニット `()`、リスト `[...]`、およびタプル `(...)`）として解析する。
  型検査器および評価器は注釈の名前や引数を解釈せず、同一関数の `TypeSig` と `FunEq` 群の双方に注釈がある場合は `TypeSig` 側の後ろへ `FunEq` 側の注釈を出現順に結合してメタデータへ渡し、`fmt` は `@` と識別子と `(` の間に空白を入れず各注釈を宣言直前の独立行としてロスレスかつ冪等に整形する。
- **`where` 局所束縛**：関数の最後の等式の末尾にのみ `where { ... }` を配置でき、同じ関数の全等式から可視である一方、等式引数のパターン変数は `where` スコープから不可視とする。
0 引数束縛のうち全等式で未参照のものは情報診断の対象とする。
- **分岐と網羅性**：`if` を持たず、引数パターンマッチ、ガード、`case ... of { }`、および三項演算子 `c ? t : f` を用いる。
パターン網羅性と到達不能分岐は Maranget のベクトル有用性アルゴリズムで検査し、ガード列の末尾は後続無条件等式がない限り `otherwise` を必須とする。
or パターンは、入れ子の深さによらず、枝ごとに等式を分けて書いたときと同じに判定する。
名前の無いレコードのパターンは、書いたフィールドも調べ、書いていないフィールドと `| rest` は何にでも合うとみなす。
漏れの例は Emet のパターンとして読め、名前の無いレコードでは、何にでも合うフィールドを省く（[ADR 0150](adr/0150-check-or-and-record-pattern-exhaustiveness.md)）。
`where` 節の局所関数定義もトップレベル関数と同様に名前別に等式および型シグネチャをグループ化して網羅性と到達不能分岐を検査する（[ADR 0099](adr/0099-where-equation-exhaustiveness-and-read-int.md)）。
取り込んだ外部モジュールの `data` 型およびホストモジュール由来のデータ構成子定義も `PatternCheckContext` 経由で網羅性検査へ登録し、全網羅 `case` に対する誤診を防ぐ（[ADR 0035](adr/0035-module-imports-exhaustiveness-and-load-time-effects.md)）。

**選ばれない枝**：関数の等式、`case` の選択肢、ガードのうち、前の枝がすべての場合を受けるか、型から値がありえないために決して選ばれないものは、`E07100` の誤りである（[ADR 0187](adr/0187-reject-unreachable-branches-and-repeated-pattern-variables.md)）。
別の型の構築子を書いた等式や選択肢も、これに当たる。
`emet check`、`build`、`test`、`lint`、REPL、LSP、ホストの読み込みのどれでも同じ誤りになる。
診断は一つの枝に一つだけ出し、型からありえない枝では、その型を示す。
ガードの条件の値は調べないので、`| True` の後のガードは選ばれない枝としない。
値の無い型の引数では、変数と `_` だけの等式と選択肢を誤りにしない。`absurd x = case x of {}` のように、関数を定義するのに要るからである。

**変数の二度書き**：一つの組のパターンに同じ変数を二度書くと、二つめより後の変数ごとに `E02104` の誤りになる（[ADR 0187](adr/0187-reject-unreachable-branches-and-repeated-pattern-variables.md)）。
一つの組は、一つの等式のすべての引数、`case` の一つの選択肢、一つのラムダのすべての引数、`handle` の一つの節のすべての引数である。
`_` は何度書いてもよく、`_x` は変数として扱う。or パターンの枝どうしは別の組なので、`A x | B x` は正しい。

### ラムダ

ラムダ `\p1 … pn -> e`（`n ≥ 1`）は、名前の無い 1 本の等式の関数を作る式である（[ADR 0079](adr/0079-lambda-expressions.md)）。
`p1 … pn` は引数のパターンで、等式の引数と同じ形（`PatAtom`）を取り、`e` は本体である。
本体はできるだけ右へ伸びるので、`\x -> x + 1 == 2` の `== 2` は本体に入る。
引数の無い `\ -> e` は `E01009` である。

ラムダは式の一番外側（文法の `Expr` と `Expr_N`）にだけ置ける。
そのため、等式とガードの右辺、`case` の枝、ハンドラの節の右辺、`case`、`handle`、`assume` の対象、括弧、リストの要素、レコードのフィールドの値、および三項演算子の偽の枝には、括弧なしで書ける。
一方、関数の引数、演算子の項、および三項演算子の真の枝に置くときは括弧で囲む。
たとえば `map (\x -> x + 1) xs` と書き、括弧の無い `map \x -> x xs` は `E01009` である。

ラムダの本体からは、ラムダを書いた場所で見える変数がすべて見える。
これには、等式の引数のパターン変数、`case` の枝の変数、`where` の束縛、ハンドラの節の変数、および外側のラムダの引数が入る。
引数の変数は、同じ名前の外側の変数を隠す。
ただし、`where` の束縛から等式の引数が見えない規則は変わらないので、`where` の右辺のラムダも等式の引数を捕捉できない。

ラムダの式の評価は関数の値を作るだけで本体を評価せず、その作用は `<>` である。
関数の値を呼ぶと、引数を左から右へ正格に評価してパターンと照合し、本体を評価する。`lazy` を付けた引数のパターンは、等式の引数と同じく遅延評価する。
引数が二つ以上のラムダは、等式と同じくすべての引数がそろってから照合し、それまでは部分適用できる。
本体の末尾の呼び出しは、等式の本体と同じく末尾呼び出しの最適化を受ける。
網羅しない引数のパターン（`\(Just x) -> x` など）は `E02103`、使わない引数の変数は `E07102` の警告である。

型検査では、推論の向きのラムダの型を `?a1 -> … -> ?an -> <ε> τ` とする。
ここで `τ` と `ε` は本体の型と作用で、内側の `n - 1` 個の矢印の作用は `<>` である。
検査の向きでは、期待する型から矢印を `n` 個はがして各引数のパターンを対応する引数の型と照合し、本体を最後の矢印の結果の型と作用に対して検査する。
はがす途中の推論変数は新しい推論変数どうしの矢印に解き、矢印でも推論変数でもない型は型の不一致として診断する。
関数の適用で最後でない引数に置いたラムダは、ほかの引数の後に検査するので、`map (\x -> x + 1) xs` の `x` は `xs` の要素の型を受け取る。
期待する型が `forall` の型のときと、引数の型が `forall` の型のときは、[ADR 0076](adr/0076-add-rank-n-types-and-type-operators.md) の検査の向きの規則（ABS-check）に従う（「ランク N の全称型と型演算子」の節）。
推論の向きのラムダの引数は、単相の型だけを受け取る。
シグネチャの無い `where` の束縛 `g = \x -> x` は引数の無い束縛なので汎化しない。`g` を多相に使うときは、シグネチャを書くか `g x = x` と書く。

直接評価器は、ラムダを、評価した場所の環境を持つ関数の値にする。
mCore への降下は、ラムダを `__lambda_<囲む関数の名前>_<番号>` の関数に持ち上げ、捕捉した変数（型クラスの辞書を含む）をその先頭の引数にして、値を `Closure` で表す（[ADR 0017](adr/0017-full-language-mcore-ir-lowering-and-package-build.md)）。
mSSA VM は、関数の引数の数と異なる数の引数をクロージャに渡す呼び出しを、部分適用と、結果への残りの引数の適用として実行する。
整形器はラムダを `\x y -> e` の形に整え、言語サーバーはラムダの引数を変数として扱い、ホバー、定義への移動、およびインレイヒントで型と定義を示す。
[ADR 0048](adr/0048-check-inductive-contracts.md) の帰納的契約の検査は、ラムダを含む関数を対象から外す。

## 型システム

`emet` の型システムは、最上位シグネチャ必須と局所 Hindley-Milner 型推論を土台に、高階カインド（HKT）、型クラス、GADTs、ならびに依存型、精製型、および `assume` を最初から統合する（[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)、[ADR 0003](adr/0003-type-system-hkt-dependent-refinements.md)）。

- **数値階層と基本型**：任意精度数値階層 `Nat <: Int <: Rat`（`List`、`Maybe`、タプル等の共変位置を含む暗黙拡大）と、`Bool`、`Unit`、`Char`、`String`（`List Char` と別型）、`Symbol`、`List a`、`Maybe a`、2 要素以上タプル、および階層に入らない浮動小数点数の `Float` と `Double` を基本型とする。
- **部分の型**：`case`、`with`、ガード、三項演算子の枝、型注釈の無いローカル関数の等式の結果、リストの要素、`++` の両辺は、一つの型にそろえる。数の型は広いほうにそろえ、そろえられない組は、その位置の `E02101` とする。GADT のパターンが枝の中で等しくする型は、同じ型とみなす。
- **高階カインド（HKT）**：値型カインド `*`、型構築子カインド `* -> *`、および依存型用値種別（`Int -> * -> *` 等）を静的に検査し、`Functor f`、`Applicative f`、`Monad m`、`Foldable t`、`Traversable t` などの高階型多相を表現する。
- **型クラスと導出**：`class`（スーパークラス制約およびメソッド型内のエフェクト行を含む）、`instance`（重複および非整合検出）、制約矢印 `=>`、`deriving`（`Eq`, `Ord`, `Show` 等）、および算術制約曖昧性解決の `default`（既定 `Rat`）を提供する。
標準環境には 34 の標準型クラスを登録する。
基礎となる 19 の標準型クラス（`Eq`, `Ord`, `Show`, `Read`, `Enum`, `Bounded`, `Num`, `Real`, `Integral`, `Fractional`, `RealFrac`, `Semigroup`, `Monoid`, `Functor`, `Applicative`, `Monad`, `MonadFail`, `Foldable`, `Traversable`）の定義、多相メソッド、標準インスタンス、および固定幅数値型（`Int8`, `Int16`, `Int32`, `Int64`, `Word`, `Word8`, `Word16`, `Word32`, `Word64`, `Ratio`）を `OnceLock<BaseTypeEnv>` として一度だけ構築し、モジュールごとの追加および上書きだけをローカルオーバーレイへ保持する（[ADR 0031](adr/0031-complete-stdlib-and-unreserve-golem-types.md)、[ADR 0040](adr/0040-frontend-formatter-eval-and-lsp-optimizations.md)）。
- **GADTs、依存型、精製型、および `assume`**：コンストラクタごとに明示的な結果型を定義できる GADTs（パターンマッチ時の局所型等式精製と型不整合による到達不能判定を含む）、値パラメータ `(n :: Int)`、インデックス付きデータ型（`Vec (n :: Int) a` 等）、依存関数型、および精製型（`{k :: Int | k > 0}`）を最初から言語核に組み込む。
型検査の停止性を保つため型レベル演算と述語検証は線形整数算術（`+`, `-`, `*` および比較）等の決定可能フラグメントを主軸とし、型システムが直接証明できない不変条件を明示する構文として `assume p in e`（`p :: Bool` 必須）を提供する。
- **ランク N の全称型と型演算子**：型の内側に `forall` を書いて多相な関数を引数やフィールドに取り、引数のそろわない型シノニムを型演算子として高階の型の引数に渡せる（[ADR 0076](adr/0076-add-rank-n-types-and-type-operators.md)）。下の「ランク N の全称型と型演算子」の節に詳細を書く。
- **行のカインドと行の引数**：エフェクト行にカインド `Row` を与え、`data Task e a = Task (Unit -> <|e> a)` のように行をパラメータに取る型を書け、型の適用の引数に括弧で囲んだ行 `(<E1, E2 | e>)` を渡せる（[ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md)）。下の「行のカインドと行の引数」の節に詳細を書く。
- **カインド多相**：カインドの注釈に小文字のカインド変数（`data Proxy (t :: k) = Proxy`）を書け、宣言の強連結成分の推論で決まらないカインドの変数を `*` に倒さず宣言の先頭で一般化する（[ADR 0078](adr/0078-prenex-kind-polymorphism.md)）。下の「カインド多相」の節に詳細を書く。

### ランク N の全称型と型演算子

型の内側の全称型は、`forall a (b :: κ). T` と書く（[ADR 0076](adr/0076-add-rank-n-types-and-type-operators.md)）。
束縛変数は一つ以上で、無いときは構文エラーであり、カインドの注釈は `data` のパラメータと同じ形である。
`forall` を置けるのは、シグネチャ全体、関数の矢印の引数と戻り値、構築子のフィールド、および `forall` の本体である。
型の適用の引数とタプル型の要素に置くと `E02121` になる。
束縛変数がエフェクト行の末尾（`<|e>`、`<E | e>`）に現れるときは、カインドが `Row` の行の変数であり、同じ変数を型の位置にも使うと `E02110` になる（[ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md)）。
`forall (e :: Row).` のように、行のカインドを注釈にも書ける。
シグネチャの先頭の `forall` は、`forall` の無いシグネチャの自由な型の変数と同じく、シグネチャの先頭での量化として扱う。
内側の `forall` に型クラスの制約を付けると `E02119` になり、制約はシグネチャの先頭にだけ書ける。

型検査は、シグネチャを手がかりにした双方向の検査である。
期待する型が `forall` の型のときは、束縛変数を新しいスコーレムに置き換え、式を本体に対して検査する。
推論した型や変数の型が `forall` の型のときは、束縛変数を新しい推論変数に置き換える。
推論変数は `forall` を含まない型にだけ解く（可述的）。
型の比較は単純な包摂であり、関数の矢印の内側の `forall` まで具体化する深い包摂と η 展開はしないので、`Int -> (forall a. a -> a)` の値を `forall a. Int -> a -> a` の位置に置くと `E02116` になる。
二つの `forall` の型は、束縛変数の数とカインド（行の変数のカインドは `Row`）がそろい、両方の束縛変数を同じスコーレムに置き換えた本体が等しいときに等しい。
スコーレムが具体の型や別のスコーレムと単一化されるとき（多相性が足りない）と、スコーレムを作った時点より外側で作った推論変数の解に入るとき（スコーレムの漏れ）は `E02116` であり、行のスコーレムにも同じ規則を当てる。
GADT のパターン照合が作るスコーレムには、この二つの規則を当てない。

ランク 2 以上の型を持つ変数は、注釈から型を受け取る。
等式の引数は最上位シグネチャの対応する引数の型を、パターン照合の変数は構築子のフィールドの型を受け取る。
検査の向きのラムダは、期待する型が `forall` の型なら先にスコーレム化してから矢印をはがし、変数の引数には、はがした引数の型を `forall` の型のまま与える。
変数でも `_` でもない引数のパターンには、その型を具体化してから照合する。
推論の向きのラムダの引数とシグネチャの無い局所束縛は、単相の型だけを受け取るので、本体で引数を多相に使う `w = \g -> (g 1, g True)` は型の不一致になる。
スコーレム化して検査する式と、`forall` を含むシグネチャを持つ引数の無い `where` の束縛は、評価の作用が `<>` でなければならず、そうでなければ `E02122` になる。
関数、ラムダ、および部分適用は、評価しても作用を起こさない。

型シノニムは名前の付いた型演算子である。
引数がそろった型シノニムは展開し、多すぎる引数は展開した結果に適用する。
引数の足りない型シノニムは、そのまま型として高階の型の引数に渡せる。
型シノニムのパラメータのカインドは本体から推論し、`type App (f :: * -> *) a = f a` のように注釈も書ける。
自分自身を直接または間接に参照する型シノニムは `E02120` であり、インスタンスの頭に引数のそろわない型シノニムを置くと `E02118` になる。
二つの型は、型シノニムの展開と型レベルの関数の適用（β）と η 簡約で正規化し、α 同値のときに等しい。

推論変数 `?f` を、`?f` より内側で作った互いに異なる `forall` のスコーレム `a1 … an` に適用した `?f a1 … an ~ σ` は、`?f` を `\a1 … an. σ` の η 簡約形に解く（Miller パターン）。
そのため、`(forall a. a -> f a) -> f Int` に `b -> (b, b)` を渡すと `f` は `\a. (a, a)` になり、`Just` を渡すと `f` は `Maybe` になる。
そのほかの型の適用は、今までどおり頭と最後の引数に分けて解く。
`forall` のスコーレムを含み、どちらの規則でも解けない型の適用の制約は、検査の終わりにもう一度解き、解けなければ `E02117` になる。
型レベルの関数は型検査器の中だけの表現であり、診断では `\a. T` と表示する。
型レベルの関数のパラメータはカインドを持ち、行のスコーレムについて抽象したパラメータのカインドは `Row` である（[ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md)）。

`data`、`type`、および `class` の宣言のカインドは、宣言の参照関係の強連結成分ごとに推論し、成分の中で決まらないカインドの変数を宣言の先頭で一般化する（[ADR 0078](adr/0078-prenex-kind-polymorphism.md)）。
`class` の宣言は、同じモジュールのスーパークラスの後に検査し、パラメータのカインドをメソッドとスーパークラスの制約から推論する。
そのため、宣言のカインドは宣言の順に依らない。
修飾付きの型名 `m::T` のカインドは、`T` を定義したモジュールでのカインドである。
`forall` と型演算子は型検査の後に消え、直接評価器、mCore、mSSA の降下は変わらない。

[ADR 0044](adr/0044-typeclassopedia-hierarchy.md) は、標準環境に `Alternative`、`MonadPlus`、`MonadFix`、`Contravariant`、`Bifunctor`、`Profunctor`、`Comonad`、`Semigroupoid`、`Category`、`Arrow`、`ArrowZero`、`ArrowPlus`、`ArrowChoice`、`ArrowApply`、`ArrowLoop` を追加する。
二要素タプルを内部コンストラクタ `__Tuple2`、純粋関数を `__Fun` として、高階型引数を取る標準インスタンスを解決する。
具体的な効果を持つ関数を `__Fun` のインスタンスが必要な引数に渡す式は、型検査で効果不一致になる。

`Contravariant.contramap` と `Profunctor.dimap`、`lmap`、`rmap` は、後で呼ぶ純粋なコールバックを受け取る（[ADR 0052](adr/0052-pure-typeclass-adapter-callbacks.md)）。
`Bifunctor` の `bimap`、`first`、`second` と `Comonad.extend` は、適用中にコールバックを呼び、その効果行をメソッドの効果行に含める。
`Comonad.extract (Comonad.duplicate x)` は `x` と同じ型を返す。

標準型クラスの制約を持つ多相関数では、型検査が呼び出し元ごとに選んだ標準インスタンスを、直接評価器と mSSA の両方が使う（[ADR 0054](adr/0054-pass-standard-class-evidence.md)）。
対象のクラスは、降下でインスタンスを選ぶ `Read`、`Show`、`Semigroup`、`Monoid`、`Ord`、`Alternative`、`Applicative`、`Functor`、`MonadPlus`、`Arrow`、`ArrowApply`、`ArrowZero`、`Category` である。
型検査は、対象のクラスのメソッド参照ごとに、具象インスタンスと、制約付き関数の型変数を含むクラス引数を分けて記録する。
型検査は、制約付き関数の参照ごとに、その関数の型変数を具体化した型も記録する。
`Kleisli m` の `Category`、`Arrow`、`ArrowApply`、`ArrowZero` のインスタンスでは、`m` を具体化した型から `Monad` のインスタンスも定める。
mCore の降下は、制約付き関数を、具体化した型の組ごとに一度だけ複製して降下し、複製の本体のメソッド参照に具象インスタンスを使う。
制約が標準型クラスだけの関数では、具体化した型に型変数が残る参照は、複製を作らずに従来の経路で降下する。
直接評価器は、具体化した型を関数の呼び出し環境に置き、本体の `Alternative`、`MonadPlus`、`Arrow`、`ArrowApply`、`ArrowZero`、`Category` のメソッド参照を、実行時にその型から選ぶ。
直接評価器は、ほかのメソッド参照を従来どおり実行時の値から選ぶ。
部分適用した値と本体で作った関数値は呼び出し環境を保持するため、作った時点の型でメソッドを選ぶ。

利用者が宣言した型クラスのメソッドは、全ての経路で、型検査が決めたクラスの引数の型から選ぶ（[ADR 0155](adr/0155-select-class-instances-by-type.md)）。
型検査は、メソッドの参照ごとに、クラスの全ての引数の型を記録する。
そのため、`Size (Box Int)` と `Size (Box Bool)` や、`Conv Int Int` と `Conv Int Bool` は、別のインスタンスとして選ばれる。
クラスとデータ型は宣言したモジュールで区別し、別々のモジュールの同じ名前の宣言を取り違えない。
文脈を持つインスタンス（`Size a => Size (Box a)`）のメソッドには、頭の型変数に入った型のうち、文脈に現れるものを渡す。
直接評価器は、その型をメソッドの呼び出し環境に置く。
mCore の降下は、文脈を持つインスタンスのメソッドと既定のメソッドを、渡す型の組ごとに複製する。
文脈の無いメソッドは一つの関数にし、使われないメソッドの複製は作らない。

型変数が残る参照では、残った型変数がインスタンスか文脈の選択に要るときだけ、決まらないとする。
mSSA VM、ネイティブ、wasm は、決まらない参照を `E09008` で拒む。
直接評価器は、決まらない参照と、型の記録が無いドキュメントテストの式では、値の型の名前でインスタンスを選び、当てはまるものが二つ以上あれば `E02114` で止まる。

利用者が書いた標準のクラスのインスタンスも、`Eq` と `Ord` を含めて、同じ決まりで選ぶ（[ADR 0156](adr/0156-use-standard-class-instances-everywhere.md)）。
`Eq` と `Ord` は、比較の節の決まりに従う。
ほかの標準のクラスのメソッドは、次の順で選ぶ。

1. 利用者のインスタンスが当てはまり、メソッドを書いていれば、その本体を使う。
2. 当てはまるインスタンスがメソッドを書いていなければ、標準ライブラリの既定の本体を使う。既定の本体があるのは、`mconcat`、`mapConst`、`succ`、`pred`、`foldMap`、`foldl'` である。
3. 既定の本体も無ければ、参照を `E02114` で拒む。インスタンスの宣言は拒まない。
4. 利用者のインスタンスが当てはまらなければ、組み込みのインスタンスを使う。手書きのメソッドに達しない型では、組み込みの処理で実行する。`append (Just (T 1)) (Just (T 2))` のように中の要素が手書きのインスタンスを使う型と、ネイティブと wasm に組み込みの処理が無い型では、標準ライブラリが持つ Emet の本体を使う。

3 の参照が制約を持つ関数の中にあるときは、直接評価器では実行時、ほかの経路ではビルドの誤りになり、診断は型を決めた呼び出しの位置も示す。
`replace` や `join` のように、標準ライブラリに Emet の本体がある制約付きの関数は、手書きのインスタンスを使う型では、その本体を使う。
インスタンスのメソッドの本体では、`Traversable` の `traverse` の `Applicative f` のような、メソッド自身の制約も使える。

`deriving (Functor, Foldable, Traversable)` は、最後の型引数について、フィールドの型に沿ってインスタンスの本体を作る。
型引数を含まないフィールドは、そのまま残すか、飛ばす。
型引数そのもの、型構築子の最後の引数、タプルの要素は、左から順に中へ進む。
関数の結果にある型引数は、`Functor` だけが扱う。
関数の引数にある型引数のように、本体を作れないフィールドがあれば、`deriving` の位置に `E02115` を出し、理由とフィールドの番号を示す。

`show` は、構築子の名前とフィールドを空白で区切って並べ、フィールドを持つ構築子の値、`Bytes`、`ByteString` のフィールドを括弧で囲む。
括弧は値の形で決めるので、`show` を手で書いた型の値も、フィールドを持つ構築子の値なら `Just (T!)` のように囲む。
リストは `[1, 2]`、タプルは `(1, True)`、`Array` は `Array (1, 3) 3`、文字と文字列は引用符で囲み、印字できない文字を `\u{7f}` のように示す。
`Map`、`Set`、`Seq`、`IntMap`、`IntSet`、`DenseArray` は、型の名前と要素の数だけを示し、要素のインスタンスを使わない。
`deriving (Show)` は、構築子ごとにこの文字列を作り、インスタンスの無いフィールドがあれば、`deriving` の位置に `E02114` を出す。

`deriving ... via T` は、`T` のインスタンスのメソッドを呼び、メソッドの型に沿って `newtype` の構築子を付け外しする。
`T` が `Generically` なら、フィールドごとのインスタンスを順に使う。このとき、構築子が一つでない型は、`deriving` の位置に `E02115` を出す。
同じモジュールに書いた `T` のインスタンスは、まだ使えず、`E02114` になる。

`Map`、`Set`、`Seq`、`IntMap`、`Array`、`DenseArray` の要素の `foldMap` と `traverse`（`Set` は `foldMap` だけ）、`Kleisli m` の矢、`Effect.runWriter`、`Effect.execWriter`、`Effect.listen`、および `Array`、`Mut`、`ST` の `Ix` の制約を持つ関数も、手書きのインスタンスを使う。
このうち `Kleisli m` の矢は全ての経路で動き、ほかは直接評価器だけが動かす。
`Num.subtract` と `Integral.lcm` は算術の演算子で計算するので、手書きの `Num` を持つ型では使えない。直接評価器は実行時、ほかの経路はビルドのときに `E02114` で拒む。
`Integral.gcd` と `Integral.lcm` は `toInteger` を使うので、ネイティブと wasm では `E09008` になる。

ネイティブと wasm は、手書きのインスタンスが要る組み込みと、実装の無い組み込みを、ビルドのときに `E09008` で拒み、`` `show` for `Map Int Int` `` のように、メソッドの名前と型を参照の位置に示す。
mSSA VM は、呼び出しを `E02102` にする。

型を大きくしながら自分を呼ぶ関数やメソッドは、複製が終わらないので、mSSA VM、ネイティブ、wasm では、複製の代わりに、制約ごとの辞書を引数で受け取る（[ADR 0154](adr/0154-pass-dictionaries-for-growing-types.md)）。
`f :: Eq a => Int -> a -> Bool` が `f (n - 1) [x]` のように自分を呼ぶとき、`a` を増える型変数と呼ぶ。
互いに呼び合う関数の間で型が大きくなるときも、同じである。
辞書は、上位のクラスの辞書と、メソッドのクロージャを持つ値である。
増える型変数だけを辞書で渡し、同じ関数のほかの型変数は、具体的な型のまま複製する。
`Ord` の辞書は、`>` と `>=` の関数と、等しい二つの値から `max` と `min` が後の値を返すかも持つ。
型が決まらない演算を持ち、入口から使われず公開もされていない関数は、mcore-ir に出さない。除いた関数を直接または間接に呼ぶ非公開の未使用関数も出さない（[ADR 0177](adr/0177-judge-comparison-cost-by-instructions.md)）。
NaN を含む浮動小数点数では `compare` が `1` を返し、`>` は `False` になるので、これらは `compare` から決まらない（[ADR 0146](adr/0146-add-float-and-double-types.md)）。
標準のクラスの辞書のメソッドは、組み込みが手書きのインスタンスに届くときと、組み込みの無いターゲットがあるときに、標準ライブラリか `deriving` の本体を使う（[ADR 0156](adr/0156-use-standard-class-instances-everywhere.md)）。
`Show` の辞書は、フィールドの値を括弧で囲む関数も持つ。

型変数の値の算術、符号の反転、数のリテラル、数のパターン、および型変数の値からの `realToFrac` は、辞書では計算しない。
増える型変数の値にこれらを使う関数は、使われるときに、``cannot compile `+` on type variable `a` `` の形の `E09008` で拒む。
診断は、演算の位置と、型が大きくなる呼び出しの位置を示す。

型が大きくなるかが、実行する型の選ぶインスタンスで決まるときは、増える型変数とせず、複製を続ける。
一つの関数の複製が 256 種類を超えるか、この閉路の上の型の入れ子が 1024 段を超えれば、辞書を渡す形に切り替える。
ただし、型変数の値の算術や数のリテラルなど、上で辞書では計算しないとした演算、辞書に入るがネイティブと wasm に実装の無い組み込み、型の名前で実装を選ぶ組み込み（`Effect.runWriter` など）に、呼び出しをたどって届く関数は切り替えない。
切り替えない複製も終わらせるため、複製に渡す型の入れ子は 1024 段まで、一つのプログラムの複製は 65,536 個までとし、超えれば `E09008` で拒む。
この診断は、型が大きくなりうる呼び出しの位置を、4 つまで示す。

直接評価器は複製を作らないので、これらのプログラムを動かし、上限も無い。

利用者が宣言した型クラスの既定のメソッドの本体は、使われるかによらず、メソッドの型を署名として検査する。
利用者が定義した型クラスの制約を持つ関数は、従来どおり辞書引数と単相化で降下する。

### 行のカインドと行の引数

カインドには、`*`、値種別、矢印のほかに、エフェクト行のカインド `Row` がある（[ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md)）。
カインドの注釈の `Row` は行のカインドであり、値種別にはならないので、`Row` という名前の型を値種別に使うことはできない。
行のカインドを持てるのは、`data` のパラメータ、`type` のパラメータ、および `forall` の束縛変数である。
`class` と `effect` のパラメータに `Row` を含むカインドを注釈すると `E02110` になる。

これらの変数をエフェクト行の末尾に使うと、注釈が無くても、そのカインドは `Row` になる。
そのため、`data Task e a = Task (Unit -> <|e> a)` の `Task` のカインドは `Row -> * -> *` であり、`type Eff e a = Unit -> <|e> a` の `e` のカインドも `Row` である。
同じ変数を型の位置とエフェクト行の末尾の両方に使うと、`data Bad e = Bad e (Unit -> <|e> Int)` のように `E02110` になる。
シグネチャで暗黙に量化する変数は、今までどおり型の変数と行の変数を別に扱うので、`f :: e -> Unit -> <|e> Int` は通る。

型の適用の引数には、括弧で囲んだ行 `(<E1, E2 | e>)` を渡せ、空の行は `(<>)` と書く。
カインドが `Row` の変数は、`Task e Int` のように括弧と山括弧を付けずに渡してもよい。
`(<Ask> Int)` のように `>` の後に `)` が続かない括弧は、今までどおり作用の注釈を付けた型として読む。
カインドが `Row` の位置に行でない型を渡したとき（`Task Int Int`）と、行の引数をカインドが `Row` でない位置に渡したとき（`Maybe (<Ask>)`、`x :: (<Ask>)`）は `E02110` になる。

型検査は、行の引数の要素をラベルの名前の順に並べ、ラベルが同じ要素は書いた順を保つ。
そのため、`Task (<Ask, Console>) Int` と `Task (<Console, Ask>) Int` は同じ型である。
行の引数は不変であり、行の包摂を使わないので、`Task (<Ask>) Int` の値を `Task (<Ask, Console>) Int` の位置に置くと型エラーになる。
行の引数の単一化は、ラベルが同じ要素どうしを書いた順に組にし、残った要素を相手の行の推論変数の末尾に渡す。
同じ名前の行の変数は、行の末尾と行の引数で同じ変数を指すので、`run :: Task e Int -> <|e> Int` を `Task (<Ask>) Int` に適用した結果の作用は `<Ask>` になる。
型の推論変数と行の推論変数をまたいで循環する解は、occurs check で拒否する。
インスタンスの頭に行の引数を置く（`instance Functor (Task e)`）と `E02123` になる。

### カインド多相

カインドの注釈には、小文字の名前のカインドの変数を書ける（`data Proxy (t :: k) = Proxy`、`data App (f :: k -> *) (a :: k) = App (f a)`、[ADR 0078](adr/0078-prenex-kind-polymorphism.md)）。
カインドの変数は書いた宣言の中では剛体であり、外の宣言からは先頭で暗黙に量化したカインドのスキームとして見える。
`forall (f :: k -> *).` のように `forall` の束縛変数の注釈に書いたカインドの変数も、そのシグネチャの先頭で暗黙に量化する。
カインドの変数を明示して量化する構文（`forall k.`）と、型の内側でのカインドの量化は持たない。

`data`、`type`、および `class` の宣言を強連結成分ごとに検査した後に決まらないカインドの推論変数は、`*` に倒さず一般化する。
`effect` のパラメータのカインドは、注釈が無ければ `*` とする。
成分の中の宣言どうしの使用は単相とし、カインドの多相な再帰は扱わない。
カインドが多相な型構築子とクラスは使うたびにカインドのスキームを具体化し、シグネチャの無い局所束縛を汎化するときは型に残ったカインドの推論変数もあわせて一般化する。
最上位の宣言の検査を終えたときに式の中だけに残ったカインドの推論変数は、`*` に倒す。
型検査の推論変数はカインドを持ち、カインドの単一化できない型に解こうとした時点で `E02110` になる。
一般化したカインドの変数は、診断とホバーで `k`、`k1`、`k2` の順に名前を付けて表示する。
GADT の構築子はカインドが多相なパラメータを分岐ごとに精製せず、Typeclassopedia のクラスと型は固定のカインドを保つ。

### 行多相レコードと構造的自動導出

`Kind::Row` を用いた行多相レコード型 `Record (r :: Row)` として、匿名構造的レコード構文 `{ x :: Int, y :: String }`、開いた行多相レコード型 `{ x :: Int | r }`、フィールド射影 `r.x`、拡張 `{ r | z = True }`、更新 `{ r | x := 10 }`、およびパターン照合 `{ x, y | rest }` を備える（[ADR 0086](adr/0086-row-polymorphic-records-and-deriving-via.md)）。

名前の無いレコードの作成、射影、更新、拡張、パターン照合は、評価器、mSSA VM、ネイティブ、wasm で同じ値になる（[ADR 0149](adr/0149-lower-structural-records-to-mimoid.md)）。
フィールドの値は、書かれた順に一度ずつ評価する。
パターンのフィールドは、書かれた順に照合し、合わないフィールドの後は見ない。
更新と拡張は、元のレコードを変えずに、新しいレコードを作る。
ネイティブと wasm は、`mcore-ir` の `RecordMake`、`RecordGet`、`RecordSet` を使い、レコードを、ラベルの番号と値を番号の順に並べた配列で表す。
パターンの `| rest` は、ネイティブと wasm では元のレコードをそのまま指すが、その型は照合したフィールドを持たないので、プログラムはそれらを読めない。

更新する値は、フィールドの型を期待する型として調べる。
`{ r | x := 5 }` は、`x` の型が `Int` でもよい。

射影の相手の型は、関数の検査の終わりまでに決まらなければならない。
決まらないときと、相手の型がそのフィールドを持たないときは、`E02108` になる。
型を書かない `where` の関数の引数を射影するときは、関数に型を書く。
相手が `data` の型のときは、その型の構築子のフィールドだけを探すので、別の型に同じ名前のフィールドがあってもよい。

一つのレコードに同じラベルは重ねられず、行変数に隠れたフィールドもこれに含む。
`{ x :: Int, y :: Bool | r }` のように、行変数の前にラベルを書いた型は、`r` がそれらのラベルを持たないことを示す。
`r` にそのラベルを持つ行を渡すと、`E02108` になる。
シグネチャの行変数を、型のどこにもその前に書いていないラベルで拡張しても、`E02108` になる。

また、構造的表現型クラス `Generic` と `Generically`、表現同値 `Coercible`、および `deriving (...) via ...`（`DerivingVia`）を備え、`Eq`, `Ord`, `Show`, `Generic`, `Functor`, `Foldable`, `Traversable` の自動導出をサポートする。

### 数量型（QTT）と依存パターン照合拡張

束縛および関数矢印に数量 `0`（実行時消去）、`1`（線形：ちょうど 1 回使用）、および `ω`（非制限、既定）を導入し、`a %1 -> b` および `{0 n :: Nat} -> ...` を検査する（[ADR 0087](adr/0087-qtt-multiplicities-and-dependent-pattern-extensions.md)、[ADR 0092](adr/0092-higher-order-qtt-function-multiplicities.md)）。
`0` 数量変数の実行時分岐（`E02117`）および `1` 数量変数の未使用と二重使用（`E02118`）を型エラーとし、`mcore` 降下時に `0` 引数を消去する。
さらに、内部型表現 `Ty::Fun` と `lower_ty` で矢印多重度を保持して単一化時に厳密一致を要求し（不一致時は `E02101`）、高階 `%1 ->` 引数位置のラムダ式および型注釈あり `where` 定義での多重度違反（`E02124`）と外側の `1` 数量変数を非線形クロージャへ捕捉する違反（`E02125`）を拒否する（[ADR 0092](adr/0092-higher-order-qtt-function-multiplicities.md)）。
あわせて、中間式でコンテキストとゴールを一般化する `with <expr>` 抽象、非居住性を Maranget 検査で検証する `absurd` パターン `()`（到達可能時は `E02108`）、および `OrPatterns`（`p1 | p2`）を備える。

## Algebraic Effect システム

`emet` は `IO` モナドおよび `unsafePerformIO` を持たず、すべての作用を Koka 風の行多相 Algebraic Effect として型表現する（[ADR 0004](adr/0004-algebraic-effects-and-open-row-syntax.md)）。

- **開放行変数の明示記法（案 2）**：HKT の型適用 `f a` との衝突を完全に防ぐため、エフェクト行は次の記法に統一する。
  - **空エフェクト行（純粋関数）**：空エフェクト `<>` は省略可能であり、省略した `a -> b`（0 引数は `x :: Int`）と明示した `a -> <> b`（0 引数は `x :: <> Int`）を同一の純粋型として扱う。
  - **閉鎖エフェクト集合**：`a -> <E1, E2> b`。
  - **開放エフェクト行変数のみ**：先頭縦棒を伴う `a -> <|e> b`（例：`map :: (a -> <|e> b) -> List a -> <|e> List b`）。
  - **具体エフェクトと行変数の合成**：`a -> <E1, E2 | e> b`。
  - **型の適用の引数としての行**：括弧で囲んだ `(<E1, E2 | e>)` を、カインドが `Row` のパラメータを持つ型構築子に渡す（`Task (<Ask>) Int`、[ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md)）。括弧で囲むので、`<E> T` が作用の注釈であることは変わらない。
- **宣言、発生、および捕捉**：`effect Name param* { op :: ArgTy -> RetTy ... }` でエフェクトを宣言し、`perform Name.op arg...`（一意解決時は `perform op arg...`）で作用を発行し、`handle expr with { return pat -> ... ; op pat... -> ... }` と限定継続 `resume` で捕捉（Effect Masking）する。
`handle` 内の `return` 節は多くても 1 個に限る。
- **エフェクト配置と未処理エフェクトのコンパイル時エラー**：等式引数数 `n` に対する `n` 番目の矢印より前の部分適用位置にはエフェクトを記述できず、またエントリポイントおよび閉鎖境界で対応ハンドラが定義されていないエフェクトが残る場合はコンパイル時エラーとする。
外部環境にアクセスするホストエフェクト（`File`, `Net`, `Console`, `Clock`, `Process` 等）はランタイム組み込みエフェクトとして保護し、一般コードからの無断偽装を禁止する。

### 引数つきの要素

エフェクト行の要素は、英大文字で始まるエフェクトの名前の後に、引数を一つ取れる（[ADR 0064](adr/0064-effect-rows-with-literal-arguments.md)）。
引数は、リテラル（文字列、文字、数、Symbol）、2 要素以上のリテラルのタプル、シグネチャの依存関数の引数のどれかである。
たとえば `<File "data/words.tsv">`、`<Http ("GET", "example.com", 443)>`、`(path :: String) -> <File path> String` と書く。
シグネチャの依存関数の引数と同じ名前の英小文字の引数は、型の変数ではなく、その依存関数の引数として読む。
それ以外の英小文字の引数（`<State s>` の `s`）は今までどおり型の変数であり、型を引数に取る要素（`<State Int>`）も今までどおり書ける。

構文の誤りは `E01009` で拒否する。
対象は、エフェクト行の外の型の位置にある整数でないリテラル（`Maybe "x"`、`String -> "x"`、要素の引数の型の中の `<State (Maybe "a")>`）、引数を二つ以上並べた要素（`File "a" "b"`）、リテラルでない要素を含むタプルの引数（`File ("a", Int)`）、英小文字の名前にリテラルを付けた要素（`file "a"`）である。
整数のリテラルは、今までどおり型の位置に書ける。

型検査は、引数つきの要素を名前と引数の値の組（ラベル）で区別する。
数は数値の階層で比べるので、`Port 1` と `Port 1.0` は同じラベルであり、タプルは要素の値の並びで比べる。
そのため、`<File "a", File "b">` は通り、同じラベルを二度書いた `<File "a", File "a">` は `E04003` になる。

呼び出し先の要求を呼び出し元のエフェクト行が満たすかは、次の規則で決める。

- 引数なしの要素 `File` は、`File` と `File "s"` のどちらの要求も満たす。
- 引数なしの要素 `State` は、型の変数や型を引数に持つ `State s` と `State Int` の要求を満たさない（[ADR 0069](adr/0069-bare-effects-do-not-satisfy-type-variable-arguments.md)）。
- 引数つきの要素 `File "s"` は、`File "s"` の要求だけを満たし、`File "t"` と `File` の要求は満たさない。
- 開いたエフェクト行の尾（`| e`）は、今までどおり残りの要求を受ける。

満たされない要求は `E04001` になる。

`stdlib/File.emet` の `read`、`write`、`exists`、`remove`、`readBytes`、`writeBytes` は、パスの引数を依存関数の型で要素に渡す（`read :: (path :: String) -> <File path> String`）。
`<E x>`（`x` は依存関数の引数）を持つ関数の呼び出しは、引数がリテラル（`"s"` など）なら、そのリテラルを引数にした要素（`E "s"`）を、呼び出し元の依存関数の引数 `y` なら `E y` を、それ以外の引数なら引数なしの `E` を要求する。
関数の値として渡す参照（`map File.read xs`）も、引数なしの `E` を要求する。
関数の本体の `perform E.op x ...` は、最初の引数が、本体で束縛し直していない依存関数の引数 `x` のときだけ `E x` で満たされ、それ以外は引数なしの `E` を要求する。

`ExportInfo` の `effects` と C ABI のエフェクトの一覧は、今までどおり文字列の列である。
引数つきの要素は `File "data/words.tsv"` や `Http ("GET", "example.com", 443)` の形で、宣言に書いた順に入る。
実行時の許可（`allowed_effects`）は、引数を見ずにエフェクトの名前で判定する。

## 評価モデル、実行段階移行、および形式検証

言語意味論の確定からネイティブおよび WebAssembly 実行基盤への展開までは、段階的パイプラインで進める（[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md)、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）。

- **評価戦略と TCO**：関数引数は左から右へ正格に評価し、`&&` と `||` のみ短絡評価とする。
`where` 内の 0 引数束縛、および明示的に `lazy` キーワードを付けた対象（遅延評価させたい引数、束縛、または式）は初回必要時に一度だけ評価してメモ化する call-by-need 評価とし、評価中の自己循環時は即座に停止エラーとする。
  束縛の名前を構築子のフィールド（リストリテラル、タプル、レコードとその更新を含む）か引数（関数、構築子、`perform` の引数）に書いたときも、束縛が必要になったと数え、値を置く前に左から右の順に評価する。`lazy n` と書いたときと、`lazy` と宣言した引数に渡すときは評価しない（[ADR 0188](adr/0188-evaluate-where-bindings-in-fields-and-arguments.md)）。
  メモ化セルは、評価を始めたスレッドと、評価中のフレームが持つ見張りへの弱参照を記録する。
  ハンドラが評価中のフレームを捨てて見張りが解放されたセルは、次の要求で式を最初から評価する。
  見張りが生きているセルを同じスレッドがもう一度要求したときは、中断した評価を残りの計算が再開しうる場合だけ `E04102` とし、再開しえない場合は式を最初から評価する（[ADR 0190](adr/0190-judge-a-cycle-by-what-can-still-resume.md)）。
  再開しうるかは、継続に積まれたフレーム、要求したセル、および値の求まったトップレベルの 0 引数束縛から、まだ評価していない式が使う変数だけをたどり、その見張りを持つフレームに届くかで決める。実行されない枝に書いた `resume` も、使う変数に数える。たどったフレームと値の数は、評価のステップに足す。
  組み込み関数が利用者の関数を呼ぶときは、評価器の別の実行を作ることがある。別の実行が評価を始めたセルの要求は、たどらずに `E04102` とする。
  セルと見張りは `Arc` と `Mutex` で持つ。別のスレッドが評価中のセルの要求は待ちとし、待ちの連鎖が自分に戻るときは `E04102` とする手順を決めてあるが、評価器は今は一つのスレッドで動く（[ADR 0081](adr/0081-release-busy-thunks-dropped-by-handlers.md)）。
等式、`case`、ガード、三項演算子、ならびに `&&` と `||` 右辺の末尾位置にある呼び出しは相互再帰を含めてフレームを増やさず実行する（[ADR 0040](adr/0040-frontend-formatter-eval-and-lsp-optimizations.md)、[ADR 0041](adr/0041-cek-eval-non-cloning-ir-and-env-cache.md)）。
内部表現では、`Program` 構築時と `thaw_frozen_val` 時に公開 AST を共有不変 IR（`EvalExprRef`、`EvalExpr`、`EvalPattern`、事前グループ化 `EvalWhereTemplate`、および末尾再開分類済み `EvalHandlerOp`）へ変換して継続フレームをスライス添字カーソル化し、空束縛時の親環境再利用、`Rc<str>` キーの上限 `8` 変数 `SmallScope`（`9` 変数以上は `BTreeMap` へフォールバック）、`Program::cached_top_env`、ならびに `is_local` 静的スコープ判定で複製と割り当てを省く。
- **値の要素の共有**：評価器は、タプル、データ構築子の値、および部分適用の要素の並びを、値の写しの間で共有する。要素を書き換える処理は、並びが共有されていれば一段写してから書き換える（[ADR 0165](adr/0165-share-fields-of-evaluator-values.md)）。
  テストの本体を別のスレッドへ渡す変換も、一回の変換の間、この三種類の値の共有を保つ。
  このため、公開の型 `FrozenVal` の `Tuple` の中身、`Data` の `fields`、および部分適用（`PartialFn`、`PartialCtor`、`PartialClassMethod`、`BuiltinFn`）の `args` は、`Arc<Vec<FrozenVal>>` で持つ。公開の型 `Value` は、要素を `Vec` で持ち、共有しない。
  評価器の値の要素の破棄は、値の深さだけ再帰せず、待ちの一覧から一つずつ行う。
  mSSA VM も、タプル、リスト、およびデータ構築子の値（クロージャと辞書を含む）の要素の並びを、値の写しの間で共有する（[ADR 0154](adr/0154-pass-dictionaries-for-growing-types.md)）。
- **まとめたステップの数えかた**：評価器は、定数、評価の済んだ変数、入れ子の演算子などの小さい被演算子を、入れ子 16 段まで、フレームを積まずに親のステップの中で評価する。省いた遷移も一つずつステップに数えるので、ステップの数と、`EvalConfig::step_limit` で止まる所は、一つずつ評価したときと同じである（[ADR 0183](adr/0183-reduce-evaluator-instructions-without-changing-steps.md)）。
- **名前の共有**：評価器の値と IR が持つ型、構成子、モジュール、組み込みの名前は、違う名前ごとに一度だけ確保した文字列を指し、プロセスが終わるまで解放しない。組み込みは、名前の 64 ビットの FNV-1a の値で選び、選んだ組み込みの名前と一度だけ比べる（[ADR 0183](adr/0183-reduce-evaluator-instructions-without-changing-steps.md)）。
- **値をたどるステップ**：値の全体の評価、比較、および公開の値への変換（ホスト関数へ渡す引数を含む）は、要素へ降りるたびに 1 ステップを数え、`EvalConfig::step_limit` を超えると `E04100` で止まる（[ADR 0165](adr/0165-share-fields-of-evaluator-values.md)）。
  要素は、タプル、データ、リスト、`Map`、`Set`、`IntMap`、`Seq`、配列、および可変の参照の要素である。`Map` と `IntMap` は鍵と値を一つずつ、配列は添え字の下限と上限も数える。たどり始める値そのものは数えない。
  値の全体の評価は `Map` などの入れ物の中へ降りないので、その中は変換だけが数える。要素が 3 個のタプルを返すと、評価の 3 と変換の 3 で 6 ステップになる。
  比較は、比べる要素の組を一つと数える。演算子にも、`List.sort` や `Map` のような組み込みの中の比較にも当てはめる。未評価のリストの尾を評価して比較や組み込みの処理をやり直すときは、前に数えた組を二度数えない。
  大きな数の計算、比較、表示、読み取りは、計算の前に、量に応じた段数を足す（[ADR 0158](adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md)）。足す段数は、語の積の回数の見積もりを 4096 で割った値と、結果の語の数と比較で調べる語の数の和を 64 で割った値の和で、端数を切り捨てる。
  1 語は 64 ビットである。引数と結果が全て 64 語以下なら、何も足さない。残りの段数を超える計算は、始める前に `E04100` で止まる。mSSA VM も同じく数える。
- **局所の定義の優先とガードの外れ**：一つのモジュールのトップレベルで定義した関数と値は、同じモジュールの中の無修飾の参照で、Prelude と `import` で入る同じ名前より優先する（[ADR 0136](adr/0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)）。
  mCore への変換も、入口のモジュール、入口でないモジュール、および到達する関数を集めるときに変換する標準ライブラリのモジュールの全てで、この規則に従う。修飾した参照（`List.foldr`、`Foldable.foldr` など）の解決は、この規則の影響を受けない。
  引数、パターン、ラムダ式、ハンドラの節、`where` で束縛した名前は、その範囲の中で、同じ名前のトップレベルの関数と値、標準ライブラリの名前、クラスのメソッドより優先する。`where` の定義からは、囲む関数の引数が見えないので、同じ名前はトップレベルの定義を指す。
  ガードが全て外れた等式は次の等式を、ガードが全て外れた `case` の枝は次の枝を試し、最後の等式か枝なら照合の失敗になる。`otherwise` のガードは外れない。
  リストに対する `Foldable` のメソッドは、mCore への変換で `List` の定義を呼ぶ。`foldr` は `List.foldr` を、`foldl'` は `List.foldl'` を、`foldMap` は `List.foldMap` を呼び、モノイドもリストのときの `foldMap` は `List.concatMap` を呼ぶ。
  ネイティブと wasm のビルドは、コード生成が実装しない組み込みを、入口から届く参照の位置で拒む（「標準ライブラリと独立ランタイム基盤」の「経路ごとに使えない関数」）。照合の失敗に達したネイティブと wasm の実行ファイルは、`mimoid: runtime error 7: match failure` を標準エラー出力に書き、終了コード `70` で終わる。
  計算の結果が `2^32` ビットを超えるときは、`mimoid: runtime error 6: numeric overflow` を標準エラー出力に書き、同じ終了コードで終わる（[`tett23/mimoid` ADR 0170](https://github.com/tett23/mimoid/blob/main/docs/adr/0170-report-numeric-failures.md)）。
- **`Bool` のパターン**：実行のときの `Bool` は、構築子の値ではなく、生の `0`（`False`）か `1`（`True`）である。
  `True` と `False` のパターンは、照合する値を条件とする条件分岐に変換する。
  `mcore-ir` の `Case` に、フィールドの無い `True` か `False` の枝があれば、変換の誤りとして `E09008` でビルドを止める（[ADR 0148](adr/0148-lower-bool-patterns-to-conditions.md)）。
- **明示した `lazy` のサンクとトップレベルの CAF**：`lazy e` の値は call-by-need のサンクであり、置いた場所でサンクのまま保つ（[ADR 0134](adr/0134-keep-explicit-lazy-thunks.md)）。
  置く場所は、構築子のフィールド（`1 : lazy xs` の頭と尾、データ構築子、タプル、レコード、リストリテラルの要素）、関数引数、および名前への束縛である。
  サンクは値が要求されたとき、すなわちパターン照合、演算子の被演算子、`case` の対象、出力、ホストへの返却、および等値の比較で一度だけ評価してメモ化し、評価中の再要求は `E04102` とする。
  正格評価は、式をその最も外側の値まで評価することである。式自身がサンクに評価されるときはそのサンクも評価するが、すでに `lazy` のサンクを持つフィールドの中までは評価しない。このため、`lazy` の尾を持つリストを関数に渡しても、関数が尾を要求しない限り尾は評価されない。`where` の 0 引数束縛の名前をフィールドか引数に書いたときも、その束縛を評価してから置くので、フィールドと引数に残るサンクは `lazy` を書いたものだけである（[ADR 0188](adr/0188-evaluate-where-bindings-in-fields-and-arguments.md)）。
  束縛に付けた `lazy`（`lazy xs = 1 : xs`）は束縛そのものの評価だけを遅らせ、右辺の `:` の尾の `xs` は正格に評価するため値を作れない。これと `lazy` の無い `xs = 1 : xs` は、後に述べる静的な検査がコンパイル時の `E02126` として拒む。`xs = lazy xs` は静的な検査を通り、要求すると実行時の `E04102` になる。生産的なストリームは `xs = 1 : lazy xs` や `nats n = n : lazy (nats (n + 1))` のように再帰するフィールドに `lazy` を書いて作る。標準ライブラリの `zipWith` などは結果を正格に作るため、`lazy` の尾を生産的には扱わない。
  トップレベルの 0 引数束縛のうち、型注釈があり、その型（型の別名は展開する）が効果行、制約、型変数、関数型を含まない値の型であるものは CAF とし、木構造評価器と組み込み mSSA VM は一つの実行で一度だけ評価してメモ化し、評価中の再要求を `E04102` とする。それ以外の 0 引数束縛は参照ごとに評価する。
  木構造評価器は、`lazy` の尾をリストのセル（`ListCellInner::Lazy`）として持ち、パターン照合で尾を要求したときに評価する。評価していない `lazy` の尾に届いた組み込み関数と演算子は、その尾を評価してからもう一度実行する。
  組み込み関数は、要素、欄、および渡された関数の結果にある `lazy` のサンクを、その値を使うとき（比較、`show`、型ごとの計算、条件の判定など）に評価し、別の値に入れるだけのときは評価しない。同じ結果が `where` の 0 引数束縛のサンクであるときは、置く前に評価する（[ADR 0134](adr/0134-keep-explicit-lazy-thunks.md)、[ADR 0188](adr/0188-evaluate-where-bindings-in-fields-and-arguments.md)）。
  `mCore` への変換は、`lazy e` を値として残す `Blackhole` の `LetThunk` にし、`lazy e` を書いた関数と、参照でそれにつながる関数では、`case` の対象、`If` と `Assume` の条件、`:` 以外の基本演算の被演算子、クロージャ呼び出しの呼び出し先、およびフィールド取得の対象を `Force` で囲む。自分自身を要求する（構築子で守られた場合を含み、ラムダの本体を通る参照を除く）`where` の 0 引数束縛は、`Blackhole` の束縛を持つ `LetRec` にし、その束縛への参照をすべて `Force` で囲む。このため、`a = SCons 10 b` と `b = SCons 20 a` のような構築子の循環や `a = b + 1` と `b = a + 2` のような計算の循環は、mimoid のコンパイル時の `E09008` や循環した値ではなく、型検査の段の `E02126` になり、静的な検査が見つけない循環は実行時の `E04102` になる。組み込み mSSA VM は、`Blackhole` のサンクを引数、フィールド、要素に置いたまま保ち、尾がサンクのリストを `LazyCons` のセルで表し、そのリストを組み込み関数と基本演算に渡す前に尾を評価し、`LetRec` を実行する。
  関数は、受け取ったサンクを評価せずに返すことがある。サンクを持つプログラムを mcore-ir へ変換するときは、組み込み関数とホストの操作の引数を `Force` で囲む。サンクを返しうる公開関数（`main` を含む）は、本体を `<名前>__exact` に置き、その結果を `Force` で囲んでホストへ返す。サンクを返しうる関数の戻り値の型は、`Bool` などのスカラーと宣言していても、mcore-ir では `Unknown` にする（[ADR 0134](adr/0134-keep-explicit-lazy-thunks.md)）。
  呼び出し先が `lazy` と宣言した引数は、`mCore` への変換で、呼び出し側が `lazy e` と書いた場合と同じ `LetThunk` にする（[ADR 0137](adr/0137-defer-lazy-parameters-in-mcore.md)）。`lazy` と宣言した引数とは、いずれかの等式でその位置のパターンが `lazy p` である引数と、トップレベルの関数の型注釈でその位置の引数型が `lazy T` である引数である。`where` の関数の型注釈の `lazy T` は引数を遅延させない。対象は、トップレベルの関数（import したモジュールの関数を含む）と `where` の関数を名前で呼び、全ての引数か一部の引数を渡す呼び出しである。部分適用を束縛した名前、値として受け取った関数、およびラムダの呼び出しでは、`mCore` を通るバックエンドは引数を呼び出しの時点で評価する。このため、`k a (lazy b) = a` に対する `y = k 5 y` は、四つのバックエンドで 5 になる。
  ネイティブと wasm（mimoid）は、`lazy` の値と `where` の循環を同じ意味で実行し、生産的でない循環を実行時に検出して止まる。`mCore` から mcore-ir への変換は、`lazy e` のサンクと循環する `where` の束縛のサンクを `CycleMode::BlackholeAt` にし、CAF にするトップレベルの 0 引数束縛を `cafs` に挙げ、それぞれの出自に木構造評価器と同じ `E04102` の診断の文面（束縛の名前、ファイル、束縛の右辺の位置、およびソースの抜粋）を入れる。出自の表と CAF の表は mcore-ir の版 2 のフラグ `0x0100`（`MCORE_BIN_FLAG_ORIGINS_V2`）と `0x0200`（`MCORE_BIN_FLAG_CAFS_V2`）で書く。0 引数束縛の外にある `lazy e` のサンクは、位置の無い文面 `error[E04102]: cyclic evaluation detected in `where` or `lazy` thunk` を出自とする。循環を検出した実行ファイルと wasm32-wasip1 のコマンドは、出自の文面を標準エラー出力に書き、終了コード `70` で終わる（[`tett23/mimoid` ADR 0161](https://github.com/tett23/mimoid/blob/main/docs/adr/0161-report-cyclic-thunk-with-frontend-origin.md)、[`tett23/mimoid` ADR 0162](https://github.com/tett23/mimoid/blob/main/docs/adr/0162-caf-global-thunk-cells.md)、[`tett23/mimoid` ADR 0168](https://github.com/tett23/mimoid/blob/main/docs/adr/0168-amend-caf-cells-and-cyclic-origin-lookup.md)）。CAF は一つの実行で一度だけ評価するため、静的な検査が見つけないトップレベルの循環（`xs = lazy xs`、条件つきの `x = c ? 1 : x`、関数の本体を通る `x = f 1` と `f n = x + n`）も、ネイティブと wasm で `E04102` になる（[ADR 0134](adr/0134-keep-explicit-lazy-thunks.md)、[ADR 0135](adr/0135-diagnose-non-productive-cycles.md)）。emet は実行ファイルの標準エラー出力を読み直さず、実行ファイル自身が書く文面がそのまま `E04102` の診断になる。
- **生産的でない循環の静的な検査**：型検査を行う全ての経路（`emet check`、`build`、`test`、LSP）は、モジュールごとに、トップレベルと各 `where` の 0 引数束縛（`lazy` を付けた束縛を含む）の間の循環を検査する（[ADR 0135](adr/0135-diagnose-non-productive-cycles.md)）。
  束縛 `a` の右辺を WHNF まで評価すると必ず `b` を要求するとき、辺 `a → b` を引く。必ず要求する位置は、右辺の全体、正格な演算子（算術、比較、`++`）の被演算子、`&&` と `||` の左辺、三項演算子の条件、関数適用の関数と引数、構築子のフィールド（`:`、リストリテラル、タプル、データ構築子、レコード）、`case` と `with` の対象、ガードつきの右辺の最初のガードの条件、およびこれらの中の同じ位置である。`lazy e` の `e`、ラムダの本体、`case` の枝、二番目以降のガード、ガードの右辺、三項演算子の枝、`&&` と `||` の右辺、および呼び出した関数の本体は辺を作らない。同じモジュールの関数が `lazy` と宣言した引数に渡す式も辺を作らない。この引数は、前の項の `mCore` への変換が呼び出し側でサンクにする引数と同じ一つの関数で判定する（[ADR 0137](adr/0137-defer-lazy-parameters-in-mcore.md)）。`where` の関数の型注釈に書いた `lazy T` は実行時に引数を遅延させないため、その引数に渡す式は辺を作る。束縛に付けた `lazy` は辺を切らない。
  辺だけでできた循環は、参照されない束縛のものも含めて、強連結成分ごとに一つのエラー `E02126` とする。主な位置は成分の中でソースの最も前にある束縛の名前であり、そこから戻る最短の経路を「non-productive cycle: `a -> b -> a`」の形で示し、経路の各束縛の定義と各参照の位置を補助の位置として添える。経路が構築子のフィールドを通るときは、そのフィールドを `lazy` で包む修正の候補（`1 : lazy xs`）を help として示す。
  静的な検査が見つけない循環（条件つきの経路、関数の本体を通る経路、`lazy` を通る経路）は実行時の `E04102` とする。木構造評価器は、`where` の束縛とトップレベルの CAF の循環では、`E04102` の文面に束縛の名前を含め、単一ファイルの評価（`compile_and_eval`）では主な位置を束縛の右辺のソースの位置とする。`lazy e` のサンクの循環では今の文面を保つ。ネイティブと wasm の実行ファイルは、上に述べたとおり同じ文面を標準エラー出力に書き、終了コード `70` で終わる。import した Haskell の束縛の循環は `E04102` にならず、モジュールと束縛の名前を含む文面になる（Haskell の import の節の表）。
- **直接評価器の局所 `where` フレーム**：局所関数のテンプレートと未評価のサンクのセルは、所属するフレームを参照しない。
  名前を値として取り出すときに、その名前を見つけたフレームを値に保持させる。
  同じ呼び出しでは各サンクのセルを共有し、評価したサンクは結果をセルに保存する。
  フレームを凍結するときは、局所関数を元の等式として、評価済みのサンクを値として、未評価のサンクと見張りの解放されたサンクを元の式として写し、式を評価しない。
  見張りが生きているサンクは `Unit` とする。
  一回の凍結は、関数が捕まえた環境の層と、可変の参照、可変の配列、および関数や `Map` などの入れ物を通って届く評価済みの `lazy` の値を、一つの表に一度だけ写し、番号で指す。
  このため、同じ環境を捕まえた関数は復元した後も同じ環境を捕まえ、値の中の関数から自分の環境に戻る値も写せる。公開の型 `FrozenVal` は、これらを中身を公開しない `FrozenRef` で持つ。
  未評価の `lazy` の値は `Unit` に写し、未評価のリストの尾はそこで終わりにする。クラスの証拠は写さない。
  試験の関数を一つ動かして結果を凍結した後は、評価が誤りや panic で止まったときも、復元で作ったセルと層を空にし、循環した環境を残さない（[ADR 0166](adr/0166-keep-captured-environments-shared-when-freezing.md)）。
  復元は、一つの層を一つの局所フレームとして作り直し、未評価のサンクは復元した先で初めて要求されたときに一度だけ評価する（[ADR 0049](adr/0049-break-local-where-reference-cycles.md)、[ADR 0082](adr/0082-freeze-unevaluated-where-bindings-in-test-closures.md)）。
- **木構造評価器からコンパイル基盤への段階移行**：最初に `peg-hs` rc7 の AST JSON（および rc8 の CBOR 出力）を入力とする Rust 製木構造評価器を実装して意味論とテストを確立し、最小のコードがコンパイルできるようになった段階から木構造評価器を参照オラクルとした差動テストを行いつつコンパイル基盤（`mCore`、`mSSA`、`emetc` 等）へ段階移行する。
- **バイナリ形式 `mcore-ir v1/v2`（`MCOR`）生成契約と `mimoid` バックエンド統合**：最適化コンパイラバックエンド `tett23/mimoid`（自身も `[dependencies]` が空の純粋 Rust クレート）との接続および直接呼び出しのため、`mcore-ir v1`/`v2`（`MCOR`）バイナリの生成と検証と復号を行う（[ADR 0016](adr/0016-emit-binary-mcore-ir.md)、[ADR 0017](adr/0017-full-language-mcore-ir-lowering-and-package-build.md)、[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0038](adr/0038-mimoid-head-sync-and-compile-options.md)、[ADR 0109](adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0113](adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)、[ADR 0123](adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）。
  バイナリは 8 バイト固定ヘッダ（`b"MCOR"`、`version = 1` かつ `flags = 0`、または `version = 2` かつ `flags & !0x00FF == 0`）、重複排除済み UTF-8 文字列テーブル、`source_lang`（`Some("emet")`）、コンストラクタ宣言、組み込み宣言、v2 フラグ `0x0001` 時の `FrontendHostEffect` 表、および 34 種の式ノード（v1 タグ `0..=22`、v2 の `HostOpaqueLit` タグ `23` と最大 64 ワードの `BigIntLit` タグ `24`、v2 拡張の `LetRec` タグ `25`、`FloatLit` タグ `26`、`While` タグ `27`、`Throw` タグ `28`、`TryCatch` タグ `29`、名前の無いレコードの `RecordMake` タグ `30`、`RecordGet` タグ `31`、`RecordSet` タグ `32`（[ADR 0149](adr/0149-lower-structural-records-to-mimoid.md)）、ならびに `HostCall` タグ `33`、`MCORE_BIN_FLAG_HOST_CALL_V2` `0x0080`）と 66 種のプリミティブ演算（v1 タグ `0..=13`、v2 タグ `14..=65`）および関数ごとの `unique_params`（`0x0020`）と `FrontendInlineHint`（`0x0040`、タグ `0..=3`）を持つ関数群で構成する（[ADR 0123](adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）。
  `HostOpaque`（`ValType` タグ `4`）、`Float64`（`ValType` タグ `5`）、`Bytes`（`ValType` タグ `6`）、`Simd128`（`ValType` タグ `7`）、`Simd256`（`ValType` タグ `8`）、ホスト効果、`HostOpaqueLit`、`BigIntLit`、`LetRec`（`0x0004`）、`FloatLit` 等の拡張 v2 要素（`0x0008`）、可変状態と同期例外要素（`0x0010`）、借用パラメータ `unique_params`（`0x0020`）、インライン化ヒント `FrontendInlineHint`（`0x0040`）、および `HostCall`（`MCORE_BIN_FLAG_HOST_CALL_V2`、`0x0080`）を含まないモジュールは自動で `schema_version = 1`（`flags = 0`）として直列化し、それらを含むモジュールだけを `schema_version = 2` と対応フラグ（最大 `0x00FF`）で直列化する（[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）。
  `mCore` からの降下では、`MakeTuple` と `MakeList` を正規コンストラクタ（`__TupleN`、`Nil`、`Cons`）へ変換し、`FieldGet` を対象レコードの `Case` 分解へ、`MatchFail` を `BuiltinCall("__match_fail", [])` へ写像する。
  さらに、`merge_haskell_into_frontend` の直後かつ検証前に `lower_byte_text_builtins` を実行し、`Bytes`、`ByteString`、`Text`、および `Text.Encoding` の組み込み演算（`Bytes.sha256`、`ByteString.__read`、`Text.__read`、`Text.toLower`、`Text.toUpper`、`Text.toCaseFold`、`ByteString.Char8.*` を除く）の `BuiltinCall` と `Closure` を既存の `FrontendPrimOp` とオンデマンドの合成ヘルパ関数へ降下する（[ADR 0114](adr/0114-native-lowering-for-bytestring-and-text.md)）。
  `where` の 0 引数束縛は、`mCore` への変換で `CycleMode::BlackholeAt` のサンクにし、名前への参照を `Force` で囲む（[ADR 0189](adr/0189-evaluate-where-bindings-when-requested-in-compiled-code.md)）。右辺がラムダの束縛は、サンクにせず `StrictCycleError` の束縛のままにする。循環の無い束縛は、参照する相手が先に来る順に並べた `LetThunk` にし、循環を含む `where` の束縛は一つの `LetRec`（`0x0004`）にまとめる。
  サンクを減らすために、二つの変換を行う。一つ目は、`LetThunk` を、使う枝の中へ移す。条件が束縛を使わず、エフェクトを起こしえないときだけ移し、使う枝が二つ以上なら、右辺が 24 節以下のときだけ枝ごとに写す。二つ目は、失敗、エフェクト、関数呼び出し、ほかのサンクの評価より先に必ず使う束縛を、その場で評価する。
  ネイティブと wasm では、`perform` を使う束縛を枝の中へ移せないときに、束縛を本体より先に一度実行する。また、条件を通して使わない引数に渡した束縛の失敗を、最適化が消すことがある。どちらも mimoid の変更を待つ。
  さらに `effect` / `perform` / `handle` / `resume` は `classify_handler_clause` により操作節を `TailResumptive`（タグ `0`）、`Abortive`（タグ `1`）、または `GeneralCont`（タグ `2`）へ分類しつつ `FrontendExpr::Perform`、`FrontendExpr::Handle`、および `FrontendExpr::Resume` へ降下し、`class` / `instance` の具象呼出は `__inst_<Class>_<Type>_<method>`（多相残存関数は `FrontendFunc.constraints` と辞書引数）へ、部分適用と値位置関数参照および `where` 捕捉変数は `FrontendExpr::Closure` へ降下する（[ADR 0017](adr/0017-full-language-mcore-ir-lowering-and-package-build.md)）。引数を付けずに値として使った `resume` は、ラムダ `\y -> resume y` と同じ `FrontendExpr::Closure` へ降下する。
  `emet.toml` プロジェクト配下でのビルド時は `resolve_project_from_dir` と `check_project_dir` により循環参照（`E03001`）と可視性違反（`E03002`）を検査したうえで全依存モジュールをトポロジカル順に統合し、エントリモジュールの公開関数名を維持しつつ他モジュールシンボルを `__mod_<id>__<name>` へ修飾して単一 `MCOR` へ出力する（[ADR 0017](adr/0017-full-language-mcore-ir-lowering-and-package-build.md)）。
  `emet build` は `--emit mcore-ir` を除き内蔵の `mimoid::compile_mcore_binary` 経路へ一本化されており（[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)）、`--link-mcor <PATH>` の反復指定および `link_mcore_binaries_with_mimoid` による複数 `.mcor` モジュールの静的結合（衝突は `E09008` で拒否）を含めて `wasm32-unknown-unknown`、`wasm32-wasip1`（`main` 存在時 `_start` 出力）、`wasm32-wasip2`（コンポーネント）、およびネイティブ 6 ターゲット（`aarch64-apple-darwin`、`aarch64-unknown-linux-gnu`、`x86_64-unknown-linux-gnu`、`x86_64-unknown-linux-musl`、`x86_64-pc-windows-gnu`、`x86_64-pc-windows-msvc`）向けの `--emit <auto|wasm|exe|obj|staticlib|sharedlib>` 出力を生成する（[ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0105](adr/0105-windows-native-and-slash-import-paths.md)）。
  ただし、ネイティブターゲットへの `--emit wasm` 指定および `wasm32-wasip2` への `staticlib` / `sharedlib` 指定は、出力ファイルを生成せず `E09009`（CLI 終了コード `2`）で拒否する（[ADR 0023](adr/0023-builtin-package-wasm-build-and-target-boundaries.md)、[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)）。
  内蔵バックエンドは mimoid の `fb775e01a6c0bed3d04fa6cf4c68834269005757` をルートと fuzz のワークスペースで使う（[Emet ADR 0098](adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md)、[Emet ADR 0103](adr/0103-import-haskell-modules-via-mimoid.md)、[ADR 0105](adr/0105-windows-native-and-slash-import-paths.md)、[ADR 0108](adr/0108-sync-mimoid-and-peg-hs-head.md)、[ADR 0113](adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)、[ADR 0116](adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)、[ADR 0117](adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md)、[ADR 0119](adr/0119-mimoid-peg-hs-stdlib-symbols-sync.md)、[ADR 0120](adr/0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md)、[ADR 0121](adr/0121-mimoid-scanl-overloaded-strings-patterns-and-hs-diag.md)、[ADR 0123](adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0124](adr/0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md)、[ADR 0126](adr/0126-mimoid-macho-data-segment-and-stack-sync.md)、[ADR 0127](adr/0127-mimoid-qualified-haskell-fn-symbols-sync.md)、[ADR 0128](adr/0128-mimoid-deep-thunk-force-stack-sync.md)、[ADR 0131](adr/0131-mimoid-multi-arena-is-string-sync.md)、[ADR 0133](adr/0133-mimoid-thunk-yield-strictlen-sync.md)、[ADR 0134](adr/0134-keep-explicit-lazy-thunks.md)、[ADR 0135](adr/0135-diagnose-non-productive-cycles.md)、[ADR 0136](adr/0136-fix-mcore-shadowing-guard-fallthrough-and-stub-builtins.md)）。
  この版は、`mimoid` の `cf3770237104445c85b99651a9b9874612c142fd` に、Haskell フロントエンドの新規ノードのオフセットを 32 ビットターゲットで表せる値にする修正と `wasm32-wasip1` 向けのビルド検査を加えたものである。
  この版の `mimoid` は、macOS と Linux のネイティブ出力で、入口と公開関数を既定の 1 GiB のスタックで動かす（[`tett23/mimoid` ADR 0182](https://github.com/tett23/mimoid/blob/main/docs/adr/0182-run-haskell-on-large-stacks.md)）。
  [ADR 0131](adr/0131-mimoid-multi-arena-is-string-sync.md) により、内蔵 `mimoid` は `tett23/mimoid ADR 0158` のネイティブ `__mimoid_thunk_id` による子サンク返却前の参照カウント増加および `tett23/mimoid ADR 0159` のネイティブ複数アリーナ連結（32 バイトヘッダと `DATA_OFF_ARENA_HEAD`）による `__mimoid_is_string` の所属判定と `__mimoid_reset_heap` 整合化を含み、複数アリーナ確保後の `main :: String` 出力をネイティブ実行形式でも整数ポインタへ誤分類せず Wasm 出力と一致させる。
  [ADR 0133](adr/0133-mimoid-thunk-yield-strictlen-sync.md) により、内蔵 `mimoid` は [`tett23/mimoid` ADR 0160](https://github.com/tett23/mimoid/blob/main/docs/adr/0160-iterative-non-tail-force-continuation-stack.md) の反復継続スタックを含み、サンク本体の先頭に `Force` を持つ深いサンク連鎖（蓄積引数を `seq` で強制しない `strictLen` の深さ `20,000` など）をネイティブと `wasmtime` の既定スタックで評価する。`foldr (+) 0` や `foldl (+) 0` のように関数呼び出しを経て深くなる再帰は、まだ既定スタックを超えうる。
  [ADR 0127](adr/0127-mimoid-qualified-haskell-fn-symbols-sync.md) により、内蔵 `mimoid-hs` は `tett23/mimoid ADR 0156` の公開 Haskell トップレベル関数シンボルの常時モジュール修飾（`<mod_sym>__<raw>`）と `apply_exports` の解決整合を含み、同一コンパイル空間内の複数モジュールが同名の公開関数（`renderJson`、`parse` 等）を異なる型と実装で定義してもコアシンボルが衝突しない。
  [ADR 0118](adr/0118-peg-hs-core-packages-e2e-integration.md) により、`src/haskell_import.rs` の `compile_bundle` は `CombinedHaskellProgram` 経由で複数の `lang = "haskell"` 依存（単一依存時は `__hs_<dep>__`、複数依存時は `__hs_combined__` プレフィックス）を単一のモジュール解決空間でコンパイルする。
  これにより `peg-runtime`、`peg-grammar`、`peg-codegen`（`Peg.Codegen.Rust` を含む）、および `peg-lsp` 純粋部（`Interpret`、`Json`、`JsonParser`、`Rpc`）を無改造のまま同時に取り込める。
  複数依存間で完全修飾モジュール名が重複した場合、または `peg-clib`、`peg-hooks`、`peg-cli` などの非許可拡張や `foreign export` を含む場合は `E03006` で拒否する。
  `parseGrammar`、`check`、`interpreted`、`Peg.Lsp.Json.renderJson`、`Peg.Runtime.Json.renderJson`、`Peg.Lsp.Rpc.maxContentLength`、および生成パーサ（`CalcSample.hs`）と `peg-runtime` の実行は、ネイティブ既定 `8 MiB` スタックおよび `wasm32-wasip1`（`wasmtime` 既定スタック、GHC RTS 非混入）の双方で一致する。
  [ADR 0128](adr/0128-mimoid-deep-thunk-force-stack-sync.md) により、内蔵 `mimoid` は `tett23/mimoid ADR 0157` の深いサンク強制と文字列連結のスタック消費削減（Wasm `build_rt_force` の反復化、`Force(LetThunk)` 簡約、飽和 `Prelude.seq` の直接降下、ならびに `Data.Text` と `Prelude.lengthFrom` の正格反復化）を含み、`Peg.Codegen.generateFromSource`（`1,697` バイト）および `Peg.Codegen.Rust.generateRustFromSource`（`58,349` バイト）もネイティブ既定 `8 MiB` スタックおよび `wasmtime` 既定スタック（`--wasm max-wasm-stack` 指定なし）で通過して出力が一致する。
  [ADR 0126](adr/0126-mimoid-macho-data-segment-and-stack-sync.md) により、内蔵 `mimoid` は `tett23/mimoid ADR 0155` の Mach-O `__DATA` / `__DATA_CONST` 動的セグメントサイズ化（`__data` が `16,384` バイトを超える実行形式でも `dyld` 境界エラーを起こさない）および大規模モジュール向けの `64 MiB` コンパイルワーカースタック確保（既定 `8 MiB` スレッドから `emet build` を呼んでもスタックオーバーフローを起こさない）を含む。
  [ADR 0124](adr/0124-mimoid-traverse-pair-functor-and-map-helpers-sync.md) により、内蔵 `mimoid-hs` は `tett23/mimoid ADR 0153` が補完した `Prelude.traverse`（`Foldable` / `Traversable` を含む）、`Functor ((,) a)`、`Data.Map` の `Functor` / `Foldable` / `Traversable` / `mapMaybe` / `Data.Map.Strict.(!)`、および `Data.Text.map` に対応する。
  [ADR 0123](adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md) により、内蔵 `mimoid-hs` は 4..15 要素タプルの `Eq`/`Ord` インスタンスと Haskell の ASCII 制御名エスケープ（`'\DEL'` 等）に対応し、`mcore-ir v2` と `src/haskell_import.rs` は `tett23/mimoid ADR 0144` の `MCORE_BIN_FLAG_HOST_CALL_V2`（`0x0080`、既知フラグマスク `0x00FF`）および `FrontendExpr::HostCall`（タグ `33`）に対応する。さらに `collect_haskell_dep_sources` は対象ディレクトリ直下の `.cabal` に無名メイン `library` スタンザが存在する場合に限り `hs-source-dirs`（省略時は `.`）配下へ `.hs` 収集（`provider` と `overlay` の双方）を制限する（不正な `hs-source-dirs` は `E03006` で拒否し、`default-extensions` / `default-language` の検証範囲は維持する）。
  [ADR 0121](adr/0121-mimoid-scanl-overloaded-strings-patterns-and-hs-diag.md) により、内蔵 `mimoid-hs` は `Prelude.scanl`、`scanl1`、`scanr`、および `scanr1` と、`OverloadedStrings` 有効時の文字列リテラルパターン（`Text`、`ByteString`、`String` の関数 LHS、`case`、およびリスト内包表記生成器）に対応する。
  また、複数ファイルの Haskell 依存のコンパイル失敗時は、`attribute_hs_compile_error` により `with_source_path` プレフィックス、メッセージ内のモジュール名（`import cycle through module`、重複 `module`、一意な `unknown module` のインポート元）、または失敗時限定の依存順二分探索と閉包走査（`matches_original_error` により元エラーの診断シグネチャと一致するエラーのみを帰属先とみなす）で実際の失敗ファイルの `rel_path` へ `E03006` を帰属させる（いずれでも特定できない場合のみ `modules[0].rel_path` へフォールバックする）。
  複数モジュールの `HaskellInterface` 収集では、`module_import_closure` で各エントリモジュールの推移的インポート閉包だけを切り出して `compile_program_with_parser_and_options` へ渡し、無関係なモジュールを含む全体回転再コンパイル（`O(N^2)`）を避ける。
  [ADR 0120](adr/0120-native-host-dispatch-bs-io-and-hs-std-is-lib.md) により、`System.Directory` の `doesFileExist` および `pathIsSymbolicLink` と `Data.ByteString` の `readFile`、`hGetSome`、および `hPut`（および `System.IO.stdin`）を含むモジュールはスタンドアロンネイティブ `EmitKind::Exe` でもホストディスパッチを通じてトラップなく実行でき、Unix 上で `emet build` が実行形式（`EmitKind::Exe` またはネイティブターゲットの `EmitKind::Auto`）をファイルへ書き出すときは `0o755` の実行権限を付与する（`wasm` / `obj` / `staticlib` / `sharedlib` / `mcore-ir` および標準出力 `--output -` では権限を変更しない）。
  `hs::` 標準モジュールは `compile_base_library_module_with_parser_and_options` 経由で `is_lib: true` としてコンパイルするため `hs::System::Directory` を `prim'` 予約名エラーなしで直接インポートでき（ただし `Prelude.IO` を返す `doesFileExist` 等の Emet 境界越えの明示参照は [ADR 0115](adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md) に従い `E03006` で拒否する）、ユーザー提供の `lang = "haskell"` モジュールは引き続き `is_lib: false` のため `prim'` 予約名を `E03006` で拒否する。
  `wasm32-wasip1` の実行形式では、入口から届くホスト効果が標準入出力の `rt_putstr`、`rt_hput_bytes`、`rt_hget_some_into`、`rt_hclose`、`rt_hcheck`、`rt_hwait`、`rt_handle_encoding`、`rt_handle_set_encoding`、および引数、環境変数、待ちの `rt_arg_into`、`rt_env_into`、`rt_thread_delay` の範囲に収まれば、WASI で実行し、`golem_host` を読み込まない（[ADR 0175](adr/0175-write-haskell-output-through-wasi.md)）。
  入口には `main` と公開関数を含める。公開関数は wasm の export に残り、呼び出し側が実行できるためである。
  ホスト効果に到達しない純粋な `wasm32-wasip1` の成果物も、`golem_host` を読み込まない。
  ファイルの `rt_does_file_exist`、`rt_path_is_symlink`、`rt_file_size`、`rt_read_file_into`、またはほかのホスト効果に届く場合は、すべての効果について従来の `golem_host` 契約を維持する。呼び出し側ホストは `tett23/mimoid ADR 0137` と `ADR 0140` の戻り値規約に従って関数を供給する。Wasm32 ハーネスは OS ファイルシステムを許可せず、`rt_file_size` と `rt_read_file_into` は `-3n`、`rt_hget_some_into` は `fd == 0` で `0n`、`rt_hput_bytes` は `stdout` と `stderr` へ出力して `0n` を返す。Emet は、黙って成功を偽装するフォールバックスタブを置かない。
  埋め込み API と `wasm32-unknown-unknown` は、呼び出し側ホストが `golem_host` を供給する従来の契約を維持する。
  一方で `mCore` から `mSSA` への VM 経路（`compile_and_run_compiled`）は差動検証と `Rat` 評価用に維持し、`LetRec` などの VM 未対応要素は構造化エラーで明示的に失敗させ、65537 語以上の整数（`E09001`）、`Rat` リテラル（`E09002`）、未解決レコードフィールド（`E09003`）、不正ヘッダおよび旧 JSON（`E09004`）、途中切れ EOF と余剰バイト（`E09005`）、範囲外文字列索引と未知または v1 不正タグ（`E09006`）、ネスト深度 `4096` 超過（`E09007`）、ならびにモジュール構造不整合や空名・重複 `LetRec` 束縛（`E09008`）は専用診断コードで拒否する。
- **形式検証**：有限入力に対するコンパイラ変換および最適化パスの停止性モデル（`formal/Termination.lean`）、ロスレス CST フォーマッタの連続空行圧縮と 2 スペース字下げと効果行整列の停止性および冪等性モデル（`formal/Fmt.lean`、[ADR 0019](adr/0019-lossless-cst-formatter-and-layout-completion.md)）、LSP の UTF-8 と UTF-16 位置変換の境界と単調性と往復対応モデル（`formal/LspUtf16.lean`、[ADR 0021](adr/0021-lsp-full-features-workspace-and-utf16.md)）、バイナリ `mcore-ir v1/v2` の ZigZag 往復単射と有界 unsigned LEB128 往復と `HandlerKind` 分類の網羅性および一意性と v2 ヘッダフラグ境界（マスク `255`、`0x00FF`）と `HostCall` フラグ条件（`0x0080`、`validHostCallFlag`）および `ValType`（`v1`: `0..=3`、`v2`: `0..=8`）/`PrimOp`/`InlineHint` タグ境界と 64 ワード上限定理と拡張式（タグ `0..=33`、`LetRec` 含む）深さ `4096` 上限停止性モデル（`formal/McoreIr.lean`、[ADR 0016](adr/0016-emit-binary-mcore-ir.md)、[ADR 0017](adr/0017-full-language-mcore-ir-lowering-and-package-build.md)、[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0109](adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)、[ADR 0113](adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)、[ADR 0123](adr/0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)、[ADR 0130](adr/0130-sync-mcore-ir-lean-model-and-specs-for-host-call.md)）、RFC 8949 最短ヘッダ符号化の往復一意性と深度上限 `256` 停止性モデル（`formal/Cbor.lean`、[ADR 0018](adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md)）、正規化パス封じ込めと深度ガス付きパーサ停止性モデル（`formal/PathContainment.lean`、[ADR 0009](adr/0009-sandbox-path-containment-and-recursion-bounds.md)）、インメモリ ELF64 vDSO 境界と検査付き時刻演算モデル（`formal/VdsoAndSyscall.lean`、[ADR 0010](adr/0010-linux-syscall-vdso-and-macos-trust.md)）、DNS 圧縮名前復号の停止性および上限モデル（`formal/DnsName.lean`、[ADR 0011](adr/0011-dns-resolver-dos-and-spoofing-hardening.md)）、暗号プリミティブの定数時間演算と正規 DER 一意性モデル（`formal/CryptoConstTime.lean`、[ADR 0012](adr/0012-constant-time-crypto-and-kat-vectors.md)）、TLS 1.2/1.3 ハンドシェイクおよび X.509 検証の安全性と停止性モデル（`formal/TlsHandshake.tla`、`formal/X509Verify.lean`、[ADR 0013](adr/0013-tls-x509-security-fixes-and-corpus-verification.md)）、および並列テストスケジューラとチャンク結合とワークスティーリングとタイムアウトおよび状態機械出力照合の安全性仕様（`formal/TestScheduler.tla`、`formal/TestTimeoutAndModel.tla`、[ADR 0014](adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md)、[ADR 0094](adr/0094-test-runner-chunking-and-work-stealing-bounds.md)）を定義し、Lean 4 および TLA+ による完全証明へ接続する（[formal-verification-models.md](research/formal-verification-models.md)）。
`lean-toolchain`（`leanprover/lean4:v4.7.0`）、`rust-toolchain.toml`（`1.100.0`、`rustfmt` および `clippy` 固定）、および各 `.tla` 仕様に対応する有界モデル設定（`formal/TestScheduler.cfg`、`formal/TestTimeoutAndModel.cfg`、`formal/TlsHandshake.cfg` 等）を配置し、[.github/workflows/formal.yml](../.github/workflows/formal.yml) によってプルリクエスト（`docs_only=true` を除く）、夜間スケジュール（`0 18 * * *`）、および手動実行（`workflow_dispatch`）で `sorry` / `admit` 不在検査、Lean 4 型検査、および `tlc2.TLC` モデル検査を実行する（[ADR 0015](adr/0015-ci-formal-verification-and-nightly-issues.md)）。
`formal.yml` 自身は Issue を書かず、`issues: write` の権限を持たない。
夜間スケジュール実行と手動実行で失敗したジョブは、報告のワークフローが、題 `定期の CI の失敗: formal.yml/<ジョブの名前>` の `ci-failure` の Issue にする（「性能予算と CI 運用」の節、[ADR 0083](adr/0083-report-scheduled-ci-failures-in-issues.md)、[dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md)）。

[ADR 0048](adr/0048-check-inductive-contracts.md) の帰納的契約検査は、型検査済みの純粋関数を自然数上の数学的モデルに写す試作である。
対象の関数は、零と単項の後者だけで構成する再帰データ型を引数と戻り値に持つ。
先頭引数を零と後者に分け、自己再帰は後者の枝で先頭引数を直前の自然数に置き換え、残りの引数を保つ場合に限る。

Rust の内部 API は、対象の関数名、命題、証明木を受け取り、等号、含意、全称量化と自然数の帰納法の規則を再検査する。
モデルについて証明が成立すると、抽出した定義と命題を返す。
証明が成立しない場合は、穴の位置を並べた未解決、最初の規則違反と位置を示す無効、またはソース位置を示す対象外を返す。
検査結果の有効範囲はモデル内に限り、通常のコンパイル、最適化、言語のテスト判定からは独立している。
- **エフェクトの下げかたと Perceus 再利用最適化**：`handle`、`perform`、`resume` は `mCore` の最適化で変えずに `mcore-ir` へ出し、mimoid が下げる。`mcore-ir` の操作の名前は `<エフェクト>.<操作>` とし、ホストのエフェクトの操作だけは宣言どおりの名前にする。二つのホストのエフェクトが同じ名前の操作を持つときは、ホストの操作にもエフェクトの名前を付ける。mSSA VM は `handle` と `perform` を `E04001` で拒む。`--emit mcore-ir` に `--dump-mssa` を付けたとき、`handle` か `perform` を含むプログラムでは mSSA を表示せず、標準エラーに案内を一行出し、`.mcor` と終了コードは変えない（[ADR 0161](adr/0161-leave-effect-handlers-to-mimoid.md)）。`mssa` パイプラインは、Perceus 参照カウント、drop-reuse 再利用（`DropReuse` / `AllocConReuse`）、および非脱出局所割当（`AllocLocal`）を備える（[ADR 0088](adr/0088-evidence-passing-effects-and-perceus-reuse.md)）。

## 診断コードと CLI

単一バイナリ `emet` の配下に 9 つの主要サブコマンドを備え、すべての診断は前述の診断三原則（1 つの原因に 1 つのコード、diagnostics の決定性、一括収集）に従う（[ADR 0005](adr/0005-diagnostic-principles-and-explain.md)、[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)）。

### 診断コードと出力規約

- **コード書式**：診断コードは `tett23/golem` とほぼ同じ `E` と 5 桁の数字（`^E[0-9]{5}$`、例：`E01001`）とし、先頭 2 桁のカテゴリ番号を下表のとおり割り当てる（[ADR 0093](adr/0093-diagnostic-code-prefix-allocation.md)）。
  `DiagnosticRegistry::from_entries` は割当済み帯域（`01`、`02`、`03`、`04`、`07`、`08`、`09`）以外の未割当または予約帯域（`00`、`05`、`06`、`10` から `99`）のコードを拒否する。
- **出力先分離と形式**：生成成果物、整形結果、および `explain` 本文は標準出力へ出力し、すべての診断メッセージは標準エラー出力へ出力する。
`--format human` はスパン下線と修正ヒント付きで表示し（非 TTY および `NO_COLOR` 環境下では ANSI 色なし）、`--format json` は UTF-8 バイト範囲 `[start, end)` を持つ JSON Lines を出力する。
- **共通終了コード**：`0` は成功、`1` はコンパイル、型、エフェクト、網羅性、lint、テスト、未整形検出、および評価時のエラー、`2` は CLI 引数誤り、`explain` の未知または不正コード、および構成解決エラーを表す。

診断コードの先頭 2 桁カテゴリ割当は次のとおりである（[ADR 0093](adr/0093-diagnostic-code-prefix-allocation.md)）。

| 先頭 2 桁 | 状態 | 対象領域 | 現行コード例 |
| --- | --- | --- | --- |
| `00` | 予約（登録禁止） | 内部フォールバック用プレースホルダ専用（`BUILTIN_ENTRIES` 登録不可） | `E00000` |
| `01` | 割当済み | 字句、構文、CST、パーサバックエンド、プラグマ禁止 | `E01001` から `E01015` |
| `02` | 割当済み | スコープ、型検査、パターン、カインド、精製型、QTT、型クラス | `E02101` から `E02128` |
| `03` | 割当済み | モジュール依存、`emet.toml`、可視性、`import` 解決 | `E03001` から `E03012` |
| `04` | 割当済み | Algebraic Effect、評価器、実行時制限、ホストエフェクト方針 | `E04001` から `E04110` |
| `05` | 予約（未使用） | 歴史的 Golem 能力要求帯域として欠番予約 | なし |
| `06` | 予約（未使用） | 歴史的 Golem `.gm` 宣言帯域として欠番予約 | なし |
| `07` | 割当済み | 静的解析およびリンタ診断（`E07100` は誤り、ほかは警告） | `E07100` から `E07103` |
| `08` | 割当済み | 統合テストライブラリおよび `emet test` ランナー | `E08001` から `E08007` |
| `09` | 割当済み | `mcore-ir`、ターゲットと `--emit` 整合、リンカ、将来 FFI | `E09001` から `E09014` |
| `10` から `99` | 予約（将来拡張） | 将来独立カテゴリ追加用の予約帯域 | なし |

### サブコマンド一覧

| サブコマンド | 役割 | 主な仕様と参照 ADR |
| --- | --- | --- |
| `emet build` | WebAssembly、ネイティブ実行形式、ライブラリ、または `.mcore` へビルドする | `emet.toml` 起点解決、`-o`（`-` で標準出力）、`--emit <auto\|wasm\|mcore-ir\|exe\|obj\|staticlib\|sharedlib>`、`--target`、`--concurrency <single-thread\|multi-thread>`（既定 `single-thread`）、内蔵 `mimoid` クレート、任意オーバーライド `--mimoid`（`MIMOID` 環境変数）および `--emetc` / `--emetc-mcore-ir`、`--link-mcor <PATH>`、`--no-opt`、`--dump-mcore`、`--dump-mssa`、`--stats`、`--profile`、`--profile-json`、`--format`、`OnceLock` 固定マップ共有と単一走査インプレース最適化（[ADR 0002](adr/0002-project-manifest-and-module-resolution.md), [ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md), [ADR 0016](adr/0016-emit-binary-mcore-ir.md), [ADR 0017](adr/0017-full-language-mcore-ir-lowering-and-package-build.md), [ADR 0023](adr/0023-builtin-package-wasm-build-and-target-boundaries.md), [ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md), [ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md), [ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md), [ADR 0040](adr/0040-frontend-formatter-eval-and-lsp-optimizations.md), [ADR 0098](adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md)） |
| `emet check` | 成果物を出力せずにコンパイル可否を検査する | 単一 `.emet` または `emet.toml` プロジェクト（省略時 `.`）に対して型、効果、およびパターンの検査、`mCore` 降下（`--no-opt` 時は最適化省略）、および `mcore-ir` 降下までを実行し、`mimoid` コード生成とファイル出力は行わない。`--target`（既定 `wasm32-unknown-unknown`）、`--emit`（既定 `auto`）、`--stdlib`、`--no-opt`、および `--format human\|json`（既定 `human`）を受け付け、成功 `0`、コンパイルまたはターゲット不整合の診断 `1`、引数誤りまたは入力不在 `2` で終了する（[ADR 0101](adr/0101-add-check-subcommand.md)） |
| `emet test` | 統合テストスイートと `-- >>>` ドキュメントテストを並列実行する | `emet check` と同じ規則の `import` 解決、バイナリ履歴最適化、`--profile`、`--profile-json`（[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md), [ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md), [ADR 0145](adr/0145-resolve-project-modules-in-emet-test.md)） |
| `emet test timings` | `target/emet/test-timings.bin` を人間可読または JSON で出力する | `--timings-file`, `--format human\|json`（[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)） |
| `emet repl` | 対話的評価環境を起動する | 端末プロンプト、`--import-root`（未指定時は `emet.toml` ルートまたは作業ディレクトリ）解決、`--allow-effect <EFFECT>`（既定純粋で未許可時 `E04001`）、`--profile`、`--profile-json`、シグネチャ付き複数行宣言の空行および EOF 確定、Tab 補完（`complete_repl_input`）、`:type`/`:help`/`:reset`/`:quit`、パイプ単一行出力、および計量制限（[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md), [ADR 0022](adr/0022-repl-completion-imports-and-missing-host-effects.md), [ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md)） |
| `emet lint` | 静的解析を行い診断を報告する | `emet.toml` 自動検出によるパッケージ横断検査、レキシカルスコープ解決（`E07101`, `E07102`）、未使用プライベート宣言（`E07103`）、`--deny warnings`、`--no-notices`、`--profile`、`--profile-json`、`--format human\|json`（[ADR 0005](adr/0005-diagnostic-principles-and-explain.md), [ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md), [ADR 0020](adr/0020-scope-resolved-linter-and-package-analysis.md), [ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md)） |
| `emet fmt` | ソースと `CstNode` を損失なく整形し `--check` で差分を検査する | 構文木のトークンから得た非欠落字句（[ADR 0063](adr/0063-parse-sources-with-peg-hs.md)）および `SepNl`/`Nl` 判定、修飾子 `::` と空の取り込み `import M ()` および `import "<path>" ()` の単一スペース整形、名前を選ぶ `import M::{a, b}` の波括弧の内側に空白を入れない整形（[ADR 0140](adr/0140-keep-import-lists-tight-and-check-example-formatting.md)）、ブロック `{`/`}` とガード `\|` の構造改行（空 `{}` とレコードを除く）、`case` 字下げ解除、`type` 別名含む効果行整列、`parse_module` と正規化トークン列および正規化 AST による出力自己検証（`formatted == normalized` 時の検証短絡と変更時の既存トークン再利用）、冪等性、`--profile`、`--profile-json`（[ADR 0001](adr/0001-language-core-syntax-and-evaluation.md), [ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md), [ADR 0019](adr/0019-lossless-cst-formatter-and-layout-completion.md), [ADR 0028](adr/0028-empty-import-syntax-and-semantics.md), [ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md), [ADR 0040](adr/0040-frontend-formatter-eval-and-lsp-optimizations.md)） |
| `emet lsp` | Language Server Protocol サーバーを起動する | `--stdio` JSON-RPC 2.0、`--profile`、`--profile-json`、`positionEncoding: "utf-16"`、増分 `textDocumentSync: 2`、`parsedPrefix` 部分復旧、`emet.toml` オーバーレイ、`semanticTokens/full`（現行リビジョンキャッシュ）、階層 `documentSymbol`、`formatting`、`completion`、`hover`、`definition`、`typeDefinition`、`references`、`prepareRename` とスコープ対応 `rename`、`codeAction`、および局所の束縛の型の `inlayHint`（[Emet ADR 0080](adr/0080-inlay-type-hints-for-local-binders.md)）（[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md), [ADR 0021](adr/0021-lsp-full-features-workspace-and-utf16.md), [ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md), [ADR 0040](adr/0040-frontend-formatter-eval-and-lsp-optimizations.md)） |
| `emet explain [<CODE>...]` | 診断コードの一覧または詳細解説を表示する | 引数なし一覧、重複排除、未知および不正コード時終了コード 2（[ADR 0005](adr/0005-diagnostic-principles-and-explain.md)） |
| `emet help [<SUBCOMMAND>...] [--human \| --ai]` | 全体またはネストを含むサブコマンドのヘルプを人間向けまたは JSON で表示する | 引数なし起動時および `emet --help` の `AI Help:` 案内、`--human`（既定、`emet <subcommand> --help` と同価）と `--ai` 排他、`--ai` による `HelpAiDocument` JSON 出力（[ADR 0006](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md), [ADR 0107](adr/0107-cli-help-human-and-ai-json.md)） |

### 静的リンタ規則とパッケージ横断検査

`emet lint` は、`src/scope.rs` のレキシカルスコープ解決器（`resolve_module_scope`）を用いて、シャドーイングを含む局所束縛とモジュール間の公開シンボル参照を厳密に追跡する（[ADR 0020](adr/0020-scope-resolved-linter-and-package-analysis.md)）。
選ばれない枝（`E07100`）は警告でなく誤りなので、`--deny warnings` が無くても終了コードは `1` になる（[ADR 0187](adr/0187-reject-unreachable-branches-and-repeated-pattern-variables.md)）。
未使用 `import` 警告（`E07101`）は `Prelude` および空の取り込み（`import M ()` と `import "<path>" ()`）を除外し、対象モジュールからの非修飾参照または修飾参照が 1 件も解決されない場合にだけ報告する（[ADR 0028](adr/0028-empty-import-syntax-and-semantics.md)）。
`E07101` は、そのファイルのドキュメントテストの入力のうち、解析できるものでの参照も数える（[ADR 0139](adr/0139-count-doctest-uses-in-unused-lints.md)）。
未使用パターンおよび仮引数警告（`E07102`）は `_` 始まりを除外し、レキシカルな束縛 `BinderId` 単位で参照が 0 件の束縛だけを報告する。
未使用プライベート最上位宣言警告（`E07103`）は `pub` および限定公開、`main`、ならびに `test_tree_binding_names` に含まれるテスト宣言を除外し、他宣言から参照されない関数、データ型（構築子とフィールドを含む）、型別名、型クラス、およびエフェクトへ報告する。
`E07103` も、そのファイルのドキュメントテストの入力のうち、解析できるものでの参照を数える（[ADR 0139](adr/0139-count-doctest-uses-in-unused-lints.md)）。
引数省略（`.`）またはディレクトリ指定時に `emet.toml` を検出した場合はプロジェクト全体をトポロジカル順に型検査およびリンタ検査し、`E02113`、`E03001`、`E03002`、`E02109`、および `E07100` から `E07103` を決定論的順で報告する。

### Language Server Protocol（`emet lsp`）

`emet lsp --stdio` は `positionEncoding: "utf-16"`（`utf8_offset_to_lsp_pos` と `lsp_pos_to_utf8_offset`）、`openClose: true` と `change: 2` と `save: true` の増分同期、大文字小文字非依存の `Content-Length` 解析（上限 `16 MiB`）、および不正 JSON に対する `-32700` 応答を提供する（[ADR 0021](adr/0021-lsp-full-features-workspace-and-utf16.md)）。
`emet.toml` 配下では開いているバッファ群をディスク上のモジュールと `std::*` に重ね合わせて解析し、現在バッファおよび影響を受ける開バッファへ `textDocument/publishDiagnostics` を配信する。
構文エラーを含む編集中バッファでもコメントおよび文字列中の括弧に阻害されない `parsedPrefix` 復旧を行い、`semanticTokens/full`、階層 `documentSymbol`（`TypeSig` と `FunEq` の統合、`where` 子要素、`Struct` と `Enum` の区別、識別子 `selectionRange`）、`definition`、および `completion` を返す。
`completion` は、標準ライブラリのモジュール名に続く `List.` や `List::` の後ろに、`import` の有無によらず、そのモジュールの公開の関数と、そのファイルで使える構築子を型つきで返す。同じ名前の利用者のモジュールを取り込んだファイルでは、`.` の後ろに標準ライブラリの名前を出さない。
`hover` は、標準ライブラリの関数と構築子の修飾名（`List.length`、`Maybe.Just`）に型を表示し、`definition` は、ファイルを持たないこれらの名前に `null` を返す。
`hover` による局所変数と `where` 束縛と推論型表示および `typeDefinition` ジャンプは、現行バッファと `last_checked_text` が一致するときだけ `TypeCheckArtifacts` を参照し、古いスナップショット上での推測返却を行わない。
`prepareRename` と `rename` は組み込み名、キーワード、およびリテラルを拒否し、`src/scope.rs` を用いて局所スコープまたはインポート関連モジュール跨ぎの `WorkspaceEdit` を生成し、不正識別子や衝突（`E02104` / `E02108`）を `-32602` で拒否する。
`formatting` は `format_source` へ接続して構文エラー時は編集を返さず、`codeAction` は要求範囲と `context.only` を尊重した上で `E07102` への衝突安全な `_<name>` 置換と `E07101` および `E02109` の行削除を返す（空の取り込み `import M ()` と `import "<path>" ()` は `E07101` クイックフィックス、補完、およびホバーの名前供給元から除外しつつアウトラインとリネームで保持する、[ADR 0028](adr/0028-empty-import-syntax-and-semantics.md)）。
内部表現では、各文書ごとに事前構築した `Utf16LineIndex`（`formal/LspUtf16.lean` と同値な UTF-8 と UTF-16 変換）、遅延構築の無損失字句列 `OnceCell<Vec<LosslessToken>>`、リビジョン単位の意味トークン列キャッシュ `OnceCell<Vec<u32>>`、および親ディレクトリ単位のマニフェスト探索キャッシュを保持し、`ScopeIndex` の開始位置二分探索索引、`OnceLock` 共有の標準型環境基盤、最上位の要素ごとの解析の使い回し（[Emet ADR 0072](adr/0072-reuse-parses-of-top-level-declarations-in-the-language-server.md)）、および非ワークスペース経路の重複 `resolve_module_scope` 排除によって、`didChange`、`semanticTokens/full`、`hover`、および `completion` の応答中央値をすべて `16` ms 以下へ保つ（[ADR 0030](adr/0030-lsp-and-ci-performance-budgets.md)、[ADR 0040](adr/0040-frontend-formatter-eval-and-lsp-optimizations.md)）。

言語サーバーは、初期化の応答で `inlayHintProvider: true` を示し、`textDocument/inlayHint` に局所の束縛の推論した型を返す（[Emet ADR 0080](adr/0080-inlay-type-hints-for-local-binders.md)）。
ヒントを出す束縛は構文木を歩いて決め、シグネチャを持たない `where` の束縛の名前（名前が複数の等式を持つときは最初の等式の名前だけ）とその等式の引数のパターンの変数、および `case` の選択肢とハンドラのパターンの変数の三種類とする。
最上位の宣言とインスタンスのメソッドの等式の引数、シグネチャを持つ `where` の束縛とその等式の引数、型の変数、および篩の変数には出さない。
ヒントの位置は、パターンの変数では変数の終わり、`where` の束縛の名前では項目の先頭の名前（`lazy` の後）の終わりとし、型は記録済みの `local_types` から、パターンの変数では変数の範囲を、`where` の束縛では等式の項目の範囲を鍵にして引く。型が無い束縛には出さない。
ヒントは `label` が `:: ` と `format_ty_for_hover` の型の文字列、`kind` が `1`（`Type`）、`paddingLeft` が `true` であり、ラベルが Unicode のスカラー値で `40` 字を超えるときは `40` 字で切って `…` を付け、切る前のラベルを `tooltip` に入れる。
応答は、要求の範囲（両端を含む）に UTF-16 の位置が入るヒントを位置の順に並べた配列である。
構文エラーのある版と、現行バッファが `last_checked_text` と一致しない版では、ホバーの局所の型と同じく空の配列を返す。
応答時間は予算に含めず、`scripts/bench/lsp-budget.sh inlayHint` で測って `docs/benchmarks/` に記録する。

言語サーバーは、文書の更新で、変わっていない最上位の要素の解析の結果を使い回す（[Emet ADR 0072](adr/0072-reuse-parses-of-top-level-declarations-in-the-language-server.md)）。
文書ごとに、前の版の解析の結果を要素の表（`src/reparse.rs` の `ElementTable`）として持つ。
要素の表は `Module` の直下の子を、`Item`（`TopDecl` とその `DeclEnd`、または `BadDecl`）と、その間の区切りの並びに分けたもので、要素ごとにバイトの範囲と構文エラーを持つ。
更新の後の全文と前の版の全文の共通の先頭と共通の末尾を除いた範囲を変わった範囲とし、`contentChanges` の範囲には頼らない。
変わった範囲と重なるか接する `Item`（無いときは直前の `Item`）に、前の `Item` を一つと後ろの `Item`（錨）を一つ足した範囲のテキストを、文書の全体と同じ手段と規則 `Module` で解析する。
結果の根が `Module` で、どの構文エラーもラベルを持ち、結果の最後の `Item` が錨と同じテキスト、種類、形の部分木であるときだけ、結果を使う。
文書の終わりを含む範囲には錨が無く、錨の判定をしない。
判定に失敗するたびに範囲の前と後ろに `Item` を一つずつ足し、範囲の解析が 3 回失敗したら文書の全体を 1 回解析する。
使い回す要素のうち変わった範囲より後ろのものは、`offset` だけを長さの差だけずらし、行と列はずらさない。
環境変数 `EMET_LSP_REPARSE_CHECK=1` のとき、言語サーバーは使い回しの結果を文書の全体の解析の結果と比べ、違えば標準エラーに両方の要約を書いて全体の解析の結果を使う。
CLI（`emet check`、`emet build` など）の解析は使い回さない。
`emet.toml` 配下の文書では、ワークスペースの検査（`lint_project_with_provider_and_overlay`）が、開いているバッファのテキストを改めて解析する。

構文エラーのある文書では、構文木と構文エラーから作った診断を全体について報告し、型検査には先頭部分の `Module` を使う（[Emet ADR 0072](adr/0072-reuse-parses-of-top-level-declarations-in-the-language-server.md)）。
先頭部分は、最初のエラーの診断か構文エラーを含む要素より前の要素だけで組み立てた構文木であり、構文エラーを渡さずに `cst_to_module` で `Module` に変える。
先頭部分を作るときに、解析は走らない。

構文エラーのある文書でも、言語サーバーは、文書の全体の構文木のうち誤りの節を含まない `TopDecl` のすべてを、文書のシンボル、意味のトークン、名前の解決、補完に使う（[Emet ADR 0075](adr/0075-use-declarations-after-syntax-errors-in-the-language-server.md)）。
これらの `TopDecl` を `cst_to_recovered_module` で変換した `Module` を、回復した `Module`（`ParsedPrefix` の `recovered`）と呼ぶ。
回復した `Module` は、構文木の順に宣言を並べ、範囲は文書の全体のテキストに対するものである。
構文エラーの無い文書では、回復した `Module` は先頭部分の `Module` と等しい。
構文木の根が誤りの節の文書では、回復した `Module` は空である（[ADR 0074](adr/0074-keep-syntax-recovery-from-failing-the-whole-module.md) の文法では、根は常に `Module` である）。
`documentSymbol` は回復した `Module` の宣言から作る。
文書のスコープは、文書の全体のテキストと回復した `Module` から解決し、`hover`、`definition`、`references`、`prepareRename`、`rename` はこのスコープを使う。
`semanticTokens/full` は、文書の全体の字句と、回復した `Module` と、そのスコープから作る。
`completion` は、構文エラーのある文書でも解析し直さず、回復した `Module` とそのスコープから候補を作る。
型検査の範囲は先頭部分の `Module` のままとし、構文エラーより後ろの宣言の型の誤りは報告しない。
`hover` の局所の型は、構文エラーの無い版でだけ返す。
ワークスペースの検査に渡す重ね書きは、構文エラーのある文書では先頭部分のテキスト（先頭部分が空なら文書の全体）である。

## 標準ライブラリと独立ランタイム基盤

標準ライブラリは、API 層（Haskell 準拠）と低水準ランタイム層（Go 標準ライブラリ準拠の libc 非依存および OpenSSL 非依存）の二層で構成する（[ADR 0007](adr/0007-standard-library-and-independent-runtime.md)）。

- **言語側標準ライブラリ**：`Prelude`、基礎となる 19 の標準型クラス（`Eq`, `Ord`, `Show`, `Read`, `Enum`, `Bounded`, `Num`, `Real`, `Integral`, `Fractional`, `RealFrac`, `Semigroup`, `Monoid`, `Functor`, `Applicative`, `Monad`, `MonadFail`, `Foldable`, `Traversable`）、データおよび数値モジュール（`List`, `NonEmpty`, `Char`, `String`, `Symbol`, `Bytes`, `ByteString`, `ByteString.Char8`, `Text`, `Text.Encoding`, `Map`, `Set`, `Maybe`, `Either`, `Function`, `Tuple`, `Int`, `Word`, `Bits`, `Ratio`）、エフェクトモジュール（`File`, `Dir`, `Path`, `Env`, `Exit`, `Timeout`, `Process`, `Time`, `Net`, `Console`, `Clock`）、ならびにテストモジュール群（`Test` 配下 8 モジュール）を含む全 70 モジュールを `stdlib/` 配下の `.emet` ファイル群として実装する（[ADR 0007](adr/0007-standard-library-and-independent-runtime.md)、[ADR 0031](adr/0031-complete-stdlib-and-unreserve-golem-types.md)）。
  これらは `include_str!` と `OnceLock` による静的解析済みキャッシュとしてバイナリへ埋め込み、起動時の外部 `stdlib/` ディレクトリ配置を不要としつつ `MemorySourceProvider` からの参照解決および `mcore-ir` 降下を提供する。
  また、`Int8` から `Int64`、および `Word8` から `Word64` の固定幅整数演算とビット演算と有理数演算を備える一方、正格評価に合わせた設計として `Floating`、`RealFloat`、`IO`、および `unsafePerformIO` は含めない。

  固定幅の型（`Int8` から `Int64`、64 ビットの符号の無い整数の `Word`、`Word8` から `Word64`）の値は、いつもその型の範囲に入る（[ADR 0144](adr/0144-lower-int-and-nat-to-exact-integers.md)）。
  `+`、`-`、`*`、`**`、符号の反転、`div`、`quot`、`gcd`、`lcm`、`abs`、`negate`、`subtract`、`succ`、`pred`、`toEnum` の結果が範囲に入らなければ、評価器と mSSA VM は `E04109` で、ネイティブと wasm の実行形式は `mimoid: runtime error 12: fixed-width integer overflow` と終了コード `70` で止まる。
  `Sum` と `Product` の `append` も、中の型が固定幅なら同じ計算とし、`mconcat`、`foldMap`、`Writer`、`deriving ... via` を通しても、範囲に入らなければ止まる。
  `Int.toInt8` や `Word.toWord8` などの変換と、`Int.add8` や `Word.add8` などの関数も、引数か結果が範囲に入らなければ同じ失敗で止まる。
  Haskell では、`div` と `quot` のほかのこれらの計算は折り返し、`fromIntegral` は下位の桁を取る。
  あふれは演算ごとに調べるので、`Word8` の `5 - 10 + 10` は `5 - 10` で止まる。
  最小値を `-1` で割った剰余は `0` であり、`enumFromTo` と `enumFromThenTo` は列に入らない次の値が範囲の外でも止まらない。
  固定幅の型の `/` は、結果が有理数になるので `E02101` とし、help に `div` と `quot` を示す。

  固定幅の値と `Nat` の値を混ぜた算術と比較は、両辺を正確な整数で計算し、結果だけを型の範囲と比べる。
  `Nat` の式を、関数の引数、結果、束縛、およびリスト、タプル、構築子の式の要素として固定幅の型の位置に書いたときは、値が範囲に入らなければ止まる。
  `List Nat` の変数を `List Int8` として使うような、値の中の `Nat` の変換は `E02101` で拒むので、`List.map Int.toInt8 xs` のように要素ごとに変換する。
  ホストが渡した固定幅の値も、同じ範囲の検査を受ける。
  型検査器は、演算、数のリテラル、数のパターンの位置ごとに相手の型を記録する。型変数の値を計算する関数には、型クラス制約が無くても、呼び出しの位置の型を渡す。

  ネイティブと wasm では、`Int` と `Nat` の値は mimoid の正確な整数とし、固定幅の型の値はその型の生の値とする（[ADR 0144](adr/0144-lower-int-and-nat-to-exact-integers.md)）。
  正確な整数は、63 ビットに入る値では印の付いた即値になり、ほかの値ではヒープに置かれる。演算は、即値どうしなら 64 ビットの命令で計算し、ほかは mimoid の多倍長の計算を呼ぶ（[ADR 0158](adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md)）。
  `div` と `mod` は、`0` の方向に丸めた商と剰余を、剰余が `0` 以上になるように直して求める。
  mCore の `Prim` は、相手の型の種別（`Int` と `Nat`、固定幅、`Rat`、ほかの型、未決定）を持つ。
  本体が型変数の値の比較か算術を含む関数は、`where` の関数も含めて、呼び出しの型の種別ごとに複製する。種別が決まらない演算が使われる関数に残れば、ビルドを `E09008` で拒む。`Rat` の演算と `/` は `E09002` で拒む。
  ネイティブと wasm が計算する整数の関数は、`div`、`mod`、`quot`、`rem`、`show`、`readInt`、`Int` と `Nat` の `Read.read`、`String.fromInt`、`String.fromNat`、固定幅の定数、変換、関数、折り返す関数、および `Bits` の `bitAnd`、`bitOr`、`bitXor`、`shiftL`、`shiftR`、`unsignedShiftR`、`wrappingShiftL` に限る。ほかの整数の組み込みは、「経路ごとに使えない関数」のとおりビルドで拒む。

  列の長さ、添字、バイト、文字の番号は、`Int` と `Nat` に出会う場所で変換する。
  個数と添字は 64 ビットの範囲の端に丸め、`Text.justifyLeft` などの幅と可変配列の大きさは、64 ビットに入らなければ `runtime error 11` で止まる。
  評価器も個数と添字を同じく丸め、作る列の長さが 64 ビットに入らなければ止まる（`List.replicate` と `Monad.replicateM` は `E04104`、`List.iterateN` と `Text.justifyLeft` などは `E02101`）。
  ホスト効果の引数と、ライブラリが公開する関数の戻り値も、64 ビットに入らなければ同じ失敗で止まり、逆の向きの値は正確な整数にする。リストや組の中の整数は変換しない。
  `Haskell.fromInt` は、64 ビットに入らない値の結果を使うと止まり、`Haskell.toInt` は全ての値を同じ値にする。import した Haskell の中の算術は、Haskell のまま折り返す。
  実行形式の `main` が整数なら、十進の文字列にして出力する。

  `Int`、`Nat`、`Rat` の計算は、結果（`Rat` では約分した後の分子と分母）が `2^32` ビット以下なら、数学の値を返す（[ADR 0158](adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md)）。
  超える計算は、評価器と mSSA VM では `E04104` で止まる。引数から超過が分かるときは、結果の領域を確保しない。評価器と mSSA VM で結果の領域を確保できないときは、`E04110` で止まる。
  `readInt`、`Read.read`、`String.toNat`、`String.toInt`、`ByteString.Char8.readInt` も、書式の正しい数が限りを超えるときは止まる。`Nothing` は、書式が誤っているときと、固定幅の型の範囲に入らないときだけに返す。
  ネイティブと wasm では、結果が `2^32` ビットを超える計算と負の指数の冪は `runtime error 6` で、`0` での除算は `runtime error 10` で止まる。実行形式の終了コードは `70` である。
  既定の設定で作る単一スレッドの wasm は、メモリーの上限を持たず、上限はホストが決める（[ADR 0169](adr/0169-let-hosts-limit-single-threaded-wasm-memory.md)）。ホストが決めなければ、32 ビットの番地で表せる 4 GiB か、ホストの処理系の限りまで使う。
  `wasmtime` では、`wasmtime run -W max-memory-size=67108864 <wasm>` のように、バイト数で限る。
  メモリーが足りないときの止まりかたは二つある。正確な整数の領域を確保できないときは、`runtime error 4` を標準エラー出力に書き、終了コード `70` で終わる。ほかの確保の失敗は、文面を出さずに wasm のトラップで止まる。
  結果を使わない計算は最適化で消えることがあり、そのあふれでは止まらないことがある。

  値がコンパイル時に決まる式が固定幅の型の範囲に入らないとき、`emet check` は `E02128` を出す。
  決まる式は、整数のリテラルとその符号の反転、`Int.maxBound8` などの定数と型の決まる `minBound` と `maxBound`、決まる式どうしの `+`、`-`、`*`、`%`、`**` と符号の反転、および引数が全て決まる式である固定幅の関数の呼び出しに限り、変数、束縛、利用者の関数、条件式、`Bits` の関数の値は追わない。
  途中の値が `2^4096` 以上になる式も追わず、実行のときの検査に任せる。

  折り返す計算は、名前で選ぶ。
  `Int.wrappingAdd8`、`Int.wrappingSub8`、`Int.wrappingMul8` と、`Word` の同じ関数、および 16、32、64 ビットの関数は、数学の結果の下位の桁を返す。
  `Int.wrapToInt8` から `Int.wrapToInt64` と、`Word.wrapToWord8` から `Word.wrapToWord64` は、任意の大きさの `Int` の下位の桁を取る。

  構造を持つ値の比較は、評価器、mSSA VM、ネイティブ、wasm で同じ結果になる（[ADR 0147](adr/0147-compare-structured-values-natively.md)）。

  | 型 | `==` | 順序 |
  | --- | --- | --- |
  | `Int`、`Nat`、固定幅の整数 | 値の一致 | 値の大小 |
  | `Char`、`Bool`、`()` | 値の一致 | 文字の番号の順、`False`、`True` の順、いつも等しい |
  | `String`、`Text`、`Symbol` | UTF-8 のバイト列の一致 | UTF-8 のバイト列の辞書順 |
  | `Bytes`、`ByteString` | バイト列の一致 | バイト列の辞書順 |
  | リスト | 長さと全ての要素の一致 | 辞書順。片方が先頭部分なら、短いほうが小さい |
  | 組 | 全ての要素の一致 | 先頭の要素から順に比べる |
  | データ型、名前の付いたレコード | 構築子と全てのフィールドの一致 | その型での構築子の宣言の順、次にフィールドの順 |
  | `Down a` | 中の値の一致 | 中の値の逆の順 |

  この表は、組み込みの型と、`deriving` で `Eq` か `Ord` を導いた型の比較である。
  ソースに書いたインスタンスを持つ型の値は、そのメソッドで比べる（[ADR 0152](adr/0152-use-instances-in-comparison-operators.md)）。

  - 演算子の `x == y` は `eq x y`、`x /= y` は `neq x y`、`<`、`<=`、`>`、`>=` は `compare x y` と `0` の比較である。
  - リスト、組、`Map`、データ型などの要素とフィールドも、その型のインスタンスで比べる。
  - `List.elem`、`List.sort`、`Map.insert`、`shouldBe` など、`Eq` か `Ord` の制約を持つ標準の関数と、`Map` と `Set` の `append`、`mconcat` も、キーや要素の型のインスタンスで比べる。
  - `deriving ... via T` で導いたインスタンスは、値を `T` の値として比べる。
  - インスタンスに書いていない `neq` は `eq` から、`ordering`、`min`、`max` は `compare` から決まる。
  - パターン照合は、`Eq` と `Ord` のメソッドを呼ばない。

  比べる型にインスタンスが無ければ、型のどこにあっても `E02114` で拒む。関数の値と、署名に制約を書いていない型変数も比べられない。
  使うインスタンスは型だけで決まる。モジュールが自分で宣言した `Eq` や `Ord` という名前のクラスは、演算子に影響しない。ドキュメントテストの式は、値の型の名前からインスタンスを選び、一つに決まらなければ実行時に `E02114` で止まる。
  篩型の検査は、組み込みの数と文字の比較から等式と不等式を導く。書いたインスタンスを持つ型と型変数の比較からは、ほかの等式と不等式を導かない。

  `compare` は `-1`、`0`、`1` を、`ordering` は `LT`、`EQ`、`GT` を返し、`min` と `max` は、等しいときに一つめの引数を返す。
  比較は先頭から進み、要素やフィールドのサンクを、比べる直前に評価する。最初の違いより後ろのサンクは評価しない。`List.sort` や `Map` のような組み込みの中の比較は、要素のサンクを評価しない。
  評価器の演算子とメソッドの比較は、値の入れ子の深さでスタックを使い切らない。ネイティブと wasm では、最後のフィールドのほかの入れ子の深さだけスタックを使い、深さ 2000 までを保証する。

  ネイティブと wasm の比較は、使う型ごとに作る比較関数で計算する。
  比べる型の中に、関数、Haskell の型、`Map`、`Set`、`Array` のように値の形を持たない標準の型、名前の無いレコードがあれば、ビルドを `E09008`（`cannot compare values of type`）で拒む。書いたインスタンスに達する型では、mSSA VM も同じ関数を使う。
  一つの比較から 256 種類を超える型の関数が要る型では、比較関数を型構築子ごとに一つだけ作り、型引数の比較を辞書で渡す（[ADR 0154](adr/0154-pass-dictionaries-for-growing-types.md)）。`data Nest a = Nil | Cons a (Nest (a, a))` のように、型引数が自分の中で大きくなる型が、これに当たる。`Rat` の比較は `E09002` で拒む。

  `Bits` の関数は、`Int` の値を 64 ビットの符号つき整数として扱い、値がその範囲に入らなければ `E04109` で止まる。
  `shiftL` は桁を失うときに止まり、負の量と負のビットの番号も止まる。Haskell は、`shiftL` では桁を捨て、負の量の `rotateL` では逆に回る。
  `rotateL` と `rotateR` は量を 64 で割った余りだけ回し、`shiftR` は量が 64 以上なら `0` か `-1` を返す。
  `Bits.unsignedShiftR` は上を `0` で埋めて右にずらし、`Bits.wrappingShiftL` は桁を捨てて左にずらす。
  浮動小数点数の `Float` は binary32、`Double` は binary64 の値の型である（[ADR 0146](adr/0146-add-float-and-double-types.md)）。
  import なしで使え、同じ名前の型を定義したモジュールでは、その定義を使う。どちらも `Nat <: Int <: Rat` の階層には入らず、互いにも変わらない。
  浮動小数点数の計算は、評価器、mSSA VM、ネイティブ、wasm で動く。ネイティブと wasm には `Rat` の計算が無いので、`toRational`、リテラルだけの式ではない引数の `fromRational`、`Rat` との間の `realToFrac` のビルドを、参照の位置を指す `E09002` で拒む。
  ネイティブと wasm は、`Float` と `Double` の値を 64 ビットの浮動小数点数で持つ。公開関数とホストの関数は、そのビット列を 64 ビットの整数（wasm の `i64`、C の `int64_t`）で受け渡す。`Float` の演算の結果と、ホストから受け取った `Float` は、binary32 へ丸める。

  数のリテラルは、次の場所で `Float` か `Double` の値になり、ほかの場所では `Nat` か `Rat` のままである。
  期待される型が `Float` か `Double` の場所、その式の `+`、`-`、`*`、`/` の両辺と単項の `-` の中、期待される型がこれらを含むリスト、タプル、コンストラクタと関数の引数、および算術演算子のもう片方の辺が `Float` か `Double` で、この辺がリテラルだけの式であるときである。
  関数の型シグネチャの制約から `Num` のインスタンスを持つと分かる型変数も、同じ場所でリテラルの型になる。小数点か指数を持つリテラルには `Fractional` が要る。`half :: Fractional a => a -> a` の本体に `x / 2` と書ける。
  この値は型変数に入る型で決まり、`Float` と `Double` では一度だけ丸めた値、`Nat`、`Int`、`Rat` では書かれた値になる。ほかの型でこの関数か、この関数を呼ぶ関数を呼ぶと、呼び出しの位置で `E02101` を出す。
  クラスの既定のメソッドとインスタンスのメソッドでは、クラスとインスタンスの型変数はリテラルの型にならない。
  値は、書かれた十進の値を最近接偶数で一度だけ丸めたもので、`1e400` は無限大になる。`Double.fromRational` と `Float.fromRational` にリテラルだけの式を渡すと、検査のときに正確に計算して一度だけ丸める。

  `+`、`-`、`*`、`/` は同じ型の値どうしだけに使え、結果を一度だけ丸める。0 で割っても止まらず、無限大か NaN になる。`%` と `**` は `E02101` で拒む。
  `Eq`、`Ord`、`Show`、`Read`、`Num`、`Real`、`Fractional`、`RealFrac`、`Enum` のインスタンスがある。`Bounded` と `Integral` のインスタンスは無い。

  比較の演算子は IEEE 754 の比較である。NaN を含む比較は `/=` だけが `True` になり、`-0.0 == 0.0` は `True` である。
  `compare` は、どちらかが NaN なら `1` を返す。`max x y` は `x <= y` なら `y`、ほかは `x`、`min x y` は `x <= y` なら `x`、ほかは `y` である。
  リスト、タプル、データ型の組み込みと `deriving` の比較は、`compare` が初めて `0` でない要素で決まり、`<` などは `compare` の結果と `0` の比較である。そのため、NaN を `n` とすると `[n] > [1]` は `True` になる。
  `compare` が `0` の二つの値から、浮動小数点数を含む型の `max` は後の値を、`min` は前の値を返す。`Down` の `max` と `min` は、中の値の `min y x` と `max y x` である。
  `List.maximum` と `List.minimum` は、先頭の要素から順に `max` と `min` を当てる。
  `compare` は NaN を含む値の全順序ではないので、NaN を含む `List.sort` の結果は昇順とは限らず、NaN をキーに持つ `Map` と `Set` の検索は当てにならない。
  リテラルのパターンは `==` で照合する。`0.0` は `-0.0` に一致し、NaN に一致するパターンは無い。
  浮動小数点数の比較の条件は、篩型の検査の仮定に入らない。

  `toRational` は、有限の値を正確な `Rat` にする。`Double` の無限大は `2^1024` か `-2^1024`、NaN は `3 * 2^1023` になり、`Float` では `2^128`、`-2^128`、`3 * 2^127` になる。
  `truncate`、`round`、`ceiling`、`floor`、`properFraction` の整数部も、これらの値では同じ数である。`round` は、ちょうど半分の値を偶数へ丸める。`Rat` の `round` は、0 から遠いほうへ丸める。
  `realToFrac` は、浮動小数点数どうしでは NaN、無限大、`-0.0` を保つ。
  `enumFromTo` と `enumFromThenTo` は、GHC と同じく、上限に刻みの半分を足した値まで並べる。刻みが 0 の列や上限が無限大の列のように終わらない列は、要素を作らずに止まる。
  評価器と mSSA VM はこのとき `E04100` を出し、ネイティブと wasm は終了コード `70` で止まる。ネイティブと wasm の文面は `mimoid: runtime error 6` で始まり、数の大きさの限りを超えたときと同じで、列が終わらないことは書かれない。
  `show` は GHC と同じ最短の桁を書き、`read` は GHC の `readMaybe` と同じ形を読む。
  `Float` か `Double` を基にする篩型は `E02127` で拒む。

  `std::Double` と `std::Float` は、`fromIntegral`、`fromRational`、`isNaN`、`isInfinite`、`isNegativeZero`、`sqrt`、`nan`、`infinity` を同じ名前で持つ。
  型の間の変換は `Double.float2Double` と `Float.double2Float` である。
  埋め込み API の `Value` は、`Value::Float` と `Value::Double` で値を渡す。中身はビット列で比べ、NaN は一つの値とみなす。
  JSON の境界では、`show` の文字列を使い、`{"$double": "0.1"}` と `{"$float": "0.1"}` で表す。

  さらに、Golem 連携向けの `List` および `String` 標準関数として `List.at`、`List.foldl`、`List.isEmpty`、`List.range`、`String.fromChar`、`String.fromInt`、`String.fromNat`、`String.fromRat`、`String.join`、`String.map`、および `String.toNat` を提供し、`List.range` は確保前にステップ上限超過を `E04100` で拒否し、`String.fromRat` は浮動小数点を使わない純粋整数演算（`round17` 規則、小数部 `1000` 桁超過時は `E04108`）で変換し、`String.map` は開放エフェクト行 `<|e>` を伝播する（[ADR 0036](adr/0036-golem-stdlib-list-and-string-functions.md)）。
  `List.length` と `String.length` は `Nat` を返す。`Prelude` の無修飾の `length` は `List.length` と同じである。`Vec`、`Text`、`Bytes`、`ByteString`、`NonEmpty`、`Sequence` の `length` は `Int` を返す（[ADR 0185](adr/0185-return-nat-from-length-and-add-string-to-int.md)）。
  `String.toInt :: String -> Maybe Int` は、文字列の全体が、一つ以上の ASCII の数字か、その前に `-` を一つ置いたものなら `Just` を返し、ほかは `Nothing` を返す。空白を除かず、`+` を受けない。数字の部分は `String.toNat` と同じに読み、先頭の `0` を許す。
  `String.all` と `String.any` は、左の字から順に述語を当て、結果が決まれば残りの字に当てない。空の文字列では、`String.all` は `True`、`String.any` は `False` を返す。述語のエフェクトは `List.all` と `List.any` と同じ順に起きる。この三つの関数は、評価器、mSSA VM、ネイティブ、wasm で動く（[ADR 0185](adr/0185-return-nat-from-length-and-add-string-to-int.md)）。
  また、`Prelude` は `std::List`（`last`、`init`、`takeWhile`、`dropWhile`、`unzip`、`replicate`）、`std::String`（`lines`、`unlines`、`words`、`unwords`）、および `std::Function`（`apply`）の `11` 関数を無修飾で再公開するとともに、Haskell `Prelude` 準拠の `26` 関数（`until`、`asTypeOf`、`subtract`、`quotRem`、`divMod`、`realToFrac`、`enumFromTo`、`enumFromThenTo`、`scanl`、`scanl1`、`scanr`、`scanr1`、`splitAt`、`span`、`break`、`notElem`、`lookup`、`zip3`、`zipWith3`、`unzip3`、`minimum`、`maximum`、`mapM`、`sequence`、`mapM_`、`sequence_`）を加えて計 `124` 個の無修飾 `Prelude` 関数を提供する（[ADR 0043](adr/0043-expand-prelude-from-haskell-and-std.md)）。
  このうち `minimum` と `maximum` は空リストで `Nothing`、`scanl1` と `scanr1` は空リストで `[]` を返す全域関数とし、`enumFromTo` と `enumFromThenTo` はステップ上限超過およびゼロ刻み進行を `E04100` で停止し、高階関数は開放エフェクト行 `<|e>` を伝播する。
- **Typeclassopedia の追加モジュール**：短い名前と Haskell に対応する階層名から参照できる（[ADR 0044](adr/0044-typeclassopedia-hierarchy.md)）。
  たとえば `std::Arrow` と `std::Control::Arrow` は同じモジュールを参照する。
  `Identity` と `Kleisli` などのラッパ型、および新しいメソッドは対応するモジュールから公開する。
  `Alternative.guard` は結果型に応じて `Maybe Unit` または `List Unit` を返す。
  `Alternative.optional` は `Maybe` の値を `Just` で包み、リストでは各要素を `Just` で包んで末尾に `Nothing` を加える。
  `empty` と `mzero` は結果型に応じて `Nothing` または空リストを返す。
  `asum` と `msum` は要素順に選択を行い、`Maybe` では最初の `Just` を返し、リストではすべての候補を連結する。
  `Arrow.arr` は通常の関数をアローとして扱い、`Kleisli` を返す場合は関数の結果を対象モナドに持ち上げる。
  `Arrow.splitA` は入力ペアの要素ごとに左から順に関数を適用し、`Kleisli` ではモナドの順序と短絡に従う。
  `Arrow.fanin` は `Either` のコンストラクタに対応する側のアローだけを適用する。
  `Identity` の `liftA2` は二つの値を取り出して関数に渡し、結果を `Identity` で包む。
  `Prelude` の無修飾公開集合は 124 関数である。
- **packed バイト列とテキスト**。バイト列の型 `Bytes` と `ByteString`、UTF-8 テキストの型 `Text`、文字列リテラルの型 `String` はそれぞれ独立して扱う（[ADR 0045](adr/0045-bytestring-and-text-types.md)）。
  `ByteString` と `Text` は `Eq`、`Ord`、`Show`、`Read`、`Semigroup`、`Monoid` のインスタンスを提供する。
  要素アクセスや分解で要素が存在しない場合は `Nothing` を返す。
  `ByteString` の各要素は 0 以上 255 以下で、`ByteString.Char8` の入力文字は Latin-1 の範囲に限る。
  この範囲を越える入力は `E02101` で拒否する。
  `Text` の `length` や `index` は Unicode スカラ値を数える。
  `Text.toCaseFold` は Unicode 17.0.0 のデフォルトの完全ケースフォールドを使う。[Unicode のデータセット](https://www.unicode.org/Public/17.0.0/ucd/CaseFolding.txt)
  `Text.Encoding.decodeUtf8` は不正 UTF-8 に `Nothing` を返し、`decodeUtf8Lenient` は不正なバイト列を置換文字 U+FFFD で復号する。
  直接評価器と mSSA VM では、`Bytes.slice` と `ByteString` の部分操作、`ByteString.fromBytes`、`ByteString.toBytes` がバイトバッファを共有する。
  ネイティブと Wasm 実行では、`Bytes` と `ByteString` を `BytesNew` が確保する同一のバイトバッファ表現、`Text` を `String` と同一の UTF-8 表現へ降下し、`ByteString.fromBytes` と `ByteString.toBytes` および `Text.pack` と `Text.unpack` を恒等写像として扱う一方で、スライスは `BytesCopy` または `StrSlice` による新バッファ複製で実現する（[ADR 0114](adr/0114-native-lowering-for-bytestring-and-text.md)）。
  `Text` の部分操作と値の凍結、復元では、UTF-8 の文字境界にそろえた範囲とバッファを引き継ぐ（[ADR 0051](adr/0051-share-bytes-and-bytestring-storage.md)）。
  既存の `Bytes` は、公開 Rust API の `Value::Data` と C ABI の `$data` で、範囲内のバイトを `List Nat` フィールドとして渡す。
  公開 Rust API では `Value::ByteString` と `Value::Text` を使い、C ABI では `$bytestring` と `$text` を使う。
  `$bytestring` は小文字16進数で符号化する。
  `Bytes` は従来どおり公開 Rust API の `Value::Data` と C ABI の `$data` に範囲内のバイトを `List Nat` フィールドとして渡す。
- **経路ごとに使えない関数**（[ADR 0157](adr/0157-run-standard-functions-on-every-backend.md)）：評価器は、`std::Haskell` のほかの、標準ライブラリの全ての関数を動かす。ネイティブと wasm のビルドは、次の関数を拒む。

  | モジュール | 関数 |
  | --- | --- |
  | `List` | `elem` `notElem` `lookup` `minimum` `maximum` `sort` `sortOn` `nub` `group` `isPrefixOf` `isSuffixOf` `isInfixOf` `stripPrefix` `delete` `union` `intersect` `insert` `elemIndex` `elemIndices` |
  | `NonEmpty` | `minimum` `maximum` `sort1` `group1` |
  | `String` | `toUpper` `toLower` `fromRat` `toNat` |
  | `Char` | `isAlpha` `isAlphaNum` `isSpace` `isUpper` `isLower` `isControl` `isPrint` `toUpper` `toLower` |
  | `Text`、`Bytes` | `toUpper` `toLower` `toCaseFold`、`sha256` |
  | `Map`、`Set`、`IntMap`、`IntSet`、`Graph`、`Array`、`ByteString.Char8` | 全て |
  | `Bits` | `bitAnd` `bitOr` `bitXor` `shiftL` `shiftR` `unsignedShiftR` `wrappingShiftL` のほかの全て |
  | `Int` | `toRat` |
  | `Integral` | `even` `odd` |
  | `Ratio` | `add` `sub` `mul` `div` のほかの全て |
  | `Float`、`Double` | `fromRational` |
  | `Function` | `bracket` `bracketEither` `bracketExcept` |

  クラスのメソッドと、入出力や効果の関数は、この表に含めない。
  mSSA VM は、同じ関数の多くと、`List.range`、`String.fromInt`、`String.fromNat`、`Bits` の全ての関数、`div`、`mod`、`quot`、`rem` を持たず、呼んだときに `E02102` で止まる。`Text`、`Bytes`、`ByteString.Char8`、`Ratio` の関数と、`Int.toRat`、`String.fromRat` は、mSSA VM では全て動く。
  拒む診断は ``error[E09008]: `Ratio.floor` is not supported on this target`` の形で、利用者のソースコードの中の参照を指す。`Float` と `Double` の関数とメソッドのうち `Rat` が要るものは、`E09002` になる。標準ライブラリの本体を通して届くときは、利用者が書いた最初の関数の参照を指す。
  一度のビルドは、入口から届く参照のうち拒むものを、位置の順に全て報告する。入口から届かない関数の中の参照は拒まない。`emet check` と `--emit mcore-ir` は、対象を決めないので拒まない。
- **文字列の長さと連結**（[ADR 0157](adr/0157-run-standard-functions-on-every-backend.md)）：`String.length`、`String.take`、`String.drop` は、どの経路でも Unicode のスカラー値を数える。
  ネイティブと wasm の `++` は、型検査器が決めた型で連結を選ぶ。リストは `List.append` を呼び、文字列は文字列の連結になる。署名の無い `where` の関数で型変数のまま残る `++` は、呼び出しの型ごとに関数を複製して選ぶ。
- **平衡木コンテナ、配列、エフェクトベース可変配列、および依存型コレクション**（[ADR 0085](adr/0085-containers-arrays-and-effectful-mutable-collections.md)）：`Map` と `Set` の内部表現を永続平衡木（AVL 木）へ置換して `unionWith`, `intersection`, `difference`, `filter`, `adjust`, `alter`, `findWithDefault`, `lookupMin`, `lookupMax`, `mapMaybe`, `disjoint`, `isProperSubsetOf`, `unions` 等を備え、さらに `IntMap`, `IntSet`, `Sequence`, `Tree`, および `Graph` を提供する。
  添字付き不変配列 `Array i e`（`Ix` 型クラスおよび 0 始まり `DenseArray a` を含む）は範囲外アクセスで例外を起こさず `Maybe` を返す全域操作を提供する。
  `IO` モナドを持たない Emet の可変配列として、ランク N 型と `Row` 多相による局所状態エフェクト `ST s`（`STRef s a`, `STArray s i e`, およびスコーレム `s` 脱出を静的に拒否する `runST`）と開いた可変領域エフェクト `Mut`（`MutRef a`, `MutArray i e`, `runMut`）を備え、`mcore-ir` の可変プリミティブへ降下接続する。
  あわせて、依存型およびカインド多相向け標準データ型として `Vec`, `Fin`, `Proxy`, および `EqType`（`Refl`, `sym`, `trans`, `castWith`）を提供する。
- **Haskell `base` 互換拡張と代数的エフェクト標準モジュール**（[ADR 0091](adr/0091-haskell-base-stdlib-parity-for-emet.md)）：標準エフェクトモジュール `Effect`（`Reader`、`State`、`Writer`、`Except` と各演算およびハンドラ `runReader`、`evalState`、`execState`、`runState`、`runWriter`、`execWriter`、`listen`、`runExcept`、`catchError`）とデータモジュール `Bool`（`bool`、`not`）および `Void`（コンストラクタを持たない空データ型 `data Void`、`absurd`、`vacuous`）を `stdlib/` に追加する。
  無修飾 `Prelude` は 124 関数のまま維持し、モジュール修飾の `Maybe.maybe`、`Either.either`、`Tuple.curry`、`Tuple.uncurry`、`Functor.void`、`Functor.replace`、`Applicative.when`、`Applicative.unless`、`Monad` の結合およびリスト操作群（`join`、`bindFlip`、`kleisli`、`filterM`、`foldM`、`replicateM`、`forM`）、`Foldable`（`traverse_`、`for_`、`sequenceA_`）、`Traversable.for`、ならびに `Function.bracket`、`bracketEither`、`bracketExcept`、`withLinear`、`withLinearEither`（`%1 ->` による線形資源管理、[ADR 0092](adr/0092-higher-order-qtt-function-multiplicities.md)）は開放エフェクト行 `<|e>` を伝播する。
  さらに `List` に全域操作 28 関数（`partition`、`group`、`inits`、`tails`、`stripPrefix`、Schwartzian 変換の `sortOn`、`mapMaybe`、`unfoldr` 等）、`NonEmpty` に 14 関数（`last`、`init`、`reverse`、`foldl1`、`foldr1`、`sort1`、`group1` 等）、`Ord` に `comparing` および逆順 `Ord` インスタンスを持つ `newtype Down a`、`Either` に `partitionEithers`、`mapLeft`、`fromLeftWith`、`fromRightWith`、`Char` に文字種判定および基数変換 6 関数、`Read` に全域 `readMaybe`、`Fin` にシングルトン自然数 `SNat` と `weaken`、`absurd0`、`fromIntBounded`、ならびに `Vec` に `map`、`reverse`、`init`、`last`、`zip`、`foldl`、`foldr`、`snoc`、`replicate`、`withReplicate`、`safeIndex` を追加する。
  また、`Read` は `instance Read Int`（`readInt` と `Read.read :: String -> Maybe Int`）を備え、全 87 個の `stdlib/*.emet` が `StdlibSelf` 境界で `MCOR` コンパイルを通過する（[ADR 0099](adr/0099-where-equation-exhaustiveness-and-read-int.md)）。
- **libc 非依存の OS 境界**：Linux（`x86_64` および `aarch64`）では `RuntimeHostHandler`、`dns`、`x509`、および `tls` を含めて C の libc に一切依存せず直接システムコール（`Syscall6` 等）を呼び出し、補助ベクトル `AT_SYSINFO_EHDR` とインメモリ `PT_LOAD` および `PT_DYNAMIC` に基づく vDSO 解決（破損または未設定時は直接システムコールへフォールバック）および検査付き時刻演算を使用する（[ADR 0010](adr/0010-linux-syscall-vdso-and-macos-trust.md)）。
  Linux 向け静的 `x86_64-unknown-linux-musl`（`+crt-static`）成果物は `libc`、`libssl`、`libcrypto`、および `libresolv` への動的リンクを持たない。
  macOS では Apple のカーネル ABI 安定性ポリシーに従って `libSystem.B.dylib` の公式 ABI 境界と書き込み側のみ `O_NONBLOCK` としたブロッキング待機 `SigNote`（`sigNoteSleep`）を用い、システムルート信頼検証では `Security.framework`（`SecTrustCreateWithCertificates` および `SecTrustEvaluateWithError`）の判定と自前の `alreadyInChain` および `SAN` および `distrustedSPKIHashes` 検証の双方を課す（[ADR 0010](adr/0010-linux-syscall-vdso-and-macos-trust.md)）。
  WebAssembly ターゲットの `wasm32-wasip1`（`target_os = "wasi"`）では外部クレートを追加せず、`wasi_snapshot_preview1` の `random_get` 直接宣言、`OnceLock<Instant>` 基準の `monotonic_nanos`、`SystemTime` の `wall_time_secs`、`std::thread::sleep` による `sleep_ms`、非対応 POSIX 機能（`SigNote`、`pid`、`RawTermiosGuard`）への `ENOSYS`（`52`）返却、`hostname` の `None` 返却、および空の `CertPool::load_system_roots` を実装する（[ADR 0037](adr/0037-wasm32-wasip1-staticlib-support.md)）。
  Windows ターゲット（`x86_64-pc-windows-gnu` および `x86_64-pc-windows-msvc`）では、`std::fs`、`std::env`、`std::process::id` に加え、`OnceLock<Instant>` 基準の `monotonic_nanos`、`SystemTime` の `wall_time_secs`、`std::thread::sleep` による `sleep_ms`、`BCryptGenRandom`（`bcrypt`）による `random_bytes`、環境変数 `COMPUTERNAME` による `hostname`、非対応 POSIX 機能（`SigNote`、`RawTermiosGuard`）への `ENOSYS`（`52`）返却、および空の `CertPool::load_system_roots` を実装する（[ADR 0097](adr/0097-support-windows-native-staticlib-and-ci.md)）。
  サンドボックスが指定された `RuntimeHostHandler` は、正規化済みの `canonical_sandbox_root` を保持し、未存在リーフを含む各要素のシンボリックリンク解決結果がその配下に収まることを強制する（[ADR 0009](adr/0009-sandbox-path-containment-and-recursion-bounds.md)）。
  また `RuntimeHostHandler` は、`Console.readLine`（注入可能リーダ対応、末尾改行除去、および EOF 時空文字列返却）と `Exit.exitWith`（`std::process::exit` を呼ばずに `exit_code: Option<i64>` として評価器およびランナー境界へ伝播する構造化終了シグナル）を含む組み込みホストエフェクト一式を実行する（[ADR 0022](adr/0022-repl-completion-imports-and-missing-host-effects.md)）。
- **pure Rust ネットワーク、暗号、TLS、および X.509**：`/etc/hosts` と `/etc/resolv.conf` を直接読む DNS リゾルバ（UDP EDNS0 `1232` バイトと `Truncated` 時 TCP フォールバック）、pure Rust 暗号プリミティブ（`openssl` や FFI 非依存）、TLS 1.2 および TLS 1.3、ならびに SAN 検証（CN 無視）と循環および検証回数上限（`maxChainSignatureChecks = 100`）を備えた X.509 パス検証を Go の実装と適合テスト群を手本に実装する。
  DNS リゾルバは、`read_name` に非圧縮ドメイン名長上限 `254` バイト（`NON_ENCODED_NAME_MAX`）、圧縮ポインタ追跡上限 `64` 回（`MAX_POINTER_JUMPS`）、単一ラベル内 `.` 禁止、およびルートラベル `"."` 返却を課す（[ADR 0011](adr/0011-dns-resolver-dos-and-spoofing-hardening.md)）。
  また、CSPRNG 失敗時は取引 ID `0` へフォールバックせず即座にエラーを返し、UDP 応答の `qr == true` と Question 一致を検査して偽応答を破棄しつつタイムアウト期限まで待機継続し、`trust-ad`（`AD` ビット `0x0020`）、`usevc`、`search` 内 `"."` 除外、`dns_default_search`、`NOERROR` 空応答の空結果返却、および最大 `8` ホップ（`MAX_CNAME_HOPS`）の CNAME 連鎖解決を実装する（[ADR 0011](adr/0011-dns-resolver-dos-and-spoofing-hardening.md)）。
  暗号プリミティブでは、ECDSA P-256 署名と演算の固定長定数時間化および RFC 6979 決定的ナンス生成、ビットスライスによる定数時間 AES-128、ビットマスクによる定数時間 GHASH、冗長先頭 `0x00` バイトを拒否する正規 DER 整数検証、ならびに SHA-384、SHA-512、ECDSA P-384、および Ed25519 を実装し、外部既知ベクタと 4 GiB 超 SHA-256 境界で検証する（[ADR 0012](adr/0012-constant-time-crypto-and-kat-vectors.md)、[ADR 0013](adr/0013-tls-x509-security-fixes-and-corpus-verification.md)）。
  TLS 1.2 および TLS 1.3 では、鍵確立後の平文 `CloseNotify` 拒否、無用レコード連続回数上限（`MAX_USELESS_RECORDS = 16`）、X25519 オールゼロ共有秘密拒否、暗号スイートと署名方式の厳密照合、`defaultMaxRSAKeySize = 8192` 上限検査、RFC 8446 ダウングレードセンチネル（`\x01` および `\x00`）の検査と付与、ナンス再利用防止、および `RuntimeHostHandler` での `Net.tlsGet` と `Net.fetch` の Linux 直接 syscall ソケット経由の配線を実装する（[ADR 0013](adr/0013-tls-x509-security-fixes-and-corpus-verification.md)）。
  X.509 検証では、`SSL_CERT_FILE` および `SSL_CERT_DIR` によるシステム信頼ルートの上書き、Go 準拠の既定 `distrustedSPKIHashes` 8 ハッシュ適用、未知 `critical` 拡張の拒否、`NameConstraints`（`2.5.29.30`）および RFC 9618 ポリシーグラフ検証、非 ASCII 時刻バイトスライスの拒否、`alreadyInChain` 循環検出と多経路探索バックトラック、チェーン全体の EKU 交差検証、IPv6 `[::1]` 剥離、ならびに `BoGo` シム（`emet-bogo-shim`）および `x509-limbo` 形式コーパスによる適合検証を備える（[ADR 0013](adr/0013-tls-x509-security-fixes-and-corpus-verification.md)）。

## 標準テストライブラリと並列最適化ランナー

標準テストライブラリは本体ツールチェーンに統合し、単一サブコマンド `emet test` から全種類のテストを並列実行する（[ADR 0008](adr/0008-integrated-testing-library-and-parallel-runner.md)）。

- **統合モジュール構成と `TestTree`**：`Test`（`TestTree`, `WithResource`, `After`）、`Test.Assert`（基本表明）、`Test.Spec`（`describe`, `it`, `before`, `around`）、`Test.Prop`（統合シュリンク型 `Gen`, `Range`）、`Test.Prop.Exhaustive`（サイズ階層列 `tiers` による網羅検証）、`Test.Prop.StateMachine`（順次および並列状態機械検証）、`Test.Golden`（バイナリ比較、`--accept`, `--no-create`, `--size-cutoff`, `--delete-output`）、および `Test.Doc`（`-- >>>` と `:{`/`:}`）を共通の `TestTree` 中間表現へ正規化する。
- **エフェクト許容規則（案 A＋サンドボックス）**：`it`, `prop`, `exhaustive` 等の標準テストには `<Fail, Rand, Trace>` のみを許可し、ファイルや時計が必要な場合はランナー提供の決定論的サンドボックスハンドラ（仮想 FS や仮想時計）内で並列安全に実行する。
純粋テスト区分（`PureDeterministic`）の `GoldenString`、`GoldenStringDiff`、および `DocFile` からホストファイルシステムへの直接アクセスは禁止し、実ホスト OS リソースに触れるテストは専用の結合 API（`itHost`, `goldenVsFile` 等）へ型レベルで分離する（[ADR 0009](adr/0009-sandbox-path-containment-and-recursion-bounds.md)）。
- **`doctest` のわかりやすい診断**：`peg-hs` 互換 CST 経路（`extract_doctests_from_cst`）から抽出した位置情報を用い、失敗時は対象ファイル名、コメント行番号、周辺コード抜粋、`-- >>>` 入力式、期待出力、実測出力、および構造化差分を明瞭に表示する（[ADR 0014](adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md)）。
- **並列状態機械の出力照合と実タイムアウト強制**：`check_state_machine_parallel` の線形化探索ではコマンド成否だけでなく戻り値 `O` と参照モデル期待出力の一致を照合し、`timeout_ms` 設定時は別スレッド実行と壁時計期限監視（`recv_timeout`）および協調キャンセル通知によって不応答テストを制限時間で `Timeout` 失敗へ確定させ、後続テストと決定論的木順報告を維持する（[ADR 0014](adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md)）。
- **バイナリタイミングキャッシュ（案 T2）と並列スケジューリング**：過去の実行時間（`test_id`, `last_duration_us`, `ema_duration_us`, `sample_count`, `last_outcome`, `updated_at_epoch_s`）を `target/emet/test-timings.bin` へ記録し、`ema_duration_us` に基づく重み付き LPT（Longest Processing Time First、最長処理時間優先）整列でワーカースレッド（`-j`）へ分配する。
バイナリ内容は `emet test timings [--format human|json]` で確認でき、`--no-history` と `--timings-read-only` で履歴参照と更新を制御でき、失敗およびタイムアウト時は `ema_duration_us` と `sample_count` を更新しない。
実行順序に関わらず出力は `TestTree` 定義順で決定論的に整列し、空スイートに対する `--format json` 出力でも指定された実 `seed` と実 `jobs` を出力し、複数失敗時も途中で停止せず全件報告し、各プロパティテストのシードはルート `--seed` と `test_id` のハッシュから導出する。
初期レディ集合の LPT 整列後、推定時間 `MICRO_TEST_THRESHOLD_US`（`1_000` us）未満かつ `After` 依存を持たない `PureDeterministic` テストは、同一の `resource_scopes`、`lazy_scopes_by_test`、および実効 `timeout_ms` ごとの互換バケット内で、合計推定時間 `CHUNK_TARGET_US`（`5_000` us）以下かつ件数 `CHUNK_MAX_TESTS`（`32` 件）以下を保つ `TestChunk` へ貪欲結合し、チャンク合計推定時間降順（同率は先頭テストの `test_id` 昇順）で推定負荷最小（同率は最小 `worker_id`）のワーカーキューへ配分する（[ADR 0094](adr/0094-test-runner-chunking-and-work-stealing-bounds.md)）。
自身のキューが空になったワーカーは、空でない他ワーカーのうち残チャンク数が最大（同率は最小 `worker_id`）のキュー先頭からチャンクを奪い、チャンク内の各テストは失敗、パニック、またはタイムアウト時も残りを省略せず独立実行し、`formal/TestScheduler.tla` の `NoLostTests`、`DisjointQueuesAndRunning`、`NoLostOrDuplicateTests`、および `TimeoutTerminates` を満たす（[ADR 0094](adr/0094-test-runner-chunking-and-work-stealing-bounds.md)）。

[標準ライブラリの見本](../examples/tests)は、自然数を扱う単体テスト、リストの反転を二度行うプロパティテスト、空文字列を連結するドキュメントテストを含む（[ADR 0046](adr/0046-executable-examples.md)）。
CI は各ファイルを `emet test` の `--seed 7 --no-history --format json` 付きで並列度 1 と 4 の両方で実行し、[ID 一覧](../examples/tests/inventory.tsv)と結果を照合する。
各 ID が一度ずつ成功した場合に検査を通す。
失敗する変更は一時ディレクトリに置いたコピーに加える。
出版用関数は [Golem root ADR 0669 の目録](https://github.com/tett23/golem/blob/005de763b06c9d48493d597f392a1dc178b55a55/docs/adr/0669-emet-recipes.md#サンプルと再利用する関数の目録)を参照する。

報告形式 `--format ai` は、失敗とタイムアウトを定義順に並べ、最後に集計を加えて、標準出力に JSON Lines で書く（[ADR 0047](adr/0047-compact-test-output.md)）。
集計には 64 ビットのシード値を十進文字列で記録し、並列度と成功、失敗、タイムアウト、スキップの件数を出力する。
各報告の `at` が示す位置は、パッケージからの相対パスと 1 始まりの行番号および列番号で表す。
`expected`、`actual`、`counterexample`、`message` は、先頭から UTF-8 の文字境界を保って 256 バイト以内に収め、切ったフィールド名を `cut` に記録する。
テスト内の標準出力は報告から除く。
前処理の診断と指定されたプロファイルは標準エラー出力に送る。
`--list` と `--format ai` を併用した場合、終了コードは 2 になる。
- **`tasty` および `falsify` 準拠の統合型 PBT とテストツリー基盤**（[ADR 0084](adr/0084-tasty-falsify-dependent-pbt-and-test-framework.md)）：`SampleTree` 上の `Gen`, `Selective`, `perturb` / `bindIntegral` による内部統合縮小、任意型 `Range a`（`uniform`, `inclusive`, `withOrigin`, `skewedBy`, `towards`）、GADT 表現 `Fun a b`（`:->`）による高階関数生成、`Property` エフェクト行（`discard`, `maxRatio`, `label`, `collect`, `runDeterministic`, `ShrinkExplanation`, `--falsify-replay`）を備える。
  さらに、LIA 精製型からの静的境界抽出と非線形述語への `Discard` フィルタ合成、GADT 到達可能コンストラクタ単一化による生成器および `Exhaustive` の `Tiers` 導出を行う。
  テストツリー層には `IsTest`, `Ingredient`（`TestReporter` / `TestManager`）, `OptionSet`（`localOption`, `adjustOption`, `askOption`, `EMET_TEST_*`, `--timeout`）, フィルタ後遅延確保 `WithResource`（`NotCreated -> BeingCreated -> Created` と全 `Finalizer` 待機）, `Row` 多相テスト, AWK/ERE `After` と複数 `-p` の `And` 結合, `Golden --accept` / `--no-create`, および `.emet` ブリッジからの `StateMachine` 並列線形化検査統合を備える。

### テストのファイルの `import`

`emet test` は、親のディレクトリに `emet.toml` があるファイルを、最も近い `emet.toml` のプロジェクトのモジュールとして読み、`import` を `emet check` と同じ規則で解決する（[ADR 0145](adr/0145-resolve-project-modules-in-emet-test.md)）。
ソースのディレクトリの外のファイル（`tests/Foo.emet` など）も、`import package::util::{inc}` と相対パスの `import` を使える。
`emet.toml` が見つからないファイルと、`doctestFile` が読む仮想のファイルは、標準ライブラリだけを `import` できる。

プロジェクトごとに一度だけ、テストのファイルから `import` でたどれるモジュールを読み、検査する。
たどれないモジュールの誤りは報告しない。
たどれるモジュールか `emet.toml` に誤りがあれば、`emet check` と同じコードの診断を全てのプロジェクトについて報告し、テストを一つも動かさずに終了コード `1` で終わる。
入口のファイルが無いプロジェクトでは、`src/` をソースのディレクトリとする。

テストとして動かすのは、指定したファイルの `TestTree` とドキュメントテストだけである。
同じファイルを二度指定しても、一度だけ動かす。
ドキュメントテストの式では、そのファイルのトップレベルの式と同じ名前を使える。
取り込んだモジュールの非公開の名前を使うテストは、`E02102` で失敗する。

診断のパスは、指定したファイルでは指定したとおりに、取り込んだモジュールでは `emet check` と同じ形で示す。
一度の実行が二つ以上のプロジェクトを含むときは、取り込んだモジュールのパスの前に、作業ディレクトリから見たプロジェクトのルートを付ける。

`emet test` の評価器は、Haskell のコードを動かせない。
Haskell から取り込んだ関数か構築子を評価したテストは `E08007` で失敗し、同じファイルのほかのテストは動く。
標準ライブラリと同じ名前の関数を Haskell から取り込んだときも、標準ライブラリの関数を代わりに動かさず、`E08007` で失敗する。
`TestTree` を作るために Haskell の名前を評価すると、`TestTree` の束縛の位置に `E08007` を報告し、テストを動かさずに終了コード `1` で終わる。

`--profile-json` の `parsed_modules` は、構文解析したモジュールの数である。

## 組み込みライブラリ API と C ABI

外部ホストアプリケーション（`tett23/golem` 等）へ外部クレート依存なしでインプロセス組み込みを行うため、`emet::embed` ファサードおよびゼロ依存 C ABI を提供する（[ADR 0024](adr/0024-embeddable-library-api-vfs-and-golem-c-abi.md)）。

- **仮想ファイルシステム（`SourceProvider`）**：`src/vfs.rs` のトレイト `SourceProvider` と実装 `MemorySourceProvider` および `OsSourceProvider` により、ルート外脱出や `..` 走査および絶対パスを拒否しつつ、`src/manifest.rs`、`src/module.rs`、`src/typesys.rs`、`src/lint.rs`、`src/compiler/mod.rs`、および `src/lsp.rs` を実ディスク非依存で解決できる。
  同一内容のプロジェクトに対し、`MemorySourceProvider` と実ディスク解決は同じ値、統計、および診断を返す。
- **組み込みエンジンとサンドボックス（`EmbedEngine` / `LoadedProgram`）**：`EmbedEngine` は `HostModuleSpec`（不透明型、ホスト関数、カスタムホストエフェクト）および `HostEffectHandler` を登録し、複数モジュールプロジェクトを一度検証およびロードして `LoadedProgram::call_function` を繰り返し実行できる。
  `LoadedProgram` は、評価器の IR へ下ろしたプログラムを一つ保ち、次の呼び出しで使う。呼び出しの中や、別のスレッドから同時に呼ばれたときは、その呼び出しが自分のプログラムを下ろす。どの呼び出しも、呼び出しごとに下ろしたときと同じ結果を返す（[ADR 0183](adr/0183-reduce-evaluator-instructions-without-changing-steps.md)）。
  `HostModuleSpec::validate` および `EmbedEngine::try_register_host_module` は、`PROTECTED_HOST_EFFECTS`（11 種の組込保護エフェクト）および `BUILTIN_TEST_EFFECTS`（`Fail`、`Rand`、`Trace`）と重複するホストエフェクト登録や空モジュール名を静的診断（`E04006` または `E03006`）で拒否し、`unregister_host_module`、`clear_host_modules`、および `clear_host_handler` により登録状態を差し替えられる（[ADR 0034](adr/0034-c-abi-host-module-data-origin-and-explain.md)）。
  `Value::HostOpaque { type_tag, handle }` はパターン分解を通過しつつホストコールバック間を往復し、`EvalConfig::max_return_spread` は共有展開木のノード数と文字列長の和を `O(limit)` で検査して超過時に `E04107` で停止し、`EvalConfig::allowed_effects` と再入 `step_limit` 継承および `catch_unwind` がホスト境界を保護する。
  `EvalConfig::allowed_effects` が指定されている場合、`EmbedEngine::load_project`（および `load_memory_project`、`emet_load_memory_project`）は `HostFunctionSpec::required_effect` を型スキームのエフェクト行へ反映したうえで、未使用分岐および高階エフェクト多相呼び出しを含むすべての到達関数についてローカル `handle ... with` で処理されていない許可外具象エフェクトをロード時に `E04010` で拒否し、C ABI の `parse_files_and_config` はエンジン側の `allowed_effects` 設定を保持したまま `"closure_only"` を読み取る（[ADR 0035](adr/0035-module-imports-exhaustiveness-and-load-time-effects.md)）。
  また、`EmbedEngine::emit_mcore_ir` および `LoadedProgram::emit_mcore_ir` / `emit_mcore_ir_v2` は外部プロセスを起動せずインメモリ `Vec<u8>` として `MCOR` v1/v2 を返し、`EmbedEngine::load_project`（および `load_memory_project`）は独立した未キャッシュ `.emet` モジュールが `4` ファイル以上ある場合に `std::thread::scope` で並列パースして決定的な順序と診断列を維持し、`EmbedEngine::compile_project`、`EmbedEngine::compile_memory_project`、`EmbedEngine::link_and_compile_mcore_binaries`、および `LoadedProgram::compile` は `EmbedCompileOptions`（`target`、`emit`、`concurrency`、既定 `SingleThread`、`ResourceLimits`、`HostDispatchMode`、`enable_profiling`）と `HostModuleSpec`（`opaque_types` と `effects`）を統合して `mimoid::CompileOptions::default()`（`enable_profiling = false` 既定）経由で `mimoid` による AOT コンパイル済みバイト列と `AbiManifest`（Wasm 時はカスタムセクション `mimoid.abi.v1`、`Float64` は `"float64"` へ、`Bytes` は `"bytes"` へ、`Simd128` は `"simd128"` へ、`Simd256` は `"simd256"` へ写像、`AbiManifest.ctors` は到達コード参照コンストラクタのみ保持し未使用組込と `__*` 内部コンストラクタを除外）および任意のプロファイル `CompiledProgramArtifact::profile` を返す（[ADR 0025](adr/0025-mimoid-library-backend-and-mcor-v2.md)、[ADR 0027](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[ADR 0038](adr/0038-mimoid-head-sync-and-compile-options.md)、[ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md)、[ADR 0098](adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md)）。
- **組み込みプロファイラ（`src/profiler.rs`）**：外部依存ゼロかつ既定無効時ゼロオーバーヘッドで、コンパイルパイプライン（`CompilePipelineProfile` と内包する `mimoid::CompileProfile`）、LSP と静的解析（`LspProfile`、`LintProfile`、`FmtProfile`、`TestRunProfile`、および 9 段階と網羅性検査を測る `TypeCheckProfile`）、ならびに CEK 評価器（`EvalProfile`）の実行時プロファイリングを提供する（[ADR 0039](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md)）。
  `emet build`、`emet test`、`emet repl`、`emet lint`、`emet fmt`、および `emet lsp` の各サブコマンドは `--profile`（整形表）および `--profile-json`（単一行 JSON）を受け付け、生成成果物や JSON-RPC ストリーム（`stdout`）へ混入させずに `stderr` へ出力する。
  Rust API では `EmbedCompileOptions::enable_profiling`、`EvalConfig::enable_profiling`（`EvalStats::profile`）、`LspServer::set_profiling`（`profile_report` と `reset_profile`）、および `ReplSession::set_profiling`（`profile_report`）で有効化でき、CEK 評価器は単一基準タイマーの差分累積とシャドウフレーム配列によって深い相互末尾再帰と再帰呼び出し非二重計上およびサンクメモ化ヒットを正確に計測する（非 WASI `wasm32` では `ProfileTimer` が `0` を返す）。
  なお C ABI（`src/ffi.rs` および `include/emet.h`）の CBOR ペイロードへは含めない。
- **純粋 IDE クエリと C ABI**：`emet::embed` は `format_text`、`lint_project`、`semantic_tokens`、`document_symbols`（`IdeDocumentSymbol::annotations` 付き）、`hover_at`、`definition_at`、`type_definition_at`、`references_at`、`completions_at`、`rename_at`、`code_actions_at`、および `inlay_hints_at`（`IdeInlayHint`、[Emet ADR 0080](adr/0080-inlay-type-hints-for-local-binders.md)）を JSON-RPC なしで公開し、`ExportInfo` に `visibility`、`annotations`（`AnnotationInfo` と `AnnotationArg`）、`params` と `return_type`（`TypeStruct`）、`effects`、`open_row`、および `declaration_line` を保持する（[ADR 0033](adr/0033-declaration-annotations-and-structured-ide-queries.md)）。
  `Cargo.toml` の `[lib]` は `crate-type = ["rlib", "staticlib", "cdylib"]`（`[dependencies]` は依存ゼロの `mimoid` と、既定 feature `haskell-import` 下で有効になる任意の `mimoid-hs` のみ）を指定し、`src/ffi.rs` と `include/emet.h` が `emet_bytes_new`、`emet_engine_new`、`emet_engine_free`、`emet_engine_set_host_callback`（`NULL` で解除）、`emet_engine_register_host_module_cbor`（`EmetHostFnCallback` による呼び戻しおよび `try_register_host_module` 検証付き）、`emet_engine_unregister_host_module`、`emet_engine_clear_host_modules`、`emet_load_memory_project`、`emet_program_free`、`emet_program_exports_cbor`、`emet_call_cbor`、`emet_compile_cbor`、`emet_ide_query_cbor`、`emet_explain_cbor`、および `emet_buffer_free` を RFC 8949 CBOR と `catch_unwind` 保護のもとで提供する（[ADR 0034](adr/0034-c-abi-host-module-data-origin-and-explain.md)、[ADR 0103](adr/0103-import-haskell-modules-via-mimoid.md)）。
  さらに、`EmbedCompileOptions` は `entry_exports`（`Option<Vec<String>>`）および `CompileConstraints`（`forbid_effects`、`forbid_host_imports`、`forbid_recursion`、`forbid_lazy`、既定値はすべて `false`）を備え、`emet_compile_cbor` は `"emit": "wasm"`（`EmbedEmitKind::Auto` 相当）、`"concurrency": "single_thread" | "multi_thread"`（既定 `"single_thread"`、`MultiThread` 時は共有メモリ `shared` を持つ Wasm を出力）、`"entry_exports"`（文字列配列または `null`）、および `"constraints"` オブジェクトを受理する（[ADR 0095](adr/0095-entry-closure-and-pure-wasm-plugin-compilation.md)、[ADR 0098](adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md)）。
  `entry_exports` が空配列またはエントリモジュールに存在しない公開関数を含む場合は `E09010` で失敗し、有効時は到達可能な関数とコンストラクタだけを閉包抽出して到達不能な定義を除き、到達可能閉包内で `forbid_host_imports`（`E09011`）、`forbid_effects`（`E09012`）、`forbid_recursion`（`E09013`）、および `forbid_lazy`（`E09014`）の各制約違反を宣言位置 `Span` 付きで拒否し、`target = "wasm32-unknown-unknown"` かつ `forbid_host_imports = true`、`forbid_effects = true` 成功時はインポート 0 個の決定的な Wasm バイナリを返す（[ADR 0095](adr/0095-entry-closure-and-pure-wasm-plugin-compilation.md)）。
  `$data` の CBOR 表現には定義元の正準モジュール識別子（`Decl::Data` 由来なら `"package"`、`"package::<seg>"`、`"golem::types"` 等の文字列、Rust 評価器またはコンパイラ内部プリミティブ由来の組込値なら `null`）を示す `"module"` キーが常に含まれ、C ABI の往復で復元される（[ADR 0034](adr/0034-c-abi-host-module-data-origin-and-explain.md)）。
  `emet_call_cbor` は、応答の値を中間の木を作らずに CBOR で書く。CBOR の入れ子の限りは 256 段で、応答では外側の一段も数えるので、値のリストは 255 段まで返せる。限りを超えると、戻り値は `0` のまま、応答は空になる（[ADR 0183](adr/0183-reduce-evaluator-instructions-without-changing-steps.md)）。
  `emet_program_exports_cbor(program, out_resp_cbor)` は、読み込んだプログラムの入口のモジュールの公開関数の一覧を、`emet_ide_query_cbor` の `"exports"` と同じ形の `exports`、`data_types`、`diagnostics` で返す。
  中身は読み込みのときに求めたもので、構文解析も型検査も行わない。`diagnostics` には、読み込みの検査で出た警告と notice が入り、Rust では `LoadedProgram::diagnostics()` が同じ診断を返す。
  戻り値は、成功なら `0`、`program` が `NULL` なら `2`、内部のパニックなら `-1` である。応答は `emet_buffer_free` で解放する（[ADR 0180](adr/0180-share-parsed-modules-between-entry-points.md)）。
  `data_types` は、読み込んだモジュールのうち入口のパッケージ（識別子が `"package"` か、`"package::"` で始まるもの）に属するものの、`private` でない `data` と `newtype` の宣言の配列で、モジュールの識別子の順、同じモジュールの中では宣言の順に並ぶ。
  依存パッケージ、標準ライブラリ、ホスト、Haskell の型は載らない。`"exports"` の問い合わせでは、`file` に何を指定しても、`emet.toml` が指す入口から求めた同じ一覧になり、`files` の無い `source` だけの問い合わせでは、そのソースを入口とみなす。
  要素は、`name`、`module`（値の `$data.module` と同じ文字列）、`file`（ホストが `files` に渡したキー）、`visibility`、`declaration_line`、`params`（型引数の名前の配列）、`constructors` を持つ。
  `constructors` の要素は、宣言の順に並び、`name`、`fields`、`result`（構築子が作る値の型）を持つ。`fields` の要素は `name`、`visibility`、`type` を持ち、レコードの欄でなければ `name` と `visibility` は `null` である。
  型の構造の `con` と `qual_con` は、その型を宣言したモジュールの識別子を `origin` に持つ。言語に組み込みの型、標準ライブラリの型、ホストが登録した型、Haskell から取り込んだ型、解決できなかった型では `null` である。
  ホストは、`origin` と型の名前の組を `data_types` の `module` と `name` の組に当てて宣言を引く。引けない型は、入口のパッケージの公開データ型ではない。
  取り込みの循環などで型を検査できないときは、`exports` と `data_types` の型を構文から作り、型の別名は展開しない。構文の誤りがあるモジュールの宣言は、どちらにも載らない。
  Rust では、`LoadedProgram::data_types()` が読み込みのときに求めた一覧（`DataTypeInfo`、`ConstructorInfo`、`ConstructorFieldInfo`）を返し、`EmbedEngine::query_data_types` が `query_exports` と同じ引数で一覧と診断を返す（[ADR 0184](adr/0184-return-data-declarations-with-exports.md)）。
  `emet_ide_query_cbor` は既存の 11 種の問い合わせに加えて `"annotations"`、`"exports"`（登録済み `host_modules` を反映した型解決および未解決時 `Decl::TypeSig` 構文フォールバックと、`"data_types"` および `"diagnostics"` 返却）、`"imports"`（`target_kind`、`module_path`、`relative_path`、`raw_target`、`items`、`empty`、`visibility`、および `line` 返却）、`"explain"`（`"code"` で `DiagnosticRegistry::builtin()` を小文字正規化検索）、および `"inlay_hints"`（`"code_actions"` と同じ `line`、`character`、`end_line`、`end_character` の範囲で、言語サーバーと同じヒントを `{ line, character, label, tooltip? }` の配列として返す、[Emet ADR 0080](adr/0080-inlay-type-hints-for-local-binders.md)）を受け付け、`"document_symbols"` の各要素にも `"annotations"` 配列を出力し、`emet_explain_cbor` も同等の診断説明 CBOR を直接返す（[ADR 0033](adr/0033-declaration-annotations-and-structured-ide-queries.md)、[ADR 0034](adr/0034-c-abi-host-module-data-origin-and-explain.md)）。
  また、`emet_ide_query_cbor` の `"lint"` および LSP 経由の全問い合わせ（`"semantic_tokens"`、`"document_symbols"`、`"hover"`、`"definition"`、`"type_definition"`、`"references"`、`"completions"`、`"rename"`、`"code_actions"`、`"inlay_hints"`）は、エンジンに登録された `host_modules` と、`parse_eval_config` で解釈した `closure_only` および `allowed_effects`（省略時はエンジンの `EvalConfig` の値、既定は `false` と `None`）を型検査、フォールバック解析、およびスコープ解決へ伝播する（[ADR 0122](adr/0122-ide-queries-and-lint-host-modules.md)）。
  Rust API では `emet::lint::lint_project_with_provider_and_host_options` および `emet::scope::resolve_module_scope_with_deps_rel_and_host` を提供し、既存の公開シグネチャは後方互換を維持する（[ADR 0122](adr/0122-ide-queries-and-lint-host-modules.md)）。
  また `cargo build --target wasm32-wasip1 --lib --locked`（および `--release`）により、外部 WASI クレートおよび `wasi-libc` への依存なしで `wasm32-wasip1` 向け静的ライブラリ `libemet.a` を生成する（[ADR 0037](adr/0037-wasm32-wasip1-staticlib-support.md)）。
  同様に `x86_64-pc-windows-gnu` および `x86_64-pc-windows-msvc` ターゲット向けに `staticlib`（`libemet.a` または `emet.lib`）を生成し、`include/emet.h` の C ABI 関数群を公開する（[ADR 0097](adr/0097-support-windows-native-staticlib-and-ci.md)）。

## 非信頼入力ファジング基盤

外部入力境界の堅牢性を継続的に検証するため、本体ワークスペースから隔離した `cargo-fuzz`（libFuzzer）基盤を `fuzz/` に配置している（[ADR 0029](adr/0029-untrusted-input-fuzzing-and-ci.md)）。

- **隔離ワークスペースとツールチェーン固定**：`fuzz/Cargo.toml` は `[workspace] members = ["."]` によりルートから切り離し、`[dependencies]` を `libfuzzer-sys`（`0.4.13`）と `emet`（`path = ".."`）のみに限定して専用の `fuzz/Cargo.lock` で依存を固定している。ツールチェーンは `fuzz/nightly.txt`（`nightly-2026-11-01`）と `cargo-fuzz` `0.13.2` に固定し、可変成果物（`fuzz/target/`、`fuzz/corpus/`、`fuzz/artifacts/`）は `fuzz/.gitignore` で追跡対象外としている。
- **14 個のターゲットと共通実行上限**：`syntax_fmt`、`manifest_toml`、`cbor_decode`、`json_decode`、`peg_payload`、`mcor_decode`、`lsp_protocol`、`embed_cabi`、`dns_decode`、`x509_der_pem`、`tls_record`、`crypto_and_os`、`cst_fmt`、および `module_root` の 14 ターゲットを `fuzz/fuzz_targets/` に定義し、辞書（`fuzz/dict/`）と初期シード（`fuzz/seeds/`）を備えている。実行入口の `fuzz/run.sh` は第 1 コーパス引数に `fuzz/corpus/<target>` を渡し、全ターゲット共通の制限（`-max_len=20000 -timeout=10 -rss_limit_mb=2048 -malloc_limit_mb=256`）と `0` 秒以下の拒否を強制している。
- **構文木から整形までのターゲット**：`syntax_fmt` はソースの文字列から整形までを、`cst_fmt` は任意の構文木の CBOR から整形までを検査する（[Emet ADR 0070](adr/0070-fit-peg-hs-into-ci-and-fuzzing.md)）。
  `cst_fmt` の本体は公開関数 `emet::cst::fuzz_cst_format` で、通常のテストもこの関数を呼ぶ。
  この関数は、入力を `decode_peg_cbor` で復号し、構文木の葉のテキストをつないだソース、構文木、および構文エラーを `cst_to_module` に渡す。
  モジュールが得られ、`format_source_with_cst` が整形できたときは、その結果を `format_source` でもう一度整形し、同じ文字列になることを確かめる。
  辞書は `json_cbor.dict` で、初期シードは `tests/fixtures/adr0063/sources` の記録のソースから peg-hs で作った CBOR である。
- **構文木の根のターゲット**：`module_root` は、任意のバイト列のうち `validate_source_bytes` が受け入れるソースを解析し、構文木の根が `Module` であることを確かめる（[Emet ADR 0074](adr/0074-keep-syntax-recovery-from-failing-the-whole-module.md)）。
  本体は公開関数 `emet::cst::fuzz_module_root` で、通常のテストもこの関数を呼ぶ。
  この関数は既定の libpeghs と埋め込んだ文法で解析し、libpeghs が無い環境では何もしない。
  辞書は `syntax.dict` で、初期シードは `fuzz/seeds/module_root` の `.emet` のソースである。
- [定期ファジングワークフロー](../.github/workflows/fuzz-scheduled.yml) は毎日 03:23 JST（18:23 UTC）にデフォルトブランチの先頭を検査する。
  手動実行では選択した ref を検査する。
  全 14 ターゲットを個別の runner でビルドし、ビルドと実行を別々に計測する。
  各 runner は、ビルドの前に peg-hs をキャッシュから用意し、`syntax_fmt` と `cst_fmt` が解析と整形を通るようにする（[Emet ADR 0070](adr/0070-fit-peg-hs-into-ci-and-fuzzing.md)）。
  各ターゲットはコーパスをキャッシュで引き継ぎ、`--seeds` 付きで 600 秒ずつ実行し、生成されたクラッシュ成果物は失敗時にターゲット別に保存する。
  このワークフローは Issue を書かない。失敗したジョブは、報告のワークフローが、題 `定期の fuzz の失敗: <ジョブの名前>` の `ci-failure` の Issue にする（「性能予算と CI 運用」の節、[ADR 0083](adr/0083-report-scheduled-ci-failures-in-issues.md)）。
  プルリクエストと `main` への push では、通常 CI の Rust 検査と回帰テストを実行する（[ADR 0057](adr/0057-move-fuzz-to-nightly-ci.md)）。

## 性能予算と CI 運用

`emet` の応答性と CI 待機時間を継続的に監視するため、性能予算の一覧を [docs/budgets.md](budgets.md) に定めている（[ADR 0030](adr/0030-lsp-and-ci-performance-budgets.md)）。

- **LSP 応答予算（16 ms）**：リリースバイナリを `tests/fixtures/lsp_bench_202.emet`（`202` 行、トップレベル関数 `100` 本）に対して起動し、`scripts/bench/lsp-budget.sh` で `didChange`、`semanticTokens`、`hover`、および `completion` の各 `15` 回（ウォームアップ `3` 回後）の中央値を計測する。
  予算は各項目の中央値が `16` ms 以下であることとする。
  第 2 引数に `syntax-error` を渡すと、102 行目に構文エラーを一つ入れた `tests/fixtures/lsp_bench_202_syntax_error.txt` を計測する（[Emet ADR 0072](adr/0072-reuse-parses-of-top-level-declarations-in-the-language-server.md) A2）。
- PR CI の予算は、成功した非文書変更の初回試行直近 20 件のクリティカルパスの第 95 百分位で `300` s 以下とする。
  クリティカルパスは `classify` の所要時間と、実行された後続ジョブのうち最長の所要時間の合計とする（[ADR 0030](adr/0030-lsp-and-ci-performance-budgets.md)、[ADR 0053](adr/0053-split-pr-ci-rust-jobs.md)）。
- 固定版の `libpeghs` で 1600 段のプログラムを `emet check` するときの最大常駐メモリーは、スタックを 8176 KiB にして 1,000,000,000 バイト以下とする。`scripts/bench/check-memory.sh` が値をバイトで測る（[ADR 0176](adr/0176-sync-peg-hs-b4d5179.md)、[ADR 0178](adr/0178-report-peg-hs-memory-and-ci-failures-in-issues.md)）。
- [CI ワークフロー](../.github/workflows/ci.yml) は `rust-lint`、`rust-test`、二つの `rust-integration`、二つの WASI ジョブ、二つの `rust-stdlib`、`rust-lsp-budget`、`rust-musl`、`rust-windows` を `classify` の後で並列実行する。
  `rust-windows` は `windows-latest` 上で `peg-hs` CLI を準備したうえで、`x86_64-pc-windows-msvc` と `x86_64-pc-windows-gnu` の `clippy`、`staticlib`（`emet.lib` と `libemet.a`）生成、`cargo test --locked --lib` 全件、および `adr0097` と `adr0105` の結合テストを実行する（[ADR 0097](adr/0097-support-windows-native-staticlib-and-ci.md)、[ADR 0105](adr/0105-windows-native-and-slash-import-paths.md)）。
  結合テストのターゲットは Cargo メタデータから取得する。
  `adr0030` の LSP 回帰テストと `adr0037_native` のホスト OS 回帰テストは通常の結合テストに含める。
  `rust-wasi-core` は `rustc --test` で `adr0037` の検査バイナリを作り、WASI のビルドと静的ライブラリの検査を行う（[ADR 0060](adr/0060-remove-redundant-host-builds-from-ci.md)）。
  `adr0038` から `adr0041` は `rust-wasi-regressions` で実行する。
  WASI の二つのジョブは、それぞれの runner に `wasm32-wasip1` を用意する（[ADR 0059](adr/0059-split-wasi-integration-checks.md)）。
  プルリクエストでは、`rust-wasi-regressions` が `EMET_TEST_PROFILE=dev` を設定し、四つのターゲットを `--profile dev` で実行する。
  `main` への push では、`test` プロファイルで実行する。
  `EMET_TEST_PROFILE` は未設定か空なら `test` プロファイルを、`dev` なら `--profile dev` を選び、それ以外の値ではスクリプトが失敗する（[Emet ADR 0065](adr/0065-shorten-pr-ci-critical-path-jobs.md)）。
- 二つの `rust-stdlib` は、標準ライブラリの関数の表（`tests/adr0157/cases.tsv`）を、評価器、mSSA VM、ネイティブで動かす `adr0157` と、wasm32-wasip1 で動かす `adr0157_wasm` を受け持つ。後者は、`scripts/ci/install-wasmtime.sh` が SHA-256 を確かめて入れる wasmtime 50.0.1 を使い、`wasmtime` が無ければ失敗する（[ADR 0157](adr/0157-run-standard-functions-on-every-backend.md)）。
- 残りの通常のターゲットは、テストの実行時間を重みとして二つの `rust-integration` に配分する。
- 二つの `rust-integration` も、`scripts/ci/install-wasmtime.sh` で同じ wasmtime を入れ、ビルドした wasm を動かす試験に使う。`tests/support/wasmtime.rs` が、`EMET_WASMTIME`、または `PATH` の `wasmtime` を探し、動かなければ試験を失敗させる。手元でも同じである。ほかのファイルが `wasmtime` を探すと、`scripts/ci/test-native-test-targets.sh` が失敗する（[ADR 0162](adr/0162-run-wasm-tests-with-wasmtime-in-ci.md)）。
  重みは [重みの表](../scripts/ci/integration-test-weights.tsv) にあり、ターゲットの名前とミリ秒の整数を並べる。
  値は `test` プロファイルの CI のログに出る `finished in` の秒数の中央値で、表は計測したコミットと Actions の実行 ID を記録する。
  表にないターゲットの重みは、表にある現行のターゲットの重みの中央値（昇順で ⌈n/2⌉ 番目）とする。
  表にあるターゲットが一つもなければ、すべての重みを1とする。
  ターゲットを重みの降順、同じ重みでは名前の昇順に並べ、先頭から重みの合計が小さい方のジョブに入れる。
  合計が同じなら組0に入れる。
  重みがすべて1なら、この割り当ては名前順の偶奇と一致する。
  同じ名前が2行ある表や、正の整数でない重みを持つ表では、スクリプトは何も出力せずに失敗する（[Emet ADR 0065](adr/0065-shorten-pr-ci-critical-path-jobs.md)）。
- `rust-musl` 以外のネイティブジョブのキャッシュ対象は Cargo レジストリと Git 依存である。
  `rust-musl` は `+crt-static` の静的 `musl` バイナリをビルドし、`libc`、`libssl`、`libcrypto`、`libresolv` への動的依存が無いことを確かめ、`musl` 向けの `adr0007` と `adr0010` を実行する。
  プルリクエストでは、二つのテストをバイナリと同じ `RUSTFLAGS` と `--profile dev` で実行する。
  その前に `--no-run --message-format=json` の出力を `scripts/ci/musl-library-reuse.sh` に渡し、テストの段階で Emet のライブラリを再コンパイルしないことを確かめる。
  `main` への push では、`test` プロファイルで実行する。
  `wasm32-wasip1` の `clippy`、ビルド、`libemet.a` の検査は `rust-musl` では行わず、`rust-wasi-core` が担う（[Emet ADR 0065](adr/0065-shorten-pr-ci-critical-path-jobs.md)）。
  `rust-musl` は Cargo レジストリ、Git 依存、`target` をキャッシュする。
  鍵は `rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock` のハッシュだけから作る。
  プルリクエストでは `actions/cache/restore` で復元だけを行い、`main` への push ではジョブの最後に `actions/cache/save` で保存する（[Emet ADR 0066](adr/0066-keep-the-musl-target-cache-and-save-it-only-on-main.md)）。
  `musl` 向けのテストはソースを解析するので、`rust-musl` はテストの前に、`actions/cache` でキャッシュした peg-hs の外部 CLI を用意する。
  この peg-hs のキャッシュは Rust のキャッシュとは別で、[Emet ADR 0066](adr/0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の決まりの対象にしない。
  `rust-musl` に、Rust のキャッシュの対象を持つ `actions/cache` の段は無い（[Emet ADR 0070](adr/0070-fit-peg-hs-into-ci-and-fuzzing.md)）。
- `rust-lsp-budget` は同一チェックアウトのリリースバイナリの絶対パスを `scripts/ci/validate-budgets.sh` に渡す。
  このスクリプトは LSP の 4 項目の応答中央値を計測し、16 ms を超えた項目ごとに、項目の名前、計測の値、上限を GitHub Actions の警告の行（`::warning::`）に書く。
  予算の超過では、ジョブは失敗しない。
  計測の行の形が崩れているとき、上限が 16 でないとき、項目が欠けたり重なったりしているとき、値が数でないとき、想定外の計測の行があるときは、ジョブは失敗する。
  模擬 CI 履歴（`count: 20`、`p95: 300`）では計測結果の構造を検査し、値が違うときも失敗する（[ADR 0060](adr/0060-remove-redundant-host-builds-from-ci.md)、[Emet ADR 0073](adr/0073-report-lsp-budget-overruns-without-failing-ci.md)）。
  PR CI の結合テストは LSP の応答時間を上限と比べない。
  予算の超過を `budget-violation` Issue にするのは Budget CI だけで、[CI ワークフロー](../.github/workflows/ci.yml) は `issues: write` の権限を持たない（[Emet ADR 0073](adr/0073-report-lsp-budget-overruns-without-failing-ci.md)）。
- **3 段分離の予算監視ワークフロー**：[Budget CI ワークフロー](../.github/workflows/budget-ci.yml) は `CI` の `workflow_run` 完了後、毎日、および `workflow_dispatch` 時に、`collect`（`actions: read`、`scripts/ci/ci-latency.sh collect`）、`measure`（トークン非保持および `persist-credentials: false` で `bin/budget-check --measure-to`）、および `report`（対象リポジトリ非チェックアウトかつ `issues: write` で `bin/budget-check --report-from`）の 3 段で `budget-violation` Issue を追跡する。日次と手動起動では CI 履歴が 0 件でもメモリーの計測を続ける（[ADR 0178](adr/0178-report-peg-hs-memory-and-ci-failures-in-issues.md)）。
- **定期のワークフローの失敗の報告**：[報告のワークフロー](../.github/workflows/ci-failure.yml) は、定期または手動で起動したワークフローの失敗したジョブを、ラベル `ci-failure` の Issue にする（[ADR 0083](adr/0083-report-scheduled-ci-failures-in-issues.md)、[ADR 0178](adr/0178-report-peg-hs-memory-and-ci-failures-in-issues.md)、[dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md)）。
  このワークフローは、`on.workflow_run` で、`on.schedule` を持つすべてのワークフロー（`Scheduled fuzzing`、`Formal`、`Budget CI`）と手動起動した `CI` の完了を受ける。
  動くのは、見張るワークフローの実行が `main` の上の `schedule` か `workflow_dispatch` の実行で、結論が `cancelled` でないときだけである。プルリクエストの `Formal` の実行は報告しない。
  ジョブの権限は `actions: read`、`contents: read`、`issues: write` だけで、打ち切りは 5 分である。
  ジョブは、dotfiles を 40 桁のコミットに固定して `.ci-tools` にチェックアウトし、`Scheduled fuzzing` の実行では `bin/report-ci-failure --run <実行の番号> fuzz` を、`Formal`、`Budget CI`、`CI` の実行では `bin/report-ci-failure --run <実行の番号> scheduled` を動かす。
  このスクリプトは、実行の中で結論が `success`、`skipped`、`neutral` のどれでもないジョブごとに、Issue を作るか、同じ題の開いた Issue のうち番号の最も小さいものにコメントを足す。Issue は閉じない。
  Emet のリポジトリはチェックアウトせず、ビルド、テスト、`cargo` は動かさない。
  見張られるワークフローは書き込みの権限を持たず、このワークフローのほかに `issues: write` を持つジョブは Budget CI と Emet [ADR 0177](adr/0177-judge-comparison-cost-by-instructions.md) A2 の比較ワークフローの `report` だけである（[ADR 0179](adr/0179-report-comparison-instruction-benchmark-failures.md)）。
  Budget CI も、同じコミットの dotfiles を使う。
  `scripts/ci/test-ci-failure-workflow.sh` が、通常 CI の `rust-lint` のジョブで、これらの性質を確かめる。
- **比較の命令数の一回限りの検査**：[比較ワークフロー](../.github/workflows/adr0177-comparison.yml) は `workflow_dispatch` で、Emet [ADR 0177](adr/0177-judge-comparison-cost-by-instructions.md) A2 の固定した変更前後を同じ macOS arm64 runner で計る。
  計測ジョブは六つの処理を各 11 回ずつ交互に計り、揺れと許容幅を判定する。
  未判定または超過なら、別の `report` ジョブが固定した dotfiles の `report-ci-failure bench 'ADR 0177 A2'` で `ci-failure` Issue に記録し、ワークフローも失敗する（[ADR 0179](adr/0179-report-comparison-instruction-benchmark-failures.md)）。
  PR ごとや定期実行では、この比較を行わない。
- **CI で確かめる受けいれ条件の扱い**：CI で確かめる受けいれ条件は、結果を待たずに ADR を採択し、満たさないことを Issue で追う（[ADR 0083](adr/0083-report-scheduled-ci-failures-in-issues.md)、[dotfiles ADR 0166](https://github.com/tett23/dotfiles/blob/master/docs/adr/0166-accept-adrs-with-measured-conditions.md)）。
  数の条件は予算の一覧の行にし、Budget CI の `bin/budget-check` が `budget-violation` の Issue で追う。[ADR 0057](adr/0057-move-fuzz-to-nightly-ci.md) の A3、[ADR 0060](adr/0060-remove-redundant-host-builds-from-ci.md) の A4、[Emet ADR 0065](adr/0065-shorten-pr-ci-critical-path-jobs.md) の A8（いずれもクリティカルパスの第 95 百分位が 300 s 以下）は、予算の一覧の「プルリクエスト CI 所要時間」の行が追う。
  定期のワークフローのジョブの成否で決まる条件は、上の `ci-failure` の Issue で追う。
  CI の構成を何組か並べて比べる条件のうち、[ADR 0060](adr/0060-remove-redundant-host-builds-from-ci.md) の A2 と A3 は、[3組の比較](research/2026-12-13-pr-ci-split-and-rust-profiling.md#wasi-と-lsp-のホストビルド削減)で確かめた。
  [Emet ADR 0065](adr/0065-shorten-pr-ci-critical-path-jobs.md) の A1〜A6 と [Emet ADR 0066](adr/0066-keep-the-musl-target-cache-and-save-it-only-on-main.md) の A3 は、比べるワークフローと判定のスクリプトを ADR で決めておらず、この二つの ADR は結果を待つ。

文書検査の `adr` ジョブは、adr-guard v0.14.0 を使う（[ADR 0042](adr/0042-update-adr-guard-to-v0.14.0.md)）。

## ADR 一覧

- [ADR 0001: 言語核と構文および数値と評価モデルの確定](adr/0001-language-core-syntax-and-evaluation.md)（`superseded`、無名ラムダ式を実装しないことを [ADR 0079](adr/0079-lambda-expressions.md) が置き換える）
- [ADR 0002: `emet.toml` と Rust 準拠のモジュール解決規則](adr/0002-project-manifest-and-module-resolution.md)（`superseded`）
- [ADR 0003: 型クラス、高階カインド、GADTs、依存型、精製型、および `assume` の型システム](adr/0003-type-system-hkt-dependent-refinements.md)（`superseded`、カインド体系を [ADR 0076](adr/0076-add-rank-n-types-and-type-operators.md)、[ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md)、[ADR 0078](adr/0078-prenex-kind-polymorphism.md) が補う）
- [ADR 0004: Koka 風 Algebraic Effect と開放行変数明示記法および未処理エフェクト検査](adr/0004-algebraic-effects-and-open-row-syntax.md)（`superseded`、行を型の適用の引数に置けることを [ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md) が補う）
- [ADR 0005: 診断設計原則と `E` と 5 桁のコード体系および `emet explain`](adr/0005-diagnostic-principles-and-explain.md)（`superseded`）
- [ADR 0006: 木構造評価器からコンパイル基盤への段階移行、CLI 体系、および形式検証計画](adr/0006-evaluator-to-compiler-transition-cli-and-verification.md)（`superseded`）
- [ADR 0007: Haskell 準拠の標準ライブラリと libc および OpenSSL 非依存のランタイム基盤](adr/0007-standard-library-and-independent-runtime.md)（`superseded`）
- [ADR 0008: 本体統合の標準テストライブラリ、`emet test`、およびバイナリ実行履歴最適化](adr/0008-integrated-testing-library-and-parallel-runner.md)（`superseded`）
- [ADR 0009: パス封じ込め強制、パーサ再帰深度上限、および境界形式検証](adr/0009-sandbox-path-containment-and-recursion-bounds.md)（`accepted`）
- [ADR 0010: Linux 完全 libc 非依存システムコール境界、インメモリ vDSO 解決、および macOS 信頼検証統合](adr/0010-linux-syscall-vdso-and-macos-trust.md)（`superseded`）
- [ADR 0011: Go 準拠 DNS リゾルバの DoS およびスプーフィング対策と解決網羅テスト](adr/0011-dns-resolver-dos-and-spoofing-hardening.md)（`accepted`）
- [ADR 0012: 暗号プリミティブの定数時間実装、正規 DER 検証、および外部既知ベクタ完全検証](adr/0012-constant-time-crypto-and-kat-vectors.md)（`accepted`）
- [ADR 0013: TLS 1.2/1.3 および X.509 脆弱性修正、コーパス適合検証統合、ならびに状態遷移形式検証](adr/0013-tls-x509-security-fixes-and-corpus-verification.md)（`accepted`）
- [ADR 0014: テストランナー実タイムアウトと状態機械検証強化、CI ツールチェーン固定、および並列形式仕様拡張](adr/0014-test-runner-timeout-ci-pinning-and-formal-guards.md)（`accepted`）
- [ADR 0015: PR 時形式検証実行、夜間定期検証、および失敗時 Issue 自動起票の CI 運用](adr/0015-ci-formal-verification-and-nightly-issues.md)（`accepted`）
- [ADR 0016: バイナリ形式 `mcore-ir` の生成、`--emit mcore-ir`、および形式検証](adr/0016-emit-binary-mcore-ir.md)（`superseded`）
- [ADR 0017: フル言語機能対応の `mcore-ir` 降下、パッケージ単位解決、およびバックエンド連携](adr/0017-full-language-mcore-ir-lowering-and-package-build.md)（`superseded`）
- [ADR 0018: `peg-hs` rc8 の CBOR 形式 CST と AST の復号および外部パーサ連携](adr/0018-peg-hs-rc8-cbor-cst-ast-decoding.md)（`superseded`）
- [ADR 0019: ロスレス CST フォーマッタの完全化と構造改行およびレイアウト整合](adr/0019-lossless-cst-formatter-and-layout-completion.md)（`superseded`）
- [ADR 0020: スコープ解決とパッケージ横断検査を備えたリンタの完全化](adr/0020-scope-resolved-linter-and-package-analysis.md)（`superseded`）
- [ADR 0021: LSP の全機能実装とワークスペース解決および UTF-16 位置整合](adr/0021-lsp-full-features-workspace-and-utf16.md)（`accepted`）
- [ADR 0022: REPL の対話支援完成と欠落ホストエフェクト実装](adr/0022-repl-completion-imports-and-missing-host-effects.md)（`accepted`）
- [ADR 0023: 内蔵ビルド経路のパッケージ統合および WASI とネイティブターゲット境界の明確化](adr/0023-builtin-package-wasm-build-and-target-boundaries.md)（`superseded`）
- [ADR 0024: Golem 組み込み向けライブラリ API、仮想ファイルシステム、および C ABI 境界](adr/0024-embeddable-library-api-vfs-and-golem-c-abi.md)（`superseded`）
- [ADR 0025: `mimoid` クレートのライブラリ統合、`MCOR` v2 対応、および埋め込み AOT コンパイル API](adr/0025-mimoid-library-backend-and-mcor-v2.md)（`superseded`）
- [ADR 0026: `peg-hs` rc10 ライブラリ（`libpeghs`）の C ABI 統合とインプロセス解析](adr/0026-peg-hs-rc10-libpeghs-integration.md)（`accepted`）
- [ADR 0027: `mimoid` 最新 PoC（`ADR 0019`–`ADR 0023`）への追従と `MCOR` v2 拡張統合](adr/0027-mimoid-poc-sync-and-mcor-v2-extensions.md)（`superseded`、[ADR 0038](adr/0038-mimoid-head-sync-and-compile-options.md) により補足）
- [ADR 0028: 空の取り込み構文 `import M ()` および `import "<path>" ()` の導入と解決および整形整合](adr/0028-empty-import-syntax-and-semantics.md)（`accepted`）
- [ADR 0029: 非信頼入力に対するファジング基盤の導入と境界検証](adr/0029-untrusted-input-fuzzing-and-ci.md)（`superseded`、PR と main プッシュ時の割り当てを [ADR 0055](adr/0055-share-pr-fuzz-builds.md) で更新し、[ADR 0057](adr/0057-move-fuzz-to-nightly-ci.md) で夜間に移管し、対象の数を [ADR 0070](adr/0070-fit-peg-hs-into-ci-and-fuzzing.md) で 13 に更新）
- [ADR 0030: LSP 応答予算（16 ms）と PR CI 予算（300 s）の設定および非破壊高速化](adr/0030-lsp-and-ci-performance-budgets.md)（`superseded`、ネイティブ CI の割り当てを [ADR 0053](adr/0053-split-pr-ci-rust-jobs.md) で置換）
- [ADR 0031: 標準ライブラリの拡充および Golem 固有型の非予約化](adr/0031-complete-stdlib-and-unreserve-golem-types.md)（`accepted`）
- [ADR 0032: ホスト公開種別宣言、キーワード引数、およびコマンド形式呼び出し API の導入](adr/0032-host-command-exports-and-keyword-args.md)（`superseded`、[ADR 0033](adr/0033-declaration-annotations-and-structured-ide-queries.md) により置換）
- [ADR 0033: 汎用宣言注釈構文 `@name(...)`、公開シグネチャ構造、および取り込み一覧の IDE 問い合わせ拡張](adr/0033-declaration-annotations-and-structured-ide-queries.md)（`accepted`）
- [ADR 0034: C ABI ホストモジュール登録および関数呼び戻し、`$data` 定義モジュール修飾、および `explain` C ABI の導入](adr/0034-c-abi-host-module-data-origin-and-explain.md)（`accepted`）
- [ADR 0035: 取り込み解決、網羅性検査、および名前衝突診断の修正と閉包検査およびロード時エフェクト検証](adr/0035-module-imports-exhaustiveness-and-load-time-effects.md)（`accepted`）
- [ADR 0036: Golem 連携向け `List` および `String` 標準ライブラリ関数 11 種の完備](adr/0036-golem-stdlib-list-and-string-functions.md)（`accepted`）
- [ADR 0037: `wasm32-wasip1` ターゲット向け静的ライブラリ（`staticlib`）対応](adr/0037-wasm32-wasip1-staticlib-support.md)（`accepted`）
- [ADR 0038: `mimoid` HEAD（`ADR 0026`–`ADR 0032`）への追従および `CompileOptions` 構築更新](adr/0038-mimoid-head-sync-and-compile-options.md)（`superseded`、固定リビジョンは [Emet ADR 0061](adr/0061-sync-mimoid-head.md) により更新）
- [ADR 0039: Emet 組み込みプロファイラ（コンパイルパイプライン、LSP 解析、および CEK 評価器）](adr/0039-builtin-pipeline-lsp-and-eval-profiler.md)（`accepted`）
- [ADR 0040: 型検査、フォーマッタ、`mCore`、LSP、および CEK 評価器の非破壊高速化](adr/0040-frontend-formatter-eval-and-lsp-optimizations.md)（`accepted`）
- [ADR 0041: CEK 評価器の非複製共有式 IR、継続スライス化、および環境キャッシュ](adr/0041-cek-eval-non-cloning-ir-and-env-cache.md)（`accepted`）
- [ADR 0042: adr-guard を v0.14.0 に更新する](adr/0042-update-adr-guard-to-v0.14.0.md)（`accepted`）
- [ADR 0043: Haskell Prelude 準拠関数の追加および `std` からの無修飾再公開拡充](adr/0043-expand-prelude-from-haskell-and-std.md)（`accepted`）
- [ADR 0046: 標準ライブラリの使い方を Emet のテストで示す](adr/0046-executable-examples.md)（`accepted`）
- [ADR 0047: emet test で人間向け表示と AI 向けの短い失敗報告を選ぶ](adr/0047-compact-test-output.md)（`accepted`）
- [ADR 0048: 自然数上の関数モデルについて帰納法の証明を検査する](adr/0048-check-inductive-contracts.md)（`accepted`）
- [ADR 0049: 局所 where の定義と評価環境の強参照の循環を断つ](adr/0049-break-local-where-reference-cycles.md)（`superseded`、「サンクの評価と凍結」の凍結の決定は [ADR 0082](adr/0082-freeze-unevaluated-where-bindings-in-test-closures.md) が置き換える）
- [ADR 0050: コンパイラプラグマ構文の禁止と診断コード E01015 の定義](adr/0050-disallow-compiler-pragmas.md)（`accepted`）
- [ADR 0051: Bytes と ByteString の不変バッファを共有する](adr/0051-share-bytes-and-bytestring-storage.md)（`accepted`）
- [ADR 0052: 遅延して関数を適用する型クラスのコールバックを純粋にする](adr/0052-pure-typeclass-adapter-callbacks.md)（`accepted`）
- [ADR 0060: WASI と LSP の専用ジョブから重複するホストビルドを除く](adr/0060-remove-redundant-host-builds-from-ci.md)（`superseded`、LSP の予算の超過で失敗させる判定は [ADR 0073](adr/0073-report-lsp-budget-overruns-without-failing-ci.md) が置き換える）
- [ADR 0063: ソースの構文解析を peg-hs に置き換える](adr/0063-parse-sources-with-peg-hs.md)（`superseded`、不変条件 I1、I2、I9 は [ADR 0068](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md) が、「ファジング、CI、文書」の musl、ファジング、`wasm32-wasip1` の手順は [ADR 0070](adr/0070-fit-peg-hs-into-ci-and-fuzzing.md) が置き換える）
- [ADR 0068: 回復の一致をゆるめ、構文木を再帰なしでたどる](adr/0068-loosen-recovery-parity-and-traverse-trees-without-recursion.md)（`accepted`）
- [ADR 0070: peg-hs を musl の CI とファジングに組み込む](adr/0070-fit-peg-hs-into-ci-and-fuzzing.md)（`superseded`）
- [ADR 0073: LSP の予算の超過で PR の CI を落とさず、issue で知らせる](adr/0073-report-lsp-budget-overruns-without-failing-ci.md)（`accepted`）
- [ADR 0074: 構文エラーからの回復が、モジュールの全体の失敗にならないようにする](adr/0074-keep-syntax-recovery-from-failing-the-whole-module.md)（`accepted`）
- [ADR 0075: 言語サーバーで、構文エラーより後ろの宣言もシンボルと名前の解決に使う](adr/0075-use-declarations-after-syntax-errors-in-the-language-server.md)（`accepted`）
- [ADR 0076: System Fω の型（ランク N の全称型と型演算子）を入れる](adr/0076-add-rank-n-types-and-type-operators.md)（`superseded`、実装すること 7 のカインドの扱いを [ADR 0077](adr/0077-row-kind-and-row-parameterized-types.md) と [ADR 0078](adr/0078-prenex-kind-polymorphism.md) が補う）
- [ADR 0077: 行のカインドと、行をパラメータに取る型](adr/0077-row-kind-and-row-parameterized-types.md)（`accepted`）
- [ADR 0078: 宣言の先頭で量化するカインド多相](adr/0078-prenex-kind-polymorphism.md)（`accepted`）
- [ADR 0079: 式のラムダ](adr/0079-lambda-expressions.md)（`accepted`）
- [ADR 0081: ハンドラが捨てた評価中のサンクを未評価に戻し、スレッド間の要求の手順を決める](adr/0081-release-busy-thunks-dropped-by-handlers.md)（`superseded`、評価中のセルの要求を循環とする条件を [ADR 0190](adr/0190-judge-a-cycle-by-what-can-still-resume.md) が置き換える）
- [ADR 0082: テストの関数に捕捉された where の未評価の束縛と局所関数を凍結で失わない](adr/0082-freeze-unevaluated-where-bindings-in-test-closures.md)（`accepted`）
- [ADR 0084: `tasty` および `falsify` 準拠と依存型、精製型、`Row` カインド統合型テスト基盤の拡充](adr/0084-tasty-falsify-dependent-pbt-and-test-framework.md)（`accepted`）
- [ADR 0085: `containers` 平衡木化、`Array` / `Ix`、エフェクトベース可変配列、依存型コレクションの拡充](adr/0085-containers-arrays-and-effectful-mutable-collections.md)（`accepted`）
- [ADR 0086: 行多相レコードと `DerivingVia` および構造的 `deriving` 機構の導入](adr/0086-row-polymorphic-records-and-deriving-via.md)（`accepted`）
- [ADR 0087: 数量型（QTT `0` / `1` / `ω`）と依存パターン照合拡張（`with` 抽象、`absurd`、`OrPatterns`）](adr/0087-qtt-multiplicities-and-dependent-pattern-extensions.md)（`accepted`）
- [ADR 0088: 代数的エフェクトの Evidence Passing 変換と Perceus 再利用最適化](adr/0088-evidence-passing-effects-and-perceus-reuse.md)（`superseded`）
- [ADR 0089: peg-hs を上流の現在 HEAD（cd37a7c）へ更新する](adr/0089-sync-peg-hs-head.md)（`accepted`）
- [ADR 0091: Haskell 標準ライブラリ互換の拡充と Emet 型システムへの最適化](adr/0091-haskell-base-stdlib-parity-for-emet.md)（`accepted`）
- [ADR 0092: 高階関数型における QTT 多重度（%1 ->）の保持と検査](adr/0092-higher-order-qtt-function-multiplicities.md)（`accepted`）
- [ADR 0093: explain 診断コードの先頭 2 桁カテゴリ割当を確定する](adr/0093-diagnostic-code-prefix-allocation.md)（`accepted`）
- [ADR 0095: エントリ閉包指定と純粋 Wasm コンパイル制約検査を C FFI に追加する](adr/0095-entry-closure-and-pure-wasm-plugin-compilation.md)（`accepted`）
- [ADR 0096: peg-hs を HEAD（5d4e8fc）へ更新し highlight 生成機能に追従する](adr/0096-sync-peg-hs-head-and-highlight-generation.md)（`accepted`）
- [ADR 0097: Windows ネイティブターゲット向け静的ライブラリ対応と CI 検証](adr/0097-support-windows-native-staticlib-and-ci.md)（`accepted`）
- [ADR 0098: mimoid 最新 HEAD（755c177）への更新とマルチスレッド実行・並列コンパイル対応](adr/0098-sync-mimoid-multithreaded-runtime-and-parallel-loading.md)（`accepted`）
- [ADR 0099: where 節の複数等式網羅性検査の統合と Read Int インスタンス追加](adr/0099-where-equation-exhaustiveness-and-read-int.md)（`accepted`）
- [ADR 0100: peg-hs を HEAD（3ed752b）へ更新する](adr/0100-sync-peg-hs-3ed752b.md)（`accepted`）
- [ADR 0101: コンパイル可否のみを検査する check サブコマンドを追加する](adr/0101-add-check-subcommand.md)（`accepted`）
- [ADR 0103: mimoid 経由での無拡張 Haskell モジュール直接 import と相互再帰](adr/0103-import-haskell-modules-via-mimoid.md)（`accepted`）
- [ADR 0104: peg-hs を HEAD（15f8709）へ更新する](adr/0104-sync-peg-hs-15f8709.md)（`accepted`）
- [ADR 0105: Windows ネイティブ完全対応と import パス区切りの `/` 統一](adr/0105-windows-native-and-slash-import-paths.md)（`accepted`）
- [ADR 0106: peg-hs を HEAD（7b924e0）へ更新する](adr/0106-sync-peg-hs-7b924e0.md)（`accepted`）
- [ADR 0108: mimoid を HEAD（b631478）へ、peg-hs を HEAD（3ec8b81）へ更新する](adr/0108-sync-mimoid-and-peg-hs-head.md)（`accepted`）
- [ADR 0109: Emet mcore-ir への mimoid v2 プリミティブ（PrimOp 59..=65）と MCOR v2 フラグ（0x0020 / 0x0040）の統合](adr/0109-mcore-ir-mimoid-v2-primops-and-flags.md)（`accepted`）
- [ADR 0110: Haskell import 境界への ByteString と Text の型マッピングと変換ラッパの追加](adr/0110-haskell-import-bytestring-text-boundary.md)（`accepted`）
- [ADR 0111: Haskell import における安全な構文糖衣の許可、.cabal 参照、および依存パス指定の整理](adr/0111-haskell-import-safe-sugar-and-cabal-config.md)（`accepted`）
- [ADR 0112: Haskell 標準ライブラリ専用名前空間 `hs::` の導入](adr/0112-haskell-stdlib-namespace.md)（`accepted`）
- [ADR 0113: mimoid を 6400689 へ更新し mcore-ir の ValType タグ 6..=8 に対応する](adr/0113-sync-mimoid-6400689-and-mcore-valtype-tags.md)（`accepted`）
- [ADR 0114: ByteString、Bytes、Text、および Text.Encoding 組み込み演算のネイティブと Wasm 向け IR 降下](adr/0114-native-lowering-for-bytestring-and-text.md)（`accepted`）
- [ADR 0115: peg-runtime 無改造取り込みのための非ボックス化拡張と RankNTypes の許可および境界エクスポート制御](adr/0115-peg-runtime-unboxed-extensions-and-boundary-export.md)（`accepted`）
- [ADR 0116: mimoid（PatternGuards、PatternSynonyms、ViewPatterns 対応）への Emet 追従と統合検証](adr/0116-mimoid-peg-hs-haskell-syntax-and-pattern-guards.md)（`accepted`）
- [ADR 0117: mimoid（System.Directory と System.IO.Error 補完）への Emet 追従と制約記録](adr/0117-mimoid-system-directory-io-error-for-peg-grammar.md)（`accepted`）
- [ADR 0125: peg-hs を HEAD（758ba17）へ更新する](adr/0125-sync-peg-hs-758ba17.md)（`superseded`、不変条件の I1）
- [ADR 0147: ネイティブと wasm の比較を、型ごとの比較関数で計算する](adr/0147-compare-structured-values-natively.md)（`superseded`）
- [ADR 0152: 比較の演算子と標準ライブラリの比較に、`Eq` と `Ord` のインスタンスを使う](adr/0152-use-instances-in-comparison-operators.md)（`superseded-pending`）
- [ADR 0157: 標準ライブラリの純粋な関数を、全ての経路で動かす](adr/0157-run-standard-functions-on-every-backend.md)（`accepted-pending`）
- [ADR 0158: 正確な数の `2^4096` の上限を無くす](adr/0158-remove-the-4096-bit-limit-of-exact-numbers.md)（`superseded`）
- [ADR 0159: import した Haskell の一番上の値を、一度だけ評価する](adr/0159-evaluate-imported-haskell-values-once.md)（`superseded-pending`）
- [ADR 0160: Haskell の `ByteString` を、位置と長さを持つ値として変換する](adr/0160-convert-haskell-bytestring-with-offset.md)（`accepted`）
- [ADR 0161: エフェクトハンドラの変換を mimoid に任せ、操作をエフェクトの名前で見分ける](adr/0161-leave-effect-handlers-to-mimoid.md)（`accepted`）
- [ADR 0167: Haskell の依存の名前と版を `.cabal` から読み、mimoid に渡す](adr/0167-pass-cabal-package-versions-to-mimoid.md)（`accepted`）
- [ADR 0169: 単一スレッドの wasm のメモリーの上限は、ホストが決める](adr/0169-let-hosts-limit-single-threaded-wasm-memory.md)（`accepted`）
- [ADR 0170: Haskell の値を一度だけ評価するときの大きさを、合否の条件から記録に変える](adr/0170-record-the-size-of-shared-haskell-values.md)（`accepted`）
- [ADR 0175: wasm32-wasip1 で Haskell の出力を WASI に書く](adr/0175-write-haskell-output-through-wasi.md)（`accepted`）
- [ADR 0176: peg-hs を HEAD（b4d5179）へ更新し、`emet check` のメモリーを減らす](adr/0176-sync-peg-hs-b4d5179.md)（`accepted`）
- [ADR 0177](adr/0177-judge-comparison-cost-by-instructions.md)（`accepted`）
- [ADR 0178: peg-hs のメモリーと CI の成否を Issue で追う](adr/0178-report-peg-hs-memory-and-ci-failures-in-issues.md)（`accepted`）
- [ADR 0179: 比較の命令数の合否を一度だけ CI で確かめて issue に記録する](adr/0179-report-comparison-instruction-benchmark-failures.md)（`accepted`）
- [ADR 0180: 構文解析の結果を入口の間で共有し、読み込んだプログラムから公開関数の一覧を返す](adr/0180-share-parsed-modules-between-entry-points.md)（`accepted-pending`）
- [ADR 0183: 応答とステップの数を変えずに、評価器の命令数を減らす](adr/0183-reduce-evaluator-instructions-without-changing-steps.md)（`accepted-pending`）
- [ADR 0185: `length` の戻り値を `Nat` にし、`String.toInt`、`String.all`、`String.any` を足す](adr/0185-return-nat-from-length-and-add-string-to-int.md)（`accepted`）
- [ADR 0186: `Rat` 型の底の負の冪を、値の作られ方によらず計算する](adr/0186-use-the-static-type-of-the-base-of-a-power.md)（`accepted`）
- [ADR 0187: 選ばれない枝と、一つのパターンの変数の二度書きを、型検査の誤りにする](adr/0187-reject-unreachable-branches-and-repeated-pattern-variables.md)（`accepted`）
- [ADR 0188: `where` の 0 引数束縛を、フィールドと引数に置く前に評価する](adr/0188-evaluate-where-bindings-in-fields-and-arguments.md)（`accepted`）
- [ADR 0189: コンパイルしたコードでも、`where` の 0 引数束縛を使うときに一度だけ評価する](adr/0189-evaluate-where-bindings-when-requested-in-compiled-code.md)（`accepted-pending`）
- [ADR 0190: 中断した束縛の要求を、この先で再開しうるかで循環と判定する](adr/0190-judge-a-cycle-by-what-can-still-resume.md)（`accepted`）
