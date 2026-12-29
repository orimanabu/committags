# Phase 3 の初回構築比較

Linux の commit `87b69755cfd30f028f8f8822a7f1ea88036f7d88` の `kernel/` を git archive で抽出し、一時リポジトリにコミットした。対象は 670 ファイル。GNU Global 6.7、8 CPU の環境で、各版を cargo build --release --locked でビルドし、同一の一時リポジトリで空のタグ DB から committags index を実行した。

| バージョン | 実時間 | SQLite ファイルサイズ |
|---|---:|---:|
| Phase 2 (f72570d) | 7.345 秒 | 16,474,112 bytes |
| Phase 3 (既定の並列度 4) | 3.042 秒 | 5,234,688 bytes |

各版 1 回ずつの測定。Phase 2 を先に実行し、OS のファイルキャッシュは消去していない。Linux 全体や多数の commit での性能、検索時間、個々の最適化による効果は未測定。

Phase 3 の行番号を復号して、両 DB のシンボル名・種別・blob ID（DB 内の番号）・行番号を順に比較した。全 727,139 件が一致した。CLI からも schedule の定義と参照の出力が両版で一致することを確認した。
