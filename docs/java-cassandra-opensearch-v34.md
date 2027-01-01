# Cassandra と OpenSearch の Java 検索評価（v34）

committags `4cc0782` の release ビルド、既定の Tree-sitter を使用。元の作業ツリーを変更せず、一時クローンの Git オブジェクトを読んだ。

| 対象 | HEAD | Java ファイル | 本体の範囲 | 本体ファイル |
|---|---|---:|---|---:|
| Apache Cassandra | `afbf83d68d22b5106082adc076b26606aa33b58d` | 6,629 | `src/java/` | 3,284 |
| OpenSearch | `6754f09268edd0225a3ef11f1da1d88bd1bb8e56` | 13,914 | パスに `/src/main/` を含む | 8,621 |

## 構築と履歴の再利用

Java 以外の対応言語を含むツリー全体で測定した。各形式で空の索引から HEAD を構築し、HEAD~10 を追加してから HEAD を5回再利用した。容量は cache stats の bytes、再利用は中央値。初回と差分は各1回で、通常形式の後に zstd を測った。OS キャッシュなどの影響があり、所要時間の差から圧縮自体の速度は判断できない。

| 対象 | 形式 | 初回 | 初回容量 | HEAD~10 追加 | 増分 | HEAD 再利用 |
|---|---|---:|---:|---:|---:|---:|
| Cassandra | 通常 | 5.22 秒 | 71.78 MiB | 698 ms | 1,860 KiB | 7.61 ms |
| Cassandra | zstd | 4.79 秒 | 32.16 MiB | 740 ms | 696 KiB | 9.42 ms |
| OpenSearch | 通常 | 10.65 秒 | 136.07 MiB | 625 ms | 1,008 KiB | 8.73 ms |
| OpenSearch | zstd | 9.43 秒 | 62.17 MiB | 564 ms | 436 KiB | 7.85 ms |

Cassandra は初回 6,679 blob、差分 51 blob、OpenSearch は初回 14,144 blob、差分 33 blob を解析した。どちらも両形式で差分索引が使われた。zstd で容量はそれぞれ 55.2%、54.3% 減った。

## 比較方法

[Spring Framework の評価](java-spring-v32.md)と同様に OpenJDK 25 の JavacTask で注釈処理と外部クラスパスを無効にし、Git の HEAD から取り出した Java ソースを部分解析した。対象の名前空間は `org.apache.cassandra.` と `org.opensearch.`。宣言行と呼び出し行の両方を取得できた名前付き型のメソッドを対象とし、同一修飾名のオーバーロードをまとめた。比較単位は修飾名、ファイル、行番号。同一行の複数回の呼び出しは1件とした。

- top は全体、main は本体の参照行数が多い順に独立に100語を選んだ。同数は修飾名の昇順。
- sample は top を除き、修飾名の SHA-256 順に選んだ25語。母数が小さく、全体精度の推定には使わない。
- 基準外の検索結果には javac の未解決行が含まれる。main でも検索はツリー全体に対して行うため、テストなどの行も基準外となる。全件の適合率や再現率は不明。

### javac の制約

依存関係を解決しない条件で javac 自体が例外で停止したため、次のファイルを比較基準から外した。索引にはすべて含めた。プロジェクトのビルドやテストは実行していない。

- Cassandra は `CommandStoreSerializers.java`、`AdaptingScheduledExecutorPlus.java`、`ForwardingExecutorPlus.java` を除外し、6,626 ファイルを解析。診断エラー 130,213 件。比較可能な修飾名は 39,147 語、参照は 307,292 行。
- OpenSearch は `AbstractAsyncBulkByScrollActionScriptTestCase.java`、`IngestionBulkRequest.java`、`BulkShardRequest.java` を除く 13,911 ファイルを入力。解析中の例外後に処理を再開し、`TransportSingleItemBulkWriteAction.java` と `TransportIngestionBulkAction.java` の出力も除外。診断エラー 329,981 件。比較可能な修飾名は 55,000 語、参照は 762,410 行。特に例外周辺の解析結果に欠落の可能性がある。

## 修飾名検索の一致行数

[Apache Cassandra](java-cassandra-v34.tsv) と [OpenSearch](java-opensearch-v34.tsv) のシンボル別結果に、各語で最初に見つかった未検出位置を収録した。

| 対象 | 集合 | 定義 | 参照 | 参照一致率 | 基準外の参照 |
|---|---|---:|---:|---:|---:|
| Cassandra | top | 197/197 | 75,528/78,703 | 95.97% | 628 |
| Cassandra | main | 179/179 | 10,866/13,229 | 82.14% | 10,499 |
| Cassandra | sample | 28/28 | 74/104 | 71.15% | 1 |
| OpenSearch | top | 262/262 | 224,332/249,042 | 90.08% | 49,574 |
| OpenSearch | main | 221/221 | 38,285/41,852 | 91.48% | 111,460 |
| OpenSearch | sample | 28/28 | 260/276 | 94.20% | 1 |

定義は比較対象の行をすべて含んだ。top で追加の定義候補が Cassandra で3行、OpenSearch で13行あった。全参照行が一致した top の語は Cassandra 46語、OpenSearch 23語。行数の多い語の影響が大きく、表の一致率は語ごとの成功率とは異なる。
### Cassandra の未検出例

全体の上位はテスト呼び出しに偏る。本体で選び直すと一致率は約14ポイント低い。全体上位の未検出 3,175 行中 1,742 行は、レシーバーが javac の `MEMBER_SELECT` に該当する。

- `AbstractType.decompose` は 246/1,219 行。未検出 973 行中 925 行はメンバー選択式。CassandraRoleManager.java:743 の `UTF8Type.instance.decompose(str)` では、UTF8Type.java:37 に同型の static フィールドがある。
- 本体の `Meter.mark` は 1/169 行。AuthCache.java:476 の `metrics.requests.mark(i)` は、UnweightedCacheMetrics の親 AbstractCacheMetrics が宣言する Meter 型のフィールドを経由する。後の調査で、この宣言は外部の `com.codahale.metrics.Meter` を明示的に import していると確認した。同名の Cassandra 内の型への未検出例としては扱えない。[v35 の訂正と再評価](java-fields-v35.md)を参照。
- 本体の `CassandraRelevantProperties.getBoolean` は 0/131 行。AuthCache.java:60 で enum 定数を static import し、265 行目で `DISABLE_AUTH_CACHES_REMOTE_CONFIGURATION.getBoolean()` を呼ぶ。`CassandraMetricsRegistry.register` も 15/169 行で、BootStrapper.java:75 に static import した `Metrics` 経由の例がある。
- 本体の `TableMetadata.Builder.addRegularColumn` は 91/213 行。未検出 122 行はすべてメソッドの戻り値がレシーバー。AbstractSchemaMetadataTable.java:132 には長い呼び出し列があり、現状の探索上限（8段）の影響を切り分けたい。
- 基準外には実際に異なるメンバーも含む。`ColumnFamilyStore.metadata` の検索は同名フィールドも返し、ColumnFamilyStore.java:1204 の `metadata.id` が混ざる。

### OpenSearch の未検出例と過剰な候補

- `Setting.getKey` は 576/7,527 行。未検出 6,951 行中 4,991 行はメンバー選択式。AvailableIndexFoldersBenchmark.java:76 の `Environment.PATH_HOME_SETTING.getKey()` では、Environment が宣言する `Setting<String>` 型の static フィールドを経由する。
- `XContentBuilder.endObject` は 5,010/9,033 行。未検出 4,023 行中 3,123 行がメソッド呼び出し経由。OpenSearchRestHighLevelClientTestCase.java:253–265 には同じビルダーを返す長い呼び出し列がある。
- `XContentBuilder.field` は 7,268/11,285 行。未検出のうち 2,009 行は識別子経由、2,008 行はメソッド呼び出し経由。DocumentParserTests.java:79 はメソッド引数のラムダ、RestHighLevelClientTests.java:204 はキャストしたラムダ内の呼び出し。v34 が型を推定する return 直下や変数初期化の範囲外にある。
- 本体でも静的フィールド経由の未検出がある。`ParseField.getPreferredName` は 977/1,556 行で、ResizeRequest.java:182 の `CreateIndexRequest.SETTINGS.getPreferredName()` が一例。
- 全体上位の基準外 49,574 行中 46,549 行は `OpenSearchTestCase.assertEquals` に集中した。索引内の宣言は StackTraceElement 2個を取るが、BulkProcessorRetryIT.java:109 の `assertEquals(responses.size(), numberOfAsyncOps)` も返す。外部の親型の宣言がなく、引数個数だけでは区別できない。javac も外部依存を欠くため基準外すべてが誤検出とは断定できない。

## 検索時間

全体上位100語を対象に構築済み HEAD で各条件を1回ずつ再測定した。単位は ms。CLI 起動と標準出力の取得を含む。各語で def 通常、def zstd、ref 通常、ref zstd の順に実行。p95 は昇順95番目。TSV の top には再測定値、main と sample には初回測定値を記録した。

| 対象 | 形式 | def 中央値 | def p95 | ref 中央値 | ref p95 |
|---|---|---:|---:|---:|---:|
| Cassandra | 通常 | 9.37 | 13.16 | 14.79 | 82.90 |
| Cassandra | zstd | 11.27 | 15.96 | 18.38 | 340.88 |
| OpenSearch | 通常 | 10.72 | 15.19 | 24.80 | 289.51 |
| OpenSearch | zstd | 12.64 | 18.18 | 30.30 | 2,884.89 |

各群で通常と zstd の出力が行順まで一致し、再測定の top でも一致した。zstd の遅い検索は多数の派生型を持つテスト基底クラスに集中した。Java ファイルで `extends CQLTester` が394件、`extends OpenSearchTestCase` が2,524件あった（文字列を含むファイル数）。`OpenSearchTestCase.randomLongBetween` は候補936行でも通常305 ms、zstd 2,935 ms。`CQLTester.createIndex` は候補853行で通常87 ms、zstd 375 ms。出力行数だけでは差を説明しにくい。

## 次に調べる項目

1. **大きな継承階層の ref 検索**。両プロジェクトで共通する。src/java_search.rs の search は子孫ごとに roots、definitions、lookup を呼ぶ。まず lookup 数、圧縮ブロックの展開回数と時間を計測し、まとめ読みや検索内の再利用を比較する。今回の測定だけでは遅延の内訳は特定できない。
2. **フィールド経由の型解決**。`Type.field`、`obj.field` を既存のフィールド型情報につなぎ、static import したフィールドと enum 定数にも広げる。名前の遮蔽と同名の型をテストする。
3. **外部の親型と同名メソッドの扱い**。OpenSearch の assertEquals を回帰例にし、判別できない呼び出しの候補を区別する。候補を一括で除くと未検出が増える可能性がある。
4. **長いビルダーとラムダ**。同じ型に戻る連続呼び出しの短縮、明示キャスト、呼び出し先が一意な引数ラムダを個別に試す。

## P1 実装後の比較

### 変更点

`ref` の継承探索で、探索開始型を含む訪問型数が32以上の場合に限り、型ごとのタグ検索をまとめる。32は小規模検索で一時テーブルを作るコストを避けるための暫定値。永続DBの形式と解析バージョンは変更していない。

- 子孫型から検索キーを作り、親型と定義・直接参照を一括で取得する。現在のスナップショットで無効になったパスを除き、親クラスをインターフェースより優先する。オーバーライドの有無と引数による呼び出し先の判定は従来と同じ。
- zstd はブロックの名前範囲内にある検索キーだけを Bloom フィルターに通す。候補ブロックを一括検索内で1回ずつ展開し、ソートされた名前と検索キーを照合する。展開済みデータの全件キャッシュは持たない。
- 既存の v34 索引を使い、両プロジェクトの top、main、sample の計450件で通常と zstd の def・ref 全1,800出力が保存済みの結果と行順まで一致した。CLI テストでは48の直接の子クラスを用意し、フィールド、メソッド参照、呼び出し、派生型のオーバーライド追加と過去のコミットへの切り替えを確認した。

### ボトルネック

別の計測用ビルドで `OpenSearchTestCase.randomLongBetween` の zstd 参照検索1回に対する処理回数を記録した。時間測定では計測用コードを外した。

| 処理 | 変更前 | P1 |
|---|---:|---:|
| Search::lookup 呼び出し | 9,854 | 2 |
| Resolver::edges 呼び出し | 14,556 | 5,342 |
| ブロック展開の総回数 | 16,073 | 968 |
| 展開したブロックの異なる ID 数 | 962 | 962 |

開始型の直接検索と一括検索で一部のブロックが重複するため、総回数は異なる ID 数をわずかに上回る。

### 代表例の ref 検索時間

変更前と P1 の release バイナリを各3回、先に実行する版を交互に切り替えて比較した。単位は ms、値は中央値。

| 修飾名の末尾 | 通常 変更前 → P1 | zstd 変更前 → P1 |
|---|---:|---:|
| CQLTester.createIndex | 89.98 → 40.19 | 305.08 → 35.40 |
| OpenSearchTestCase.randomLongBetween | 272.90 → 114.78 | 2,861.58 → 114.37 |

### 全体上位100件の ref 再測定

同じマシン・構築済み HEAD で各語を両版で1回ずつ実行し、語ごとに先に実行する版を入れ替えた。上の初回評価とは測定時点が異なる。単位は ms。各条件で変更前と P1 の両方が保存済みの検索結果と一致した。

| 対象 | 形式 | 中央値 変更前 → P1 | p95 変更前 → P1 |
|---|---|---:|---:|
| Cassandra | 通常 | 15.37 → 15.56 | 91.62 → 51.34 |
| Cassandra | zstd | 20.20 → 19.86 | 344.69 → 56.12 |
| OpenSearch | 通常 | 25.70 → 24.97 | 260.36 → 159.19 |
| OpenSearch | zstd | 31.39 → 31.05 | 3,000.72 → 153.57 |

中央値の変化は各条件で3%以内だった。p95 は各条件で改善し、OpenSearch の zstd は約95%短縮した。ブロックディレクトリを一巡する方式のため、履歴を大量に蓄積した索引での性能と閾値の調整は今後の検証対象となる。
