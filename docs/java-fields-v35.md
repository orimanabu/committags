# Java のフィールド経由の参照検索（v35）

[従来の評価](java-cassandra-opensearch-v34.md)と同じ Cassandra、OpenSearch のコミットと javac の部分解析結果で、[E1〜E3](java-scopes.md) の効果を測った。P1 の一括検索を含む。JDK は測定時のみ使用し、committags の実行には不要。シンボル別の結果は [Cassandra](java-cassandra-v35.tsv) と [OpenSearch](java-opensearch-v35.tsv) に収録した。

## 参照の一致率

top は全体で頻出する修飾名100語、main は本体で頻出する100語、sample は top 以外から選んだ25語。各集合は重複し得るため合算しない。呼び出しの行単位で比較し、分母は javac で宣言と参照の両方を取得できた行に限る。

| 対象 | 集合 | v34 | v35 | 一致率 v34 → v35 | 追加一致 |
|---|---|---:|---:|---:|---:|
| Cassandra | top | 75,528/78,703 | 77,304/78,703 | 95.97% → 98.22% | 1,776 |
| Cassandra | main | 10,866/13,229 | 12,370/13,229 | 82.14% → 93.51% | 1,504 |
| Cassandra | sample | 74/104 | 101/104 | 71.15% → 97.12% | 27 |
| OpenSearch | top | 224,332/249,042 | 233,098/249,042 | 90.08% → 93.60% | 8,766 |
| OpenSearch | main | 38,285/41,852 | 40,261/41,852 | 91.48% → 96.20% | 1,976 |
| OpenSearch | sample | 260/276 | 260/276 | 94.20% → 94.20% | 0 |

どの集合でも v34 の一致行が失われた例はなく、定義の検索結果も変わらなかった。通常形式と zstd は def・ref とも全件で出力順まで一致した。top で基準外の参照候補は Cassandra で17行、OpenSearch で2行増加した。main の基準外にはテストなどの行も含む。外部依存のない部分解析なので、全件の適合率は不明。

## 確認した改善例

| 項目 | 修飾名の末尾 | 集合 | v34 → v35 |
|---|---|---|---:|
| E1 | AbstractType.decompose | Cassandra top | 246 → 1,180 / 1,219 |
| E1 | Setting.getKey | OpenSearch top | 576 → 7,495 / 7,527 |
| E2 の例を含む | ParseField.match | OpenSearch main | 452 → 694 / 710 |
| E3 | CassandraMetricsRegistry.register | Cassandra main | 15 → 169 / 169 |
| E3 | CassandraRelevantProperties.getBoolean | Cassandra main | 0 → 131 / 131 |

- E1 では `UTF8Type.instance.decompose(str)` と `Environment.PATH_HOME_SETTING.getKey()` のように、static フィールドの宣言型を使って呼び出し先を引ける。
- E2 で新たに一致した例に、CassandraStreamHeader.java:183 の `header.firstKey.getKey()`、CompactionIterator.java:198 の `controller.cfs.metadata()`、ShardStateAction.java:470 の `task.shardId.id()` がある。
- E3 では明示的に static import した `Metrics` や `DISABLE_AUTH_CACHES_REMOTE_CONFIGURATION` を宣言元の型に結び付ける。ワイルドカード import は未対応。

### v34 評価の訂正

前回 E2 の例として挙げた Cassandra の `Meter.mark`（1/169）と `Counter.inc`（0/106）は変化しなかった。AuthCache.java:476 の `metrics.requests` は AbstractCacheMetrics.java で `com.codahale.metrics.Meter`、CIDRGroupsMappingCache.java:85 の `cacheReloadCount` は CIDRAuthorizerMetrics.java で `com.codahale.metrics.Counter` を import している。これらの例は外部依存を欠く javac が同じパッケージの別の型に結び付けた可能性がある。従来との比較のため分母は変えず、同名の内部型へ推測で結び付けないことを回帰テストに加えた。

## 構築・検索・ストレージ

v35 の release ビルドで空の索引から HEAD を構築し、HEAD~10 を追加した。再利用は HEAD への切り替え5回の中央値。ref は top の100語を1回ずつ通常形式と zstd で検索し、CLI の起動と出力取得を含めた。p95 は昇順95番目。容量の比較対象は v34。速度は別時点の単回測定のため、前回との差には実行環境の変動も含まれる。

| 対象 | 形式 | 初回 v35 | 容量 MiB v34 → v35 | 差分 ms | 再利用 ms | ref 中央値 ms | ref p95 ms |
|---|---|---:|---:|---:|---:|---:|---:|
| Cassandra | 通常 | 5.61 秒 | 71.78 → 72.69 | 776 | 10.66 | 18.88 | 55.16 |
| Cassandra | zstd | 4.84 秒 | 32.16 → 33.38 | 760 | 10.59 | 22.84 | 70.28 |
| OpenSearch | 通常 | 11.35 秒 | 136.07 → 135.98 | 551 | 7.41 | 28.07 | 149.04 |
| OpenSearch | zstd | 9.64 秒 | 62.17 → 62.56 | 648 | 9.81 | 35.64 | 145.14 |
