# C++ の検索処理を他言語と共通化

[CPP8・12・13](cpp-v59.md) と [CPP14](cpp-history.md) の実装を他言語と比較し、以下を共通化した。索引形式、キャッシュキー、CLI の変更はない。

| 共通処理 | 適用先 | 境界 |
|---|---|---|
| [Git ツリー内のパス結合](../src/snapshot.rs) | C++ include、Rust の Cargo ターゲットと path 属性、JS/TS の相対 import・ワークスペース | ファイルシステムを参照せず、絶対パスとツリー外への移動を拒否する。探索起点や拡張子の優先順は各言語が決める |
| [差分と無効化の SQL 条件](../src/snapshot.rs) | C++、Rust、Go、Java、JS/TS、Python の型・モジュール検索 | 選択したスナップショットと基底の有効なパスのみを参照する。同じ blob が別パスにも存在する場合はパス別に判定する |
| [圧縮ブロックの一括検索](../src/blocks.rs) | C++ の型情報、Go の import 経由の呼び出し、Java のメソッド検索 | C++ と Go は参照側のフィルターだけを調べ、展開後も定義を除く。Java は定義と参照の両方を使う既存の動作を維持する |

Go ではパッケージ名の照合や埋め込みによるメソッドの選択を済ませてから import パス付きキーをまとめる。これにより複数のパッケージで同名の関数がある場合や、多くの型に同じメソッドが昇格する場合の反復検索を減らす。言語ごとに優先順位や曖昧性の扱いが異なるため、C++ の単一継承やスマートポインタの判定自体は共通化していない。

## 確認結果

変更前は 5d5a82c。containerd の 7b1d672b9a0f で[既存の125語](go-v31-seven-repositories.tsv)に client.Client.Close、Client.Close、lib.New、service.New、client.New、runtime.New、task.Task.Delete を加えた。132語の def と ref の出力は変更前後・通常版・zstd 版ですべて一致した。これは互換性の検証で、個々の検索結果の正誤は評価していない。

下表は構築済み索引で release 版の zstd ref を変更前後で交互に実行した起動込みの中央値。合成例は[回帰テスト](../tests/tree_sitter/scope_cases.rs)の go_import_batches_keep_package_and_embedding_boundaries と同じ構造を256パッケージに拡大した。

| 対象 | 結果行 | 各版の回数 | 変更前 ms | 変更後 ms |
|---|---:|---:|---:|---:|
| 合成例 lib.Start | 256 | 12 | 12.80 | 6.12 |
| 合成例 base.Base.Run | 256 | 12 | 15.31 | 6.36 |
| containerd Client.Close | 140 | 40 | 12.94 | 13.25 |
| containerd client.New | 39 | 40 | 10.84 | 10.68 |
| MySQL keyring_common::cache::Datacache::size（50コミット保持） | 3 | 12 | 84.12 | 80.20 |

合成例では検索時間が短縮した。containerd の2語では増減が小さく、一般的な高速化は確認できていない。回帰テストでは埋め込み型1件だけを変更する差分と、GC 後の過去コミットへの再訪も確認した。
