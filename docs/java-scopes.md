# Java の修飾名検索と評価

[Apache Cassandra・OpenSearch での v34 評価](java-cassandra-opensearch-v34.md)では、参照の検出漏れ、過剰な候補、大きな継承階層での検索時間を調べた。

[Spring Framework での v32 評価](java-spring-v32.md)では、継承したオーバーロードや入れ子クラスなどの未検出例を調べた。

既定の Tree-sitter で Git の .java ファイルを解析する。JDK、Gradle、Maven や依存ライブラリは不要。ソースは UTF-8 を想定し、不正な UTF-8 や NUL を含むファイルはスキップする。解析設定は v40 に更新したため、旧版の Tree-sitter 索引は初回利用時に作り直す。

## F3・F4 並行処理の型、キャスト、配列（v40）

- F3 は `java.util.concurrent.atomic.AtomicReference<T>` の `get()`、`getAndSet(x)`、`getAndUpdate(f)`、`updateAndGet(f)` を T として扱う。`java.util.concurrent.Future<T>` と `CompletableFuture<T>` は `get()` と `get(timeout, unit)` に対応する。後者の `join()`、`getNow(x)` にも対応する。完全修飾名、型引数、メソッド名、引数個数を確認する。型引数がない場合やワイルドカードの場合は推定しない。
- F4-1 は括弧の中の式を追跡し、`((Job) value).run()` のような明示キャストでは指定された型を使う。交差型へのキャストは扱わない。
- F4-2 は `Job[] jobs` のような一次元の参照型配列を扱う。添字操作を検索時に解決するので、`x.jobs()[0].run()` のように別ファイルの戻り値を経由する場合も、親の宣言だけの変更に追従する。配列自体を要素とみなさない。多次元配列、変数名の後ろに角括弧を書く形式、配列生成式から直接の推定は未対応。

[試作](java-f2-f4-feasibility.md)と[実装後の評価](java-arrays-v40.md)を参照。F2（ワイルドカード import）は保留。

## E6 オーバーロード候補の絞り込み（v39）

- E6-1 は修飾名の参照検索で、対象宣言と引数個数が合わない呼び出しを除外する。可変長引数は必須個数を下限とする。継承先に別のオーバーロードがある場合は親も探索する。
- E6-2 は整数、文字列、真偽値、クラスリテラルを区別する。配列や `StackTraceElement` など、これらのリテラルを受け取れない一部の型を識別する。数値は一つのグループとして扱い、ボクシングや数値拡大で成立する候補を残す。単純名は明示 import と型変数を考慮するが、同名の独自型と java.lang の完全な識別は行わない。
- 宣言が見つからない場合と、既知の宣言に適合しない場合を区別する。引数型が不明な変数や式、null は型で除外しない。フィールドやメソッド参照には引数による除外を適用しない。同一行の別の参照は保持する。
- 検索キーは従来と同じ所有型とメソッド名。個別のシグネチャ指定と変数・式の引数型推論（E6-3）は未対応。

[調査](java-e6-feasibility.md)と[実装後の評価](java-overloads-v39.md)を参照。

## F1 継承した入れ子型（v38）

`class Child extends Base` の中で `Item x` を宣言し `x.run()` を呼ぶと、親が宣言した `Base.Item.run` の参照を検索できる。フィールド・戻り値からの呼び出し、メソッド参照、`new Item()` と `Item::new` にも対応する。

- 親を持つスコープの列を Git blob ごとに辞書化し、型名とスロット番号を保存する。継承関係と入れ子型の宣言は検索対象のコミットから取得する。親の変更だけで解決先が変わる場合も、子の再解析は不要。
- 内側のクラスから順に直接宣言、継承した型を探し、見つからなければ明示 import や同じパッケージの候補を使う。異なる親から同名の型を継承して競合する場合、private や別パッケージの非公開型に当たった場合は推定を保留する。ダイヤモンド継承で同じ宣言に到達した場合は一つにまとめる。
- 同名の入れ子型がない場合は継承探索を省略する。宣言の有無、直接の親、解決結果を検索ごとにキャッシュする。探索は各スコープで最大256型まで。
- 大文字で始まる単純型名が対象。型引数の内部、型名自体の参照タグ、ワイルドカード import、複数のパッケージをまたいで途中で失われるアクセス権までは解決しない。

[初回試作](java-f1-feasibility.md)と[実装後の評価](java-nested-v38.md)を参照。

## 複数の引数と継承された関数型（v37）

- E5-3 は固定長のメソッドで引数の総数・位置を照合する。`pair(x -> x.run(), y -> y.run())` の左右を別の型に解決できる。プリミティブ型の引数も位置の計算に含め、コメントや明示的なレシーバー引数は除く。ラムダを囲む括弧や明示的キャストにも対応する。
- E5-4 は親が一つで独自の抽象メソッドがないインターフェースから、親の単一抽象メソッド（SAM）を探す。親の型引数を順に代入し、同一型の再訪または64型で探索を止める。親の宣言だけを変更した場合も検索対象のコミットに追従する。
- 親の抽象メソッドと同名・同じ引数数の default メソッドが途中にあれば推定を保留する。引数型だけが異なるオーバーロードも保留される。複数継承、子が抽象メソッドを再宣言するケース、コンストラクターや可変長メソッドの暗黙の引数型は未対応。同じ位置に複数の関数型が適合する場合、ほかの実引数の型を使った絞り込みは行わない。

[試作の制約](java-inheritance-lambda-probes.md)と[実装後の評価](java-lambdas-v37.md)を参照。

## 長い呼び出し列と引数ラムダ（v36）

- E4 は Java のレシーバーを最大32段たどる。フィールドとメソッドの混在や `var` で保持した途中結果も対象。上限を超えても単純名は検索できる。ジェネリクスの再帰展開と他言語の上限は変更していない。
- E5-1 は `mapping(b -> b.field(...))` のようにラムダをメソッドの唯一の引数として渡す場合を扱う。メソッド宣言の引数型を索引に記録し、対象コミットでレシーバーの型、親型、型引数を解決する。インターフェース名の命名規則には依存しない。
- 引数の数が合う単一抽象メソッド（SAM）を索引から検索し、引数位置に応じた型を使う。例えば `source(String)` と `source(Visit<Item>)` では後者を使い、異なる二つの関数型が該当する場合は推定を止める。外部依存や未対応のインターフェースは候補にできないため、すべての競合を判定できるわけではない。
- E5-2 は `pick((Visit<Item>) x -> x.run())` のような直接のキャストを優先する。キャストがある場合は、呼び出し先が複数引数でも利用できる。
- v36 時点の暗黙型の推定では複数引数のメソッド、コンストラクター、可変長引数、継承した抽象メソッドの統合、メソッド型変数の推論、Stream API 全般は対象外。検索時の内部情報は既存の Java 戻り値テーブルと呼び出し列を利用する。

[Cassandra と OpenSearch の v36 評価](java-chains-v36.md)を参照。

## フィールドを経由する呼び出し（v35）

- E1 は `Registry.instance.run()` のような型名からの static フィールド参照を扱う。フィールドの宣言型を検索時に引き、同名のインスタンスフィールドは static として扱わない。該当する宣言が見つからない場合に、大文字で始まる名前を入れ子型の候補として扱う。
- E2 は `obj.box.item.run()` や `Root.instance.get().item.run()` を扱う。継承元の型引数を代入し、v35 ではフィールドとメソッドを合わせて最大8段、v36 以降は最大32段まで追う。呼び出し側を変更せず宣言だけを変更したコミットにも追従する。
- E3 は明示的な `import static` と enum 定数に対応した。ローカル変数や現在の型に直接宣言された同名フィールドを優先する。ワイルドカード import や、継承元の名前と import が競合する場合の厳密な解決は対象外。

型名とパッケージ名の区別には大文字・小文字の規約を利用する。外部依存の宣言は索引に含まれない。[Cassandra と OpenSearch の再評価](java-fields-v35.md)を参照。

## ビルダーとラムダ（v34）

- D4-1 では型本体の直下にある入れ子型を先に集め、内側のスコープから順に名前を探す。別の外側クラスで宣言された同名の型は混ぜない。
- D4-2 では戻り値がクラスの型変数で、具体的な型引数が不明なとき、単一の上限境界を一度だけ代入する。`B extends Builder<B>` なら `Builder<?>` から次のメソッドを探せる。複数の境界を必要とする型は対象外。
- D5-1 / D5-2 ではメソッドが直接返すラムダと、型を明示したフィールド・ローカル変数の初期化ラムダを扱う。索引内の継承のないインターフェースに本体のないメソッドが一つある場合、その引数の個数と位置から型を引く。v34 時点では呼び出し引数、Stream、継承した抽象メソッドの統合は対象外。
- 型境界とラムダの引数型は既存の Java 戻り値テーブルに記録し、検索するコミットで解決する。スキーマ変更や JDK への依存はない。

[Spring の測定条件](java-spring-v32.md)と[シンボル別の測定結果](java-spring-v34.tsv)。javac の部分解析との一致行数を比較した。

| 対象 | v33 | v34 |
|---|---:|---:|
| 全体上位100件 | 38,498/40,343 | 39,678/40,343（98.4%） |
| 本体上位100件 | 13,026/13,243 | 13,093/13,243（98.9%） |
| BaseBuilder.build | 2/244 | 244/244 |
| RequestHeadersSpec.exchange | 0/196 | 192/196 |
| UriSpec.uri | 0/191 | 187/191 |
| MvcResult.getResponse | 12/57 | 56/57 |

全体と追加標本25件で一致行は1,188行増加、基準外は1行増加。本体上位では対象外のテストなども含む基準外が38行増加した。各群で既存の一致行の脱落と定義結果の変化はなかった。通常と zstd の検索結果は一致した。

| 形式 | 初回構築 v33 → v34 | DB v33 → v34 | v34 差分構築 | v34 再利用 |
|---|---:|---:|---:|---:|
| 通常 | 4.80 → 2.82 秒 | 72.61 → 72.70 MiB | 78 ms | 5.19 ms |
| zstd | 4.41 → 2.61 秒 | 31.88 → 31.63 MiB | 101 ms | 5.55 ms |

初回構築は別時点で各1回の測定なので高速化は断定できない。TSV の検索時間はテスト実行と重なったため、別途、全体上位100件を構築済みの両版で再測定した。各語ごとに先に実行する版を交互に切り替え、キャッシュ利用と各版の出力一致を確認した。

| 形式 | 検索 | 中央値 ms v33 → v34 | p95 ms v33 → v34 |
|---|---|---:|---:|
| 通常 | ref | 7.81 → 7.90 | 14.01 → 15.39 |
| 通常 | def | 7.08 → 6.58 | 11.45 → 11.50 |
| zstd | ref | 9.31 → 9.83 | 17.62 → 15.74 |
| zstd | def | 7.17 → 6.71 | 11.55 → 12.08 |

## Spring Framework での改善（v33）

- D1 では、入れ子クラスから暗黙に参照する外側のメソッドとフィールドを探索する。内側の同名宣言を優先し、static 境界を越えるインスタンス参照を抑える。
- D2 では、継承した非 private フィールドの宣言型をファイル間で引き、親の型変数に子の型引数を代入して後続の呼び出しを解決する。
- D3 では、引数の個数、可変長引数、一部のリテラルやクラスリテラルを使い、子の同名メソッドが適合しない場合に親の候補を探す。判別できない引数は候補を残す。Java の完全なオーバーロード解決には対応していない。

[前回と同じ対象・基準](java-spring-v32.md)での[シンボル別結果](java-spring-v33.tsv)。javac が解決できた行との一致率であり、未解決の行を含む全体の精度は不明。

| 独立に選んだ上位100件 | v32 参照 | v33 参照 | v33 定義 |
|---|---:|---:|---:|
| 全体 | 33,613/40,343（83.3%） | 38,498/40,343（95.4%） | 185/185 |
| 本体 | 12,968/13,243（97.9%） | 13,026/13,243（98.4%） | 179/179 |

全体と追加標本25件を合わせて基準内の参照が4,898行、基準外が6行増えた。既存の一致行の脱落はなかった。本体の検索結果にはテストなどの対象外の行も含む。

| 形式 | 初回構築 v32 → v33 | DB v32 → v33 | v33 差分構築 | v33 再利用 |
|---|---:|---:|---:|---:|
| 通常 | 3.35 → 4.80 秒 | 75.93 → 72.61 MiB | 146 ms | 5.66 ms |
| zstd | 2.45 → 4.41 秒 | 24.41 → 31.88 MiB | 138 ms | 4.74 ms |

呼び出しの引数情報を索引に保持するようになった。通常形式では容量が減り、zstd では約31%増えた。時間は単回測定で、通常と zstd の検索結果は一致した。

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

## 継承と戻り値の解決（v16）

```sh
committags def ProducerConfig.getInt
committags ref AbstractConfig.getInt
committags ref TopicPartition.topic
```

- Phase A では extends と implements を記録する。定義検索は同名の宣言が見つかるまで親をたどり、クラス側を優先する。参照検索は指定した型とその子孫から、同じ宣言に解決される呼び出しを集める。子クラス指定で兄弟クラスの参照は拾わない。オーバーライドは名前単位で判定し、super の明示呼び出しは親を起点とする。循環は訪問済み集合で防ぎ、上方向の探索は 64 階層に制限する。
- Phase B ではメソッドの戻り値宣言と record コンポーネントの型を使う。`obj.make().run()`、`Factory.create().run()`、`var x = obj.make(); x.run();` のように戻り値を 1 段たどる。同名メソッドで戻り値が一致しない場合は推論を控える。
- 型名は整数 ID で共有し、同じ blob 内の同じ呼び出しについて行番号の差分をまとめて保存する。継承関係、戻り値、呼び出しを別々に保存し、検索時に選択中のスナップショットにある情報だけを組み合わせる。宣言だけを変更する回帰テストでは parsed=1 の差分更新と GC 後のコミット往復を検証した。
- アクセス修飾子、任意の式の引数型、ワイルドカード import、ラムダ引数の暗黙型、生成コードは厳密に解決しない。例えば子が別の引数を取る同名メソッドを持つと、親のオーバーロードを隠す場合がある。曖昧なオーバーロードは [CLI テスト](../tests/tree_sitter/scope_cases.rs) に現状と期待値を記録した。

## メソッドチェーンと標準ライブラリ（v17）

- C1 では `new Builder().set().build().send()` や `var x = a.next(); x.next().run();` を扱う。検索対象の手前で戻り値を最大 32 段たどる（v35 までは 8 段）。呼び出しの順序を blob ごとに保存し、検索時に型とメソッドの組ごとに解決結果を再利用する。上限を超えたり、途中で型が不明になったりした場合も、単純名のタグは残る。
- C2 では明示的な import または完全修飾名で識別できる java.util の型に限定して、型引数から戻り値を決める。変数やフィールドだけでなく、別のファイルで宣言されたメソッドの戻り値にも対応する。例えば `factory.items().get(0).run()` は items の戻り値が `List<Job>` なら `Job.run` に解決する。宣言だけの変更で呼び出し元を再解析する必要はない。

| 宣言型 | 対応する呼び出し |
|---|---|
| `Map.Entry<K,V>` | getKey、getValue |
| `Map<K,V>` | get、getOrDefault、entrySet、values |
| `List<T>` | get、getFirst、getLast、iterator |
| `Collection<T>`、`Set<T>`、`Iterator<T>` | iterator または next |
| `Optional<T>` | get、orElse、orElseGet、orElseThrow |

ArrayList、LinkedList、HashMap、LinkedHashMap、SortedMap、TreeMap、ConcurrentMap、ConcurrentHashMap も対象。独自クラスの同名メソッドには標準ライブラリの規則を適用しない。`List<?>` の要素型、ダイヤモンド演算子だけからの型推論、Stream のラムダ引数推論は対象外。

## 独自のジェネリック型と継承（v18）

- C3 はクラス、インターフェース、record の型変数を宣言順で記録する。`Pair<K,V>` に対する `Pair<A,B>.value()` の戻り値は B になる。戻り値が `List<V>` なら `List<B>` に置き換え、引き続き get の結果を解決できる。検索中のキャッシュも型引数を含めた受け手の型で区別する。
- C4 は extends と implements の型引数を blob ごとに保存する。`Flip<L,R> extends Parent<R,L>` の場合、`Flip<A,B>` の親は `Parent<B,A>` になる。継承関係をたどるたびに置き換えるため、途中で型変数名や順番が変わってもよい。オーバーライドがある場合はその戻り値を優先する。既存の継承索引には型引数を除いた名前を維持し、追加の型情報は java_bindings に保存する。
- 親の型引数だけが変わっても検索時に対象コミットの情報を使う。差分更新で宣言ファイルだけを再解析するケースと GC 後の検索を CLI テストで確認した。
- 型引数を省略した raw 型やワイルドカードから具体型は推定しない。メソッド自身が宣言する型変数はクラスの同名の型変数を隠す。呼び出しの実引数からメソッドの型変数を推論する機能、型境界の検証、非 static 内部クラスからの外側の型変数の参照には未対応。再帰的な宣言の探索は深さと訪問数、展開サイズで制限する。

## Kafka での初期測定（v15、8974358）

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

## Kafka での再測定（v16）

同じコミット、環境、手順で再測定した。初回の 12 語に AbstractConfig.getInt、ProducerConfig.getInt、ConsumerConfig.getInt、TopicPartition.topic を加えた 16 語の def / ref 全 32 検索で通常版と --zstd の出力が一致した。初期測定の 24 検索では従来の行がすべて残った。

| 保存方式 | 初回構築 | 初回 DB | v15 からの増加 | 親への更新 | HEAD の再利用 |
|---|---:|---:|---:|---:|---:|
| 既定 | 4.46 秒 | 79.38 MiB | 3.93 MiB（5.2%） | 125 ms | 11.2 ms |
| --zstd | 3.43 秒 | 23.45 MiB | 3.95 MiB（20.3%） | 169 ms | 13.6 ms |

親への更新では 2 ファイルだけを解析し、HEAD 再利用時は parsed=0。追加の型情報は両方式で SQLite に保存する。試作時は --zstd の DB が約 27.6 MiB だった。行番号をまとめ、単独の void やプリミティブ型などの戻り値を省くことで、32 検索の結果を保ちながら容量を削減した。

| 参照検索 | v15 行数 | v16 行数 | 既定 ms | --zstd ms |
|---|---:|---:|---:|---:|
| `AbstractConfig.getInt` | 143 | 397 | 19.2 | 59.0 |
| `ProducerConfig.getInt` | 0 | 26 | 14.2 | 17.3 |
| `ConsumerConfig.getInt` | 0 | 59 | 13.0 | 19.2 |
| `TopicPartition.topic` | 626 | 665 | 15.8 | 20.1 |
| `TopicPartition.partition` | 490 | 565 | 16.7 | 17.8 |
| `KafkaProducer.send` | 225 | 225 | 12.8 | 18.9 |
| `Producer.send` | 281 | 286 | 11.9 | 18.0 |
| `StreamsBuilder.build` | 915 | 986 | 19.9 | 19.9 |

- AbstractConfig.getInt は継承のみで 395 行、戻り値を含めて 397 行になった。`extends AbstractConfig` を含むファイルで、単純名検索と `getInt(...)` または `this.getInt(...)` の表記が一致する候補 94 行をすべて検出した。ProducerConfig と ConsumerConfig の getInt の定義はどちらも AbstractConfig.java の 191 行に解決した。子孫の多い親からの参照検索では、型ごとにタグを検索するため、特に圧縮版で時間が増える。
- `git grep -nE '\.topicPartition\(\)\.(topic|partition)\(' HEAD -- '*.java'` の行をメソッド別に照合した。topic は 0/37 → 33/37、partition は 0/77 → 73/77。両方を呼ぶ行はそれぞれに含めた。残った 8 件は `entry.getKey().topicPartition()` を経由する 4 件と、型が明示されていないラムダ引数を経由する 4 件。表記との照合であり、コンパイラでの型検証は行っていない。

## Kafka での再測定（v17）

v16 と同じコミット・測定手順で、検索語に `Builder.build` と `org.apache.kafka.image.MetadataDelta.Builder.build` を追加した。全 36 検索で通常版と --zstd の出力が一致し、v16 の 32 検索で見つかった行はすべて残った。

| 保存方式 | 初回構築 | 初回 DB | v16 からの増加 | 親への更新 | HEAD の再利用 |
|---|---:|---:|---:|---:|---:|
| 既定 | 4.44 秒 | 81.23 MiB | 1.85 MiB | 209 ms | 14.8 ms |
| --zstd | 3.55 秒 | 25.29 MiB | 1.84 MiB | 180 ms | 13.8 ms |

| 参照検索 | v16 行数 | v17 行数 | 既定 ms | --zstd ms |
|---|---:|---:|---:|---:|
| `TopicPartition.topic` | 665 | 686 | 12.8 | 17.8 |
| `TopicPartition.partition` | 565 | 581 | 14.7 | 21.1 |
| `AbstractConfig.getInt` | 397 | 400 | 22.8 | 55.6 |
| `Producer.send` | 286 | 287 | 15.9 | 16.1 |
| `Builder.build` | 未測定 | 3503 | 33.5 | 98.5 |
| `org.apache.kafka.image.MetadataDelta.Builder.build` | 未測定 | 79 | 20.7 | 25.6 |

- `.topicPartition().topic()` は 33/37 → 34/37、`.topicPartition().partition()` は 73/77 → 76/77。新たに検出した 4 件は FetchResponse.java、ShareFetchResponse.java、ShareAcknowledgeResponse.java の `Map.Entry<TopicIdPartition, ...>` で、getKey の戻り値を経由する。残り 4 件は暗黙のラムダ引数を経由する。
- `git grep -nE 'new MetadataDelta\.Builder\(\)\.setImage\(.*\)\.build\(' HEAD -- '*.java'` に一致する 11 行すべてを完全修飾名の検索で確認した。短い `Builder.build` は定義が 190 行あり、同名の候補が多いときには完全修飾名で絞ると検索時間も短縮できた。

## Kafka での再測定（v18）

v17 と同じ Kafka コミットと測定手順で、18 語に下表の先頭 3 語と `ConsumerGroupHeartbeatResponseData.memberEpoch` を追加した。22 語の def / ref 全 44 検索で通常版と --zstd の出力が一致した。v17 との比較で既存の行はすべて残った。

| 保存方式 | 初回構築 | 初回 DB | v17 からの増加 | 親への更新 | HEAD の再利用 |
|---|---:|---:|---:|---:|---:|
| 既定 | 4.48 秒 | 81.99 MiB | 0.76 MiB | 165 ms | 16.2 ms |
| --zstd | 3.49 秒 | 26.03 MiB | 0.74 MiB | 160 ms | 12.7 ms |

| 参照検索 | v17 行数 | v18 行数 | 既定 ms | --zstd ms |
|---|---:|---:|---:|---:|
| `StreamsGroupHeartbeatResult.data` | 17 | 241 | 12.5 | 15.3 |
| `ClientResponse.responseBody` | 58 | 60 | 13.7 | 15.7 |
| `Windowed.window` | 73 | 98 | 9.5 | 15.2 |
| `Builder.build` | 3503 | 3524 | 31.8 | 97.7 |

- `CoordinatorResult<T,U>.response()` が T を返すことを利用し、`.response().data(` のある 224 行すべてを新たに StreamsGroupHeartbeatResult.data の候補として検出した。文字列との照合であり、コンパイラで型を確認した件数ではない。
- `RequestFuture<ClientResponse>` の value 経由で TopicMetadataFetcher.java の 108 行と BrokerApiVersionsCommand.java の 228 行が追加された。
- ExampleConnectIntegrationTest.java の 91 行では、EmbeddedConnectCluster.Builder の親 `EmbeddedConnectBuilder<C,B>` が numBrokers、workerProps、brokerProps で B を返す。B に子の Builder 型を当てはめることで、末尾の build までたどれた。
- ConsumerGroupHeartbeatResponseData の Java 定義は対象コミットに含まれず、memberEpoch の定義・参照はともに 0 行だった。前回の TopicPartition の照合で残った暗黙のラムダ引数 4 件は今回も対象外。
