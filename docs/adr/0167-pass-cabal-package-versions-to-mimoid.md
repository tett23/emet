# ADR 0167: Haskell の依存の名前と版を `.cabal` から読み、mimoid に渡す

Status: accepted-pending

## 文脈

Haskell のパッケージは、自分の版を `Paths_<パッケージの名前>` というモジュールから読む。
このモジュールは、cabal が `.cabal` の `name` と `version` から作るもので、ソースには無い。

`tett23/mimoid ADR 0215`（提案中）は、名前と版を渡されたときに、mimoid がこのモジュールを作ると決める。
mimoid は `.cabal` を読まず、呼び出し元が `HaskellCompileOptions` の `packages` で渡す。
コマンドの `--package <名前>=<版>` に当たる。

Emet は `lang = "haskell"` の依存で mimoid を呼ぶので、名前と版を渡さなければならない。
この ADR は、その二つを Emet がどこから得るかを決める。

## 調査した事項

Emet の main `4d3ab5a` を読んだ。
行番号は、この版のものである。
調査は 2026-12-23 に行った。

### Emet の今の読みかた

- `emet.toml` の `[dependencies]` の表が受け付けるキーは、`version`、`path`、`lang` だけである（`src/manifest.rs:1485-1562`）。
  `lang = "haskell"` では `path` が要る。
- `version` は、`MAJOR.MINOR.PATCH` の形だけを受け付ける（`src/manifest.rs:1492`）。
  peg-hs の版は `0.1.0.0` のように四つの数なので、この形では書けない。
- `collect_haskell_dep_sources`（`src/haskell_import.rs:935`）は、`path` のディレクトリと、その一つ上から `.cabal` を探す。
  二つ以上あれば、曖昧の誤り（`E03006`）にする。
  無ければ、`.cabal` 無しで続ける。
- `parse_cabal_config`（同 `:1226`）は、行と字下げで `.cabal` を読む。
  読むのは、`default-extensions`、`default-language`、無名の `library` の `hs-source-dirs` である（[ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)、[ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)）。
  `name` と `version` は読み飛ばしている。
- 全ての Haskell の依存は、一つの `HaskellCompileOptions` で、まとめてコンパイルする（同 `:1734`）。
  誤りの場所を絞るための部分のコンパイルも、同じ値を使う。

### `name` と `version` の読みやすさ

`name` と `version` は、字下げの無い欄である。
次の規則を、手元の `.cabal` で試した。

- 字下げの無い `name:` と `version:` の、最初のものを読む。
- 値が次の行にあれば、字下げのある行から読む。
- `--` から後は捨てる。

この規則は、同じ欄が二つあるときと、値の後に `--` があるときに、Cabal と違う。
GHC 9.10.3 に付属の Cabal で確かめた。

| `.cabal` | Cabal |
| --- | --- |
| `version: 1.2` の後に `version: 1.3` | 警告を出し、`1.3` を使う |
| `version: 1.2 -- old` | 読み取りの誤り |
| `version:` の次の行に `1.2` | `1.2` |
| `version: 1234567890`（10 桁） | 読み取りの誤り |

| 対象 | 正しく読めた数 |
| --- | ---: |
| golem の全体が固定する外部のパッケージ。配布物の名前と版に一致するかを見た | 157 の全て |
| golem `506d9c2a2` の `modules` と、peg-hs `758ba17` の `packages`。名前がファイルの名前と一致し、版があるかを見た | 45 の全て |

試したのは、規則を写した Python のプログラムである。
Emet の実装では動かしていない。

### 使われかた

peg-hs で `Paths_*` を使うのは、`peg-cli` と `peg-clib` だけである。
Emet は今、この二つを拡張と C の関数のために取り込めない（[ADR 0118](0118-peg-hs-core-packages-e2e-integration.md) の I5）。
157 パッケージでは、skylighting と zip-archive の実行形式が使う。
このため、この ADR だけで新しく取り込めるようになるパッケージは、調べた範囲に無い。

## 実装すること

### 1. `.cabal` の `name` と `version` を読む

`parse_cabal_config` が、上の規則で `name` と `version` を読み、`CabalConfig` に持つ。
ただし、同じ欄が二つ以上あれば、Cabal と同じく最後のものを使う。
行の途中の `--` は、ほかの欄と同じ今の扱いのまま、そこから後を捨てる。
Cabal が拒む書きかたなので、cabal で作れるパッケージの結果は変わらない。
欄の名前は、大文字と小文字を区別しない。

`version` は、`tett23/mimoid ADR 0215` の 2 節と同じく、9 桁までの 0 以上の整数を `.` でつないだものとして読む。
余分な先頭の `0` は許さない。
その形でなければ、`.cabal` の名前を示して `E03006` にする。

`name` か `version` が無いときは、誤りにせず、このパッケージの名前と版を渡さない。
`Paths_*` を使わない依存は、今も名前と版の無い `.cabal` で動くからである。
`name` が、mimoid の受け付ける形（ASCII の英数字の並びを `-` でつなぎ、どの並びにも英字があるもの）でないときも、同じく渡さない。
Cabal は `é` のような名前も受け付けるので、渡すと、`Paths_*` を使わない依存まで mimoid の誤りになるためである。

どの `.cabal` を読むかは、今の決まりのまま変えない。
単一の `.hs` を指す依存も、`default-extensions` を読むものと同じ `.cabal` から読む。

### 2. mimoid に渡す

全ての Haskell の依存から名前と版を集め、`HaskellCompileOptions` の `packages` に入れる。
順は、名前の順とする。

- 名前と版が同じ組は、一つにまとめる。
  一つのパッケージの二つのディレクトリを、別の依存として書けるからである。
- 名前が同じで版が違えば、`E03006` にする。
  どの依存の `.cabal` が食い違うかを、二つとも示す。

標準ライブラリだけをコンパイルするときの指定（`std_opts`）には渡さない。

Emet は、`Paths_*` のソースを作らない。
依存のソースに `Paths_*` があれば、mimoid がそちらを使う。

### 3. 診断

`Paths_*` が見つからない mimoid の誤りには、`--package` を勧める `note` が付く。
Emet の利用者はこのオプションを使わないので、`note:` の行を除き、次の help に置き換える。
誤りの場所を絞る処理は、`note:` の行を除いた文面で比べる。

```text
error[E03006]: unknown module 'Paths_my_pkg'
help: this module is generated from the `name` and `version` of a `.cabal` file; no Haskell dependency has a `.cabal` file that names this package
```

### 4. mimoid の版

この変更は、`tett23/mimoid ADR 0215` の段 1 を含む版に、mimoid を上げる PR で入れる。

### 仕様書

`docs/specifications.md` の `lang = "haskell"` の説明に、`.cabal` から `name` と `version` も読むことと、`Paths_*` が使えることを書く。
README の説明は、読む欄を並べていないので変えない。

## 実装しないこと

- `emet.toml` に、Haskell のパッケージの名前と版を書くキーを足すこと。
- `lang = "haskell"` の依存の `version` を、`Paths_*` の版に使うこと。
- `.cabal` の `if`、`common`、波括弧の書きかたを読むこと。
  `name` と `version` は、これらの中に書けない。
- `Paths_*` の `getDataDir` などのための環境変数を、Emet が設定すること。
- Emet の `import` から `Paths_*` を直接に使うこと。
  依存の Haskell のモジュールの中だけで使える。

## 型とデータ構造

```rust
struct CabalConfig {
    default_extensions: Vec<String>,
    library_source_dirs: Option<Vec<String>>,
    /// `name` と `version` がそろっているときだけ `Some`（ADR 0167）。
    package: Option<HaskellPackageId>,
}

pub struct HaskellPackageId {
    pub name: String,
    pub version: Vec<u32>,
    /// 食い違いの診断に示す `.cabal` のパス。
    pub cabal_path: String,
}

pub struct HaskellDepSources {
    // 今のフィールド
    pub package: Option<HaskellPackageId>,
}
```

mimoid の `HaskellPackage` は、`mimoid-hs` を使わないビルドには無いので、Emet の型を別に置く。

## CLI の呼び出しとヘルプ

変えない。

## 不変条件

- I1: `.cabal` に `name` と `version` がある依存の中で `Paths_<名前>` を import すると、`version` は `.cabal` の値に等しい。
- I2: 同じ名前に、二つの版を渡さない。
- I3: `.cabal` が無い依存と、`name` か `version` が無いか、`name` が mimoid の受け付けない形の `.cabal` を持つ依存は、`Paths_*` を使わなければ、今と同じ結果になる。
- I4: 版の形の誤りと、版の食い違いは、`.cabal` のパスを示す `E03006` になる。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| `name: my-pkg`、`version: 0.1.0.0` と、`showVersion version` を返す関数 | `"0.1.0.0"` | I1 |
| `Name:   my-pkg` と、次の行に値がある `version:` | 同じ | I1 |
| `version: 1.2 -- old` | `1.2` | I1 |
| `version: 1.2` の後に `version: 1.3` | `1.3` | I1 |
| `cabal-version: 2.4` | `version` として読まない | I1 |
| `library` の後の、字下げのある `version:` という行 | 読まない | I1 |
| 一つのパッケージの `src` と `internal` を、二つの依存に書く | 通る | I2 |
| `name` が同じで、`version` が `1.0` と `1.1` の二つの依存 | 二つのパスを示す `E03006` | I2、I4 |
| `version: abc`、`version: 01`、`version: 1234567890` | `E03006` | I4 |
| `name: é` と `version: 1` で、`Paths_*` を使わない依存 | 今と同じ | I3 |
| `.cabal` が無い依存 | 今と同じ | I3 |
| `.cabal` が無い依存で `import Paths_x` | 3 節の help が付いた `E03006` | I3 |
| エディタで開いた、保存前の `.cabal` の版を変える | 変えた後の版 | I1 |

## 受けいれ条件

- A1: 不変条件の表の全ての入力が、aarch64-apple-darwin のネイティブと wasm32-wasip1 で期待のとおりになる。
- A2: `tests/adr0111.rs`、`tests/adr0118.rs`、`tests/adr0123.rs` が通る。

## テスト設計

`tests/adr0167.rs` に次の試験を置く。

- `adr0167_i1_paths_module_has_the_cabal_version`
- `adr0167_i1_reads_top_level_fields_only`
- `adr0167_i1_reads_the_overlay`
- `adr0167_i2_same_package_twice`
- `adr0167_i3_without_cabal_file`
- `adr0167_i3_name_mimoid_does_not_accept`
- `adr0167_i4_bad_and_conflicting_versions`

A1 は、上の試験を二つの対象で動かして確かめる。

`parse_cabal_config` の規則は、mimoid の版を上げる前に、単体の試験で確かめる。

## トレードオフ

### `emet.toml` に書く案

```toml
[dependencies.my-pkg]
path = "../my-pkg"
lang = "haskell"
haskell-version = "0.1.0.0"
```

`.cabal` が無い依存でも使える。
しかし、版を二か所に書くことになり、`.cabal` の版を上げたときに食い違う。
食い違っても誤りにならず、古い版を表示する。
Emet は、拡張とソースの場所を既に `.cabal` から読んでいるので、版だけを `emet.toml` に書かせる理由も無い。

`.cabal` の無い依存で `Paths_*` を使うものは、調べた範囲に無い。
要るときは、その依存に `name` と `version` だけの `.cabal` を置けばよい。

### 依存の `version` を使う案

新しいキーは要らない。
しかし、四つの数の版を書けず、Emet のパッケージの版と意味も違う。

### Emet が `Paths_*` のソースを作る案

mimoid の変更を待たずに済む。
しかし、同じモジュールを作る所が二つになり、`Data.Version` の形が変わると両方を直すことになる。

## 参考文献

- [ADR 0103](0103-import-haskell-modules-via-mimoid.md)
- [ADR 0111](0111-haskell-import-safe-sugar-and-cabal-config.md)
- [ADR 0118](0118-peg-hs-core-packages-e2e-integration.md)
- [ADR 0123](0123-mimoid-tuple-ord-ascii-escapes-and-cabal-source-dirs.md)
- `tett23/mimoid ADR 0215`（提案中）
- [Cabal User Guide: Package descriptions](https://cabal.readthedocs.io/en/stable/cabal-package-description-file.html)
