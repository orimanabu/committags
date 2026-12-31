# Java の修飾名検索と Apache Kafka での評価

既定の Tree-sitter で Git の .java ファイルを解析する。JDK、Gradle、Maven や依存ライブラリは不要。ソースは UTF-8 を想定し、不正な UTF-8 や NUL を含むファイルはスキップする。解析設定は v15 に更新したため、旧版の Tree-sitter 索引は初回利用時に作り直す。

## 検索の使い分け

```sh
committags def KafkaProducer
committags def KafkaProducer.send
committags ref org.apache.kafka.clients.producer.KafkaProducer.send
committags ref Producer.send
committags ref KafkaProducer.KafkaProducer --rev HEAD~1
```

- 型名検索は class、interface、enum、record、アノテーション型の宣言を返す。明示的なコンストラクタは `型名.型名` で検索する。参照は new 式とコンストラクタ参照を含む。
- メソッド、フィールド、enum 定数、record コンポーネントは単純名、型名付き、パッケージ付きで検索できる。入れ子の型では `Inner.run` または `pkg.Outer.Inner.run` を使う。フィールドと同名のアクセサーやオーバーロードは同じキーにまとまる。
- 呼び出し先は明示的な import、static import、同一パッケージ、引数、フィールド、局所変数、this、直接の new 式、`var x = new T(...)` などから推定する。フィールドはクラス本体の走査前に収集し、局所変数による隠蔽を考慮する。メソッド参照も対象。import 宣言自体は参照行に含めない。
- 変数の宣言型が Producer なら `Producer.send` に分類する。実行時に KafkaProducer を指していても、実装クラス側の検索には自動で加えない。候補を広げたいときは `ref send` を使う。
- タグは既存の blob 単位の索引に保存する。修飾名を含むキーはソース内の package 宣言を使って生成し、ファイルの配置には依存しない。単純名や短い修飾名は他パッケージや他言語と混在し得る。通常版と圧縮版のどちらでも、参照検索は対象スナップショット内に同名の定義がある場合に結果を返す。

## Kafka での測定

Apache Kafka `53afea8b2cd63cffb9bf8bff93969da1240b1025`、8 CPU、`cargo build --release --locked`。Java 6,399 ファイルのうち 2,341 ファイルが src/test/ 以下。対象はリポジトリ全体で、初回は全言語と設定ファイルを合わせて 6,587 エントリ、parsed=6516。

| 保存方式 | 初回構築 | 初回 DB | HEAD~1 への更新 | HEAD の再利用 |
|---|---:|---:|---:|---:|
| 既定 | 4.28 秒 | 75.45 MiB | 155 ms | 12.5 ms |
| --zstd | 3.40 秒 | 19.50 MiB | 150 ms | 11.3 ms |

各試行でローカルに `git clone --shared --no-checkout` し、空の DB から `index`、`index --rev HEAD~1`、`index --rev HEAD` を実行した。各方式の実行順を交互に変えた 3 組の中央値。容量は初回直後の SQLite 本体。親 `71324649f47829d3713fcbeec820415896eb341a` への移動では GroupCoordinatorService.java と GroupCoordinatorServiceTest.java のみ再解析し、元の HEAD は cached=true、parsed=0。clone・checkout は計測外で、OS キャッシュはクリアしていない。

検索は各方式の最初の DB で、検索語と操作ごとに 1 回予熱後 5 回の中央値。CLI 起動と標準出力の取得を含む。各セルは def / ref の順。全 24 検索で両方式の出力がバイト単位で一致した。

| 検索語 | 行数 | 既定 ms | --zstd ms |
|---|---:|---:|---:|
| `send` | 45 / 1030 | 11.8 / 13.8 | 14.7 / 16.5 |
| `KafkaProducer` | 1 / 316 | 11.4 / 9.7 | 10.2 / 11.9 |
| `KafkaProducer.send` | 2 / 225 | 12.8 / 11.7 | 13.2 / 13.8 |
| `org.apache.kafka.clients.producer.KafkaProducer.send` | 2 / 225 | 11.8 / 11.8 | 14.6 / 14.7 |
| `Producer.send` | 2 / 281 | 11.4 / 10.6 | 15.0 / 13.6 |
| `KafkaConsumer.poll` | 1 / 145 | 10.8 / 11.7 | 11.8 / 16.6 |
| `StreamsBuilder.build` | 2 / 915 | 9.1 / 13.3 | 10.8 / 16.4 |
| `Utils.murmur2` | 1 / 5 | 11.5 / 9.9 | 11.8 / 12.4 |
| `org.apache.kafka.common.utils.Utils.murmur2` | 1 / 5 | 11.0 / 11.9 | 10.5 / 11.2 |
| `TopicPartition.partition` | 2 / 490 | 10.5 / 14.3 | 12.3 / 16.2 |
| `KafkaProducer.KafkaProducer` | 7 / 169 | 11.0 / 9.8 | 11.3 / 12.5 |
| `GroupCoordinatorService` | 1 / 163 | 11.4 / 9.4 | 10.0 / 9.7 |

## ソースとの照合と制約

- KafkaProducer.java の 1036 行と 1156 行の send が残り、Producer.java の 100 行と 105 行の宣言はインターフェース側で検索できた。TopicPartition.partition はフィールドの 33 行とメソッドの 41 行が両方残った。
- `git grep -nE '\bmurmur2\(' HEAD -- '*.java'` の 6 行は定義 1 行と参照 5 行に一致した。UtilsTest.java の 119 行は static import 経由。
- `git grep -nE '\bnew KafkaProducer(<[^()]*>)?\(' HEAD -- '*.java'` の 171 行から KafkaProducer.java の Javadoc 2 行を除くとコンストラクタ参照 169 行と一致した。これらは特定の表記を照合したもので、全検索結果をコンパイラと比較した数値ではない。
- 継承、ワイルドカード import、メソッドの戻り値やラムダ引数の型推論、オーバーロードの選択、生成コードには未対応。型が不明な場合には単純名だけが残ることがある。同一パッケージや現在のクラスを仮定した結果に誤検出もあり得る。戻り値と継承による取りこぼしは [CLI テスト](../tests/tree_sitter/scope_cases.rs) で現状と期待値を記録した。
