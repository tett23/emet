# ADR 0068: 回復の一致をゆるめ、構文木を再帰なしでたどる

Status: accepted-pending

## 文脈

[ADR 0063](0063-parse-sources-with-peg-hs.md) は、手書きの構文解析器を peg-hs の文法に置き換える。
置き換えは二段で行う。
最初の段では新しい経路を足し、手書きの構文解析器の結果を記録として残す。
次の段では、手書きの構文解析器を消す。
[ADR 0063](0063-parse-sources-with-peg-hs.md) I1、I2、I9 は、比べる対象のすべてのソースで、新しい経路の `Module`、診断のコードと位置の列、整形の出力が記録と等しいことを求める。

最初の段の実装で、決め直すことが二つ見つかった。
一つ目は、構文の誤りを含むソースの扱いである。
このようなソースでは、回復の後の診断の個数と位置が記録と合わなかった。
二つ目は、構文木をたどる処理の深さである。
peg-hs の構文木は、括弧などの入れ子の一段ごとに多くの節を含む。
そのため、構文木の CBOR は [ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) の深さの上限 256 に収まらない。
再帰でたどると、既定の大きさのスタックにも収まらない。

この ADR は、誤りを含むソースで記録と比べる範囲をゆるめる。
また、CBOR の深さの上限とスタックの大きさを上げずに、言語の入れ子の上限 256 を保つ方法を決める。

## 用語

- 誤りのあるソース: 記録に一つ以上の診断があるソース。
- 誤りのないソース: 記録に診断が無いソース。
- 構文の入れ子の段数: 手書きの構文解析器が深さを数える構文の入れ子の段数。この構文は「実装すること」で定める。

## 調査した事項

### 構文木の CBOR の深さ

構文木の CBOR の深さを、[ADR 0063](0063-parse-sources-with-peg-hs.md) の最初の段の文法（ブランチ `feat/adr-0063-peg-hs-parser` のコミット `bf21999` の `grammar/Emet.hpeg`）で測った。
構文解析には、pin した peg-hs（`6643a41`）の `peg-hs parse --interpret --format cbor` を使った。
深さは、配列と map を一段として、根の項目を 1 段目と数える使い捨てのスクリプトで数えた。
`x = (1)` は 56 段、括弧を 2 段にしたソースは 78 段、10 段にしたソースは 254 段だった。
括弧一段ごとに 22 段深くなるので、CBOR の深さの上限 256 のままでは、括弧は 10 段までしか書けない。

### 手書きの構文解析器の入れ子の上限

手書きの構文解析器は、入れ子の深さを `MAX_SYNTAX_DEPTH = 256` で制限する（`src/syntax.rs:669`）。
深さは、`with_depth` か `enter_depth` を呼ぶ関数に入るたびに一段増える。
呼び出しは 42 行あり（`rg -n 'enter_depth\(\)|with_depth\(' src/syntax.rs` で数えた）、29 の関数に分かれる。
関数の一覧は「実装すること」の表に示す。
上限を超えようとしたときは、そのときのトークンの位置に、メッセージ `syntax nesting depth exceeds maximum of 256` の `E01009` を一度だけ出す（`src/syntax.rs:1984`-`1991`）。
`E01009` は、手書きの構文解析器が構文の誤り全般に使うコードで、67 か所で出す（[ADR 0063](0063-parse-sources-with-peg-hs.md) の調査）。
最初の段の変換（コミット `bf21999` の `src/cst.rs:282` の `nesting_depth`）は、開き括弧 `(`、`[`、`{` だけを数え、ほかの構文を数えない。

### 構文解析の結果を復号する経路

peg-hs の構文解析の結果の CBOR は、三つの経路で復号する。
外部 CLI の経路は、標準出力を `parse_cbor_reader` で逐次復号し、`decode_cbor_root` で `PegParseOutput` に変える（`src/peg_json.rs:1406`、[ADR 0056](0056-read-peg-cbor-as-stream.md)）。
libpeghs の経路は、返されたバッファを `decode_peg_payload` に渡す（`src/peg_json.rs:958`、[ADR 0026](0026-peg-hs-rc10-libpeghs-integration.md)）。
`decode_peg_payload` は CBOR を `decode_peg_cbor` に渡し、`decode_peg_cbor` は `parse_cbor` の結果を `decode_cbor_root` に渡す（`src/peg_json.rs:1018`-`1019`、`1059`）。
`decode_peg_auto` も `decode_peg_payload` を呼ぶ（`src/peg_json.rs:1064`-`1065`）。
[ADR 0063](0063-parse-sources-with-peg-hs.md) のコールバックの経路は、最初の段の実装で、ホストが返したバッファを同じく `src/cbor.rs` の復号器で復号する。
peg-hs の構文解析の結果のほかに `src/cbor.rs` の復号器を使うのは、C ABI の要求の復号（`src/ffi.rs` の 6 か所）などである。
`src/cbor.rs` の復号器は再帰で書かれ、`DEFAULT_MAX_CBOR_DEPTH = 256` を超える入れ子を拒否する（`src/cbor.rs:23`、`245`-`250`）。

### 記録と合わないソース

最初の段の実装を、比べる対象 1328 本で記録と比べた。
誤りのないソースのうち、新しい経路が診断を出したのは 1 本である。
これは `broken syntax ((((` だけのソースで、手書きの構文解析器は診断を出さずに宣言を捨てる。
新しい経路は、このソースで `E01009` を出す。
誤りのあるソースのうち、新しい経路が診断を出さなかったものは無い。

誤りのあるソースのうち 14 本で、診断の列が記録と合わなかった。
14 本の診断は、記録と新しい経路のどちらもすべて `E01009` である。
最初の診断が記録より後にあるソースは無かった。
14 本の内訳は次のとおりである。

| 原因 | 最初の診断が記録と等しい | 最初の診断が記録より前 |
| --- | --- | --- |
| 壊れた宣言注釈 | 7 本 | 5 本 |
| 回復の後の誤りの重複（改行や `}` の後） | 2 本 | 0 本 |

壊れた宣言注釈では、手書きの字句解析器が `@Upper` や `@123` を一つのトークンとして読み、続く行でも誤りを報告する。
新しい経路は、注釈の始まりで誤りを報告し、2 つ目以降の誤りの位置と個数が記録と違う。

## 実装すること

### 誤りのあるソースの比べ方

誤りのないソースは、今までどおり、`Module`、診断、整形の出力のすべてが記録と等しいことを求める。
ただし、手書きの構文解析器が診断を出さずに入力を捨てたソースは、手書きの構文解析器の欠陥として扱う。
このようなソースでは、新しい経路が `E01009` を出すことを求め、記録と比べない。
該当するソースは、テストの中に理由と並べて一覧にする。
最初の段の時点では、`broken syntax ((((` だけのソースが該当する。

誤りのあるソースでは、回復の細部を手書きの構文解析器に合わせない。
細部まで合わせると、文法が手書きの実装の回復をまねるための規則だらけになるためである。
新しい経路は一つ以上の診断を出し、診断のコードの集合は記録と等しく、最初の診断は記録の最初の診断より後にあってはならない。
2 つ目以降の診断の個数と位置、回復の後の `Module`、整形の出力は比べない。
最初の診断を記録より後に置かないので、利用者が最初に見る誤りは、手書きの構文解析器より遅れて出ることがない。

構文木のトークンのテキストをつなぐとソースに等しいこと（[ADR 0063](0063-parse-sources-with-peg-hs.md) I9 の前半）は、誤りのあるソースでも求める。
[ADR 0063](0063-parse-sources-with-peg-hs.md) の次の段は、この比べ方で比べる対象のすべてが通ったときに始める。

この ADR は、[ADR 0063](0063-parse-sources-with-peg-hs.md) I1、I2、I9 を、この ADR の I1 から I4 で置き換える。
この ADR を採択するときに、[ADR 0063](0063-parse-sources-with-peg-hs.md) のステータスの行を `superseded-pending` にし、不変条件の節を置き換えたことと、[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) I2 の一部を置き換えたことを記録する。

### 構文木を再帰なしでたどる

peg-hs の構文解析の結果の CBOR は、再帰を使わない復号器で復号する。
この復号器は三つの経路のどれでも使い、バイト列とリーダーの両方を受ける。
復号器は、入れ子の途中の状態をヒープの上の明示的なスタックに積み、入れ子の深さを制限しない。
CBOR の項目は一つにつき 1 バイト以上を読むので、スタックの長さは読んだバイト数を超えない。
そのため、復号に使う記憶の量は、今の復号器と同じく入力の大きさに比例する。
受け付ける CBOR の形と、拒否したときに出す `E01014` の診断は、今の復号器と同じにする。

構文木から `Module` への変換（`cst_to_module`）と、構文木を使う整形も、同じく明示的なスタックでたどる。
そのため、解析のために大きなスタックを持つスレッドを作らない。
wasm32 でも同じコードで動く。

言語の入れ子の上限は、今と同じ `MAX_SYNTAX_DEPTH = 256` とする。
peg-hs の構文木では、この上限を CBOR の段数でなく、構文の入れ子の段数で数える。
構文の入れ子の段数は、[ADR 0063](0063-parse-sources-with-peg-hs.md) の基準の版の `syntax.rs` で次の関数が読む構文に入るたびに、一段を数える。
これらは、`main`（`4b1ee3a`）の `syntax.rs` で `with_depth` か `enter_depth` を呼ぶ関数である。

| 分類 | 関数 |
| --- | --- |
| 式 | `parse_atom`、`parse_paren_or_tuple_expr`、`finish_tuple_expr`、`parse_list_expr`、`finish_binop`、`finish_pow_expr`、`finish_ternary`、`parse_neg_expr`、`parse_lazy_app`、`parse_assume_expr` |
| 型 | `parse_type_alias`、`finish_constrained_type`、`finish_fun_type`、`parse_effect_annotated_type`、`parse_dep_fun_type`、`parse_effect_paren_arg`、`parse_type_neg`、`parse_type_lazy`、`parse_refinement_type`、`parse_paren_or_tuple_type`、`finish_tuple_type` |
| パターン | `parse_pat`、`parse_pat_app`、`parse_record_pat`、`parse_pat_atom` |
| 種 | `parse_kind_expr`、`parse_kind_atom` |
| そのほか | `parse_annotation_value`、`parse_fun_eq_after_name` |

上限を超えたときは、手書きの構文解析器と同じく、超えようとしたトークンの位置に、同じメッセージの `E01009` を一度だけ出す。

`decode_peg_cbor`、`decode_peg_payload`、`decode_peg_auto` と、三つの経路の CBOR の復号は、新しい復号器を使う。
そのため、[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) I2 のうち、peg-hs の構文解析の結果を深さ 257 以上で拒否する部分は、この ADR が置き換える。
[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) の深さの上限 256 と `src/cbor.rs` の復号器は、C ABI の要求など、peg-hs の構文解析の結果を除く CBOR の復号に、今までどおり使う。
`formal/Cbor.lean` の既存の定理は変えない。

### 新しい復号器の停止性を証明する

新しい復号器の停止性を、[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) と同じく `formal/Cbor.lean`（Lean 4 v4.7.0）で証明する。
[ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md) の復号器は、残りの深さを燃料として減らすことで停止を示す（`decodeCborFuel`）。
新しい復号器は深さを制限しないので、燃料の代わりに、一歩ごとにトークンを一つ読むことで停止を示す。

Lean のモデルでは、既存の `CborToken` と `CborNode` を使う。
復号器は、入れ子の途中の状態（読みかけの配列や map と、残りの要素の数）を積んだリストと、残りのトークンの列を持つ。
一歩でトークンを一つ読み、スタックを更新する。
トークンの列についての構造的な再帰で定義し、`partial` と燃料を使わない。
そのため、Lean が定義を受理することが、どの入力でも停止することの証明になる。

証明する定理は次の三つである。

- 停止と結果の一意性: 復号器は、任意のトークンの列に対して、値と残りの列か、拒否のどちらかを返す。
- スタックの長さ: 途中のスタックの長さは、それまでに読んだトークンの数を超えない。
- 既存の復号器との一致: 深さが 256 以下の木を表すトークンの列では、新しい復号器と `decodeCborFuel maxCborDepth` が同じ結果を返す。

証明は、`lean-dependencies` の手順に従って進める。
定理の命題と定義を先に書き、証明を `sorry` で仮置きして、依存関係の設計を `docs/lean-dependencies.md` にまとめてレビューを受ける。
承認の後に `sorry` を証明に置き換え、`sorry` と `admit` が残っていないことを確かめる。

仕様書の CBOR 復号器の説明（`docs/specifications.md` の字句、レイアウト、構文規則の節）に、peg-hs の構文解析の結果は深さを制限しない復号器で読むことと、入れ子の上限の数え方を書く。

## 実装しないこと

- 構文木の節を減らすために、文法の規則を平らにすること。節を減らしても、入れ子一段ごとの CBOR の段数は 1 を超えるので、CBOR の深さの上限 256 では入れ子の上限 256 を表せない。
- 誤りのあるソースで、2 つ目以降の診断を手書きの構文解析器に合わせること。

## 型とデータ構造

新しい型は加えない。
peg-hs の構文解析の結果の復号は、`src/cbor.rs` の復号器と別の関数とする。
返す値は `src/cbor.rs` の復号器と同じ `JsonValue` で、`decode_cbor_root` に渡して `PegParseOutput` に変える。

```rust
/// peg-hs の `{cst, ast, errors}` の CBOR を、再帰を使わず、深さを制限せずに復号する。
pub(crate) fn parse_unbounded_cbor(bytes: &[u8]) -> Result<JsonValue, CborError>;
pub(crate) fn parse_unbounded_cbor_reader<R: std::io::BufRead>(reader: &mut R) -> Result<JsonValue, CborError>;
```

## 不変条件

- I1: 誤りのないソースのうち欠陥の一覧に無いものでは、`Module` の `Debug` 表現、診断の列、`format_source` の出力が記録と等しい。
- I2: 誤りのあるソースでは、新しい経路は一つ以上の診断を出し、診断のコードの集合は記録と等しく、最初の診断の位置は記録の最初の診断の位置より後にない。
- I3: 欠陥の一覧にあるソースでは、新しい経路は `E01009` の診断を出す。
- I4: 比べる対象の各ソースで、構文木のトークンのテキストをつなぐとソースに等しい。
- I5: 構文の入れ子が 256 段のソースは、入れ子の上限の診断（メッセージ `syntax nesting depth exceeds maximum of 256` の `E01009`）を出さずに解析でき、257 段のソースは、手書きの構文解析器と同じ位置に入れ子の上限の診断を一度だけ出す。
- I6: peg-hs の構文解析の結果の復号、`cst_to_module`、構文木を使う整形は、2 MiB のスタックを持つスレッドで、構文の入れ子が 257 段のソースでも溢れずに終わる。
- I7: 新しい復号器と `src/cbor.rs` の復号器は、深さが 256 以下の CBOR に同じ結果を返す。
- I8: `src/cbor.rs` の復号器は、今までどおり、深さが 256 を超える CBOR を拒否する。
- I9: `lean formal/Cbor.lean` は、新しい復号器の停止、スタックの長さ、既存の復号器との一致の三つの定理を、`sorry` と `admit` なしで受理する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| 空のソース | 記録と同じ空の `Module`、診断なし | I1, I4 |
| 誤りのない標準ライブラリの 70 ファイル | 記録と等しい | I1, I4 |
| 壊れた宣言注釈を含むソース | 最初の診断が記録と同じ位置か、それより前 | I2, I4 |
| `broken syntax ((((` だけのソース | `E01009` | I3, I4 |
| 括弧、リスト、型、パターン、種の入れ子がそれぞれ 1 段、256 段のソース | 入れ子の上限の診断なし | I5, I6 |
| 同じく 257 段のソース | 手書きの構文解析器と同じ位置に入れ子の上限の診断を一つ | I5, I6 |
| 深さ 1、256 の CBOR | 二つの復号器が同じ値を返す | I7 |
| 深さ 257 の CBOR を `src/cbor.rs` の復号器に渡す | 拒否する | I8 |
| 空のトークンの列、スカラー一つ、要素の数より短い配列 | 新しい復号器のモデルが拒否か値を返す | I9 |

## 受けいれ条件

- A1: [ADR 0063](0063-parse-sources-with-peg-hs.md) の最初の段の比べる対象のすべてのソースが、I1 から I4 で通る。
- A2: 解析の経路が、スタックの大きさを指定してスレッドを作らない。コードを読んで確かめ、PR に書く。
- A3: 仕様書に、誤りのあるソースの扱い、peg-hs の構文解析の結果の復号器、入れ子の上限の数え方を書く。

## テスト設計

[ADR 0063](0063-parse-sources-with-peg-hs.md) I1、I2、I9 を確かめるテストは、この ADR の不変条件を確かめるテストに置き換え、[ADR 0063](0063-parse-sources-with-peg-hs.md) の名前のテストを消す。
入れ子の上限のテストの期待値は、手書きの構文解析器があるうちに、同じソースを手書きの構文解析器で解析して記録に加える。

- `adr0068_i1_error_free_sources_match_records`: 誤りのないソースについて、`Module`、診断、整形の出力を比べる。
- `adr0068_i2_first_diagnostic_not_after_records`: 誤りのあるソースについて、診断のコードの集合と最初の診断の位置を比べる。
- `adr0068_i3_listed_hand_parser_defects_report_e01009`: 一覧にしたソースについて、`E01009` が出ることを確かめる。
- `adr0068_i4_tokens_concatenate_to_source`: すべてのソースについて、トークンのテキストをつなぐ。
- `adr0068_i5_nesting_limit_counts_syntax_levels`: 括弧、リスト、型、パターン、種の入れ子を 1、256、257 段にしたソースを解析し、入れ子の上限の診断の有無と位置を記録と比べる。表のほかの関数は、比べる対象のソースで I1 が確かめる。
- `adr0068_i6_traversal_fits_small_stack`: 2 MiB のスタックのスレッドで、257 段のソースを復号、変換、整形する。
- `adr0068_i7_decoders_agree_within_depth_256`: 深さ 1 と 256 の CBOR を二つの復号器に渡す。
- `adr0068_i8_cbor_decoder_depth_unchanged`: 深さ 257 の CBOR を `src/cbor.rs` の復号器に渡す。
- I9 は、Formal の `lean` ジョブが `lean formal/Cbor.lean` を実行し、`sorry` と `admit` が無いことを確かめる。定理の名前には `adr0068_i9_` を付ける。

## トレードオフ

誤りのあるソースで比べる範囲をゆるめると、回復の振る舞いが変わってもテストが通る。
最初の診断を記録より後に置かないので、利用者が最初に見る誤りは遅れない。
2 つ目以降の誤りの報告は、peg-hs のラベルと回復の規則で決まり、手書きの構文解析器の報告と違うことがある。

再帰を使わない復号と変換は、再帰で書くより長いコードになる。
その代わり、入れ子の深さで必要なスタックが変わらず、大きなスタックを持つスレッドも要らない。
CBOR の深さの上限 256 を peg-hs の構文木にも当てはめ、言語の入れ子の上限を括弧 10 段ほどに下げる案もあった。
この案は、手書きの構文解析器が受け付ける 11 段から 256 段の入れ子のソースを通さなくなるので、採らなかった。

## 参考文献

- [ADR 0018](0018-peg-hs-rc8-cbor-cst-ast-decoding.md)
- [ADR 0026](0026-peg-hs-rc10-libpeghs-integration.md)
- [ADR 0056](0056-read-peg-cbor-as-stream.md)
- [ADR 0063](0063-parse-sources-with-peg-hs.md)
- RFC 8949, Concise Binary Object Representation (CBOR): https://www.rfc-editor.org/rfc/rfc8949
