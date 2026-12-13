# ADR 0062: peg-hs と mimoid を現在の上流 HEAD にそろえる

Status: accepted-pending

## 文脈

指示者は、Emet で使う peg-hs と mimoid を上流の現在の HEAD に更新するよう求めた。
更新時に選んだコミットから CLI とライブラリを再現できるよう、どちらのリビジョンも固定する。

## 調査した事項

Emet の `main` の `a6f4170` では、[Emet ADR 0061](0061-sync-mimoid-head.md) に従って mimoid を `bc9577a` に固定している。
peg-hs は Cargo の依存ではない。
Emet は、[Emet ADR 0026](0026-peg-hs-rc10-libpeghs-integration.md) と [Emet ADR 0056](0056-read-peg-cbor-as-stream.md) に従い、外部 CLI または libpeghs を設定と環境から選ぶ。

`git ls-remote` で peg-hs の HEAD が `6643a4119444992d3e0ea0818041db06abeb0fe6`、mimoid の HEAD が `b620a21008682af91256ec03840c0c4cfae5c5f0` であることを確認した。
この peg-hs は CLI の CBOR 逐次出力を実装し、上流の `scripts/build-peghs.sh` で同じソースから C ライブラリをビルドできる。
mimoid の旧固定先と今回の HEAD の間では、`Cargo.toml` と `src/frontend_ir.rs` に変更がない。
差分には mSSA の未使用命令除去と、任意 feature `emet-frontend` 下の AST ストリーム入力が含まれる。

## 実装すること

mimoid の Git リビジョンを `b620a21008682af91256ec03840c0c4cfae5c5f0` に更新する。
Cargo でルートと fuzz のロックファイルを再生成し、内蔵バックエンドには引き続き `default-features = false` を使う。
採択時に [Emet ADR 0061](0061-sync-mimoid-head.md) の固定先を変更する箇所から本 ADR をたどれるようにする。

peg-hs は、開発者が明示して実行する `scripts/setup-peg-hs.sh <PREFIX>` で用意する。
スクリプトは Git で `6643a4119444992d3e0ea0818041db06abeb0fe6` を取得して照合し、同じソースから Cabal で CLI を、上流の `scripts/build-peghs.sh` でライブラリをビルドする。
既存のインストールに上書きしないよう、指定された未使用の `PREFIX` にだけ配置する。
CLI は `PREFIX/bin/peg-hs`、共有ライブラリとその隣接ライブラリは `PREFIX/lib/shared/`、静的ライブラリとヘッダーは上流の出力構成で配置する。
両方のビルドに成功した場合に、使用した Git リビジョンを `PREFIX/REVISION` に記録する。

外部 PEG 解析を呼び出すプログラムは、`emet::peg_json` の `PegHsConfig::peg_hs_path` または `PegHsConfig::libpeghs_path` に配置先を指定する。
継続して使う環境では、呼び出し元から `PEG_HS` または `LIBPEGHS` を指定する。
CLI を個別に試すときは `PegHsConfig::peg_hs_path` を明示する。
`emet` コマンドの標準のソース解析には、従来の Rust パーサを使う。
手順、配置先、両方のリビジョンを仕様書と英語・日本語の README に記載する。

## 不変条件

- I1: ルートと fuzz の `--locked` の解決結果は同じ mimoid リビジョンを使い、Cargo の直接依存と feature 構成を維持する。
- I2: セットアップ成功時に同じ peg-hs コミットから生成した CLI とライブラリを指定先に置き、既存の指定先は上書きしない。
- I3: Emet は固定した peg-hs の CLI から CBOR を逐次復号し、同じソースの libpeghs からバッファを復号する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| ルートと fuzz の locked 解決 | `b620a21` を使う | I1 |
| 未使用のセットアップ先 | `REVISION`、CLI、ライブラリを配置する | I2 |
| 既存のセットアップ先 | 既存のファイルを保ち、失敗する | I2 |
| 同じ文法と正常・回復可能な入力 | 外部 CLI と libpeghs から解析結果または診断を得る | I3 |

## 受けいれ条件

- A1: 更新した mimoid で、既存の Wasm、ネイティブ、埋め込み ABI のテストと通常の PR CI が通る。
- A2: セットアップで得た peg-hs のインタプリタ・コンパイル済み CLI と共有ライブラリを指定して、Emet が正常入力と回復可能な不正入力の CBOR を処理できる。

## テスト設計

I1 は既存の固定先を確かめるテストを先に新リビジョンへ更新して失敗を確認し、マニフェスト更新後にルートと fuzz の `cargo metadata --locked` と合わせて再実行する。
I2 は空いている場所と既存ディレクトリを使い、配置結果と `REVISION` を確認する。
A1 は既存のターゲット出力と ABI のテストを使う。
I3 と A2 は [Emet ADR 0056](0056-read-peg-cbor-as-stream.md) の逐次復号テストに加え、実物が読める最小の文法を `run_peg_hs_parse_cbor` に渡して、3経路の解析結果を照合する。
追加テストの識別子は `adr0062_i<番号>_` または `adr0062_a<番号>_` で始める。

## トレードオフ

peg-hs のセットアップには上流が指定する GHC と Cabal が必要になる。
セットアップを明示操作にすることで、普段の Rust ビルドと実行時の探索は従来の依存構成を保てる。

## 参考文献

- [peg-hs の固定先](https://github.com/tett23/peg-hs/commit/6643a4119444992d3e0ea0818041db06abeb0fe6)
- [peg-hs の libpeghs ビルド手順](https://github.com/tett23/peg-hs/blob/6643a4119444992d3e0ea0818041db06abeb0fe6/packages/peg-clib/README.md)
- [mimoid の固定先](https://github.com/tett23/mimoid/commit/b620a21008682af91256ec03840c0c4cfae5c5f0)
