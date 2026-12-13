# ADR 0061: 内蔵 mimoid を上流の bc9577a に更新する

Status: superseded [{"part":"実装すること の mimoid 固定リビジョン","by":["docs/adr/0062-sync-peg-hs-and-mimoid-head.md"]},{"part":"不変条件 I1 の固定リビジョン","by":["docs/adr/0062-sync-peg-hs-and-mimoid-head.md"]}]

## 文脈

[Emet ADR 0038](0038-mimoid-head-sync-and-compile-options.md) は、内蔵コンパイラバックエンドの `mimoid` を Git の確定リビジョンに固定した。
メンテナーは、内蔵バックエンドを上流の現在の HEAD に更新するよう求めた。
Emet のビルドと CI で同じバックエンドを使うため、この更新でも確定リビジョンを固定する。

## 調査した事項

Emet の `main` の `a5cea48` では、`Cargo.toml` とルートおよび fuzz のロックファイルが `840acc992e32eb277ff0b87a64a1049c68bde672` を指している。
既存の `tests/adr0027.rs` と `tests/adr0038.rs` もこのリビジョンを検査している。

`git ls-remote https://github.com/tett23/mimoid HEAD` で、上流 HEAD が `bc9577af801014052b806afba49510cdae448b06` を指すことを確認した。
旧リビジョンとの差分には、mSSA の制御フロー簡略化、Darwin 静的アーカイブのメンバー整列修正、単純な制御フローの Wasm 直接構造化がある。
同じ差分で `Cargo.toml` と `src/frontend_ir.rs` に変更はなく、`CompileOptions` のフィールド定義も同じである。

## 実装すること

[Cargo.toml](../../Cargo.toml) の `mimoid` の `rev` を `bc9577af801014052b806afba49510cdae448b06` に更新する。
Cargo で [Cargo.lock](../../Cargo.lock) と [fuzz/Cargo.lock](../../fuzz/Cargo.lock) を同じリビジョンに更新する。
`default-features = false` とルートの単一依存を引き継ぐ。

Emet の内蔵経路で、既存の MCOR v1/v2 入力と CLI・埋め込み API の契約を引き継ぐ。
コード生成の更新によって成果物のバイト列や内部 IR が変わりうるため、実行結果、公開 ABI、ホストインポート、および既存の成果物形式を比較する。

採択時に [Emet ADR 0038](0038-mimoid-head-sync-and-compile-options.md) のリビジョンを指定した箇所と対応するテストの変更を本 ADR からたどれるようにする。
仕様書と英語・日本語の README に、今回採用するリビジョンを記載する。

## 不変条件

- I1: マニフェストと2つのロックファイルは同じ確定リビジョンの `mimoid` を参照し、ルートの依存と feature の構成を維持する。
- I2: 既存の MCOR v1/v2 フィクスチャを CLI と埋め込み API でコンパイルでき、既存の戻り値、公開 ABI、成果物形式の検査を通過する。

| 入力 | 期待 | 不変条件 |
| --- | --- | --- |
| ルートおよび fuzz の `--locked` による依存解決 | どちらも `bc9577a` を使う | I1 |
| Wasm のホスト呼び出しを含む既存の MCOR | ホストインポートと公開 ABI の検査が通る | I2 |
| Wasm の条件分岐とネイティブ静的アーカイブの既存例 | 既存の実行結果と成果物形式の検査が通る | I2 |

## 受けいれ条件

- A1: ロックファイルを変更せずルートと fuzz の依存を解決でき、通常の PR CI が通る。
- A2: Wasm とネイティブのコア出力、埋め込みと C ABI、WASI 静的ライブラリについて、既存のコンパイル・実行テストが通る。

## テスト設計

I1 は、既存のリビジョン固定を検査する2つのテストを、`adr0061_i1_` を含む名前と新リビジョンに先に更新して失敗を確認する。
依存更新後、同じテストと `cargo metadata --locked` をルートおよび fuzz で実行する。
I2 と A2 は [Emet ADR 0025](0025-mimoid-library-backend-and-mcor-v2.md)、[Emet ADR 0027](0027-mimoid-poc-sync-and-mcor-v2-extensions.md)、[Emet ADR 0037](0037-wasm32-wasip1-staticlib-support.md)、[Emet ADR 0038](0038-mimoid-head-sync-and-compile-options.md) の関連テストと既存の PR CI で確かめる。
同じ手順で拾えない出力の回帰が見つかったときは、`adr0061_i2_` で始まるテストを追加して再現を固定する。

## トレードオフ

上流の改良を取り込むたびにリビジョンを更新し、Emet のコンパイル経路と成果物を検証する。
コミットを固定することで、同じ Emet リビジョンのビルドは同じバックエンドを使う。

## 参考文献

- [mimoid の固定先コミット](https://github.com/tett23/mimoid/commit/bc9577af801014052b806afba49510cdae448b06)
- [mimoid ADR 0034](https://github.com/tett23/mimoid/blob/bc9577af801014052b806afba49510cdae448b06/docs/adr/0034-mssa-cfg-compaction.md)
- [mimoid ADR 0046](https://github.com/tett23/mimoid/blob/bc9577af801014052b806afba49510cdae448b06/docs/adr/0046-wasm-structured-simple-control-flow.md)
