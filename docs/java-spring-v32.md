# Spring Framework における Java 修飾名検索の評価

Spring Framework `943a83eff593688218bc970a81d284501d8c6ac5`、committags `ba5d04b`、Tree-sitter v32 の release ビルドを使った。元のリポジトリを変更せず、Git オブジェクトを共有する一時クローンで測定した。

**本体コードの頻出メソッド参照は97.9%、テストを含む頻出メソッド参照は83.3%を検出した。** 未検出には、子クラスの別オーバーロードに分類された呼び出しと、入れ子クラスから外側の宣言を参照する呼び出しが多い。

[検索語別の測定結果](java-spring-v32.tsv) · [Java の検索仕様と Kafka 評価](java-scopes.md)

## 定義と参照の再現率

比較単位は「完全修飾メソッド名、ファイル、行」。オーバーロードは同じ検索語に集約し、宣言行はそれぞれ数えた。コンストラクタ、メソッド参照式、フィールドは比較基準に含めていない。

| 検索語の選び方 | 語数 | 期待定義行の検出 | 期待参照行の検出 | 全参照行を検出した語 | 期待参照の検出ゼロ |
|---|---:|---:|---:|---:|---:|
| 全体の頻出上位（top） | 100 | 185/185 | 33,613/40,343（83.3%） | 36 | 4 |
| 本体の頻出上位（main） | 100 | 179/179 | 12,968/13,243（97.9%） | 61 | 0 |
| 全体上位以外の追加標本（sample） | 25 | 33/33 | 280/307（91.2%） | 16 | 4 |

main は `src/main/java` の呼び出しだけで順位を決め直した。top の同じ100語で比較すると、本体は8,289/8,380（98.9%）、`src/test/java` は24,937/31,518（79.1%）。残りは testFixtures や jmh など。3群の検索語には重複があり、合計195種類。TSV の ref_candidates は全ツリーの出力行数で、main でもテスト側の出力を含む。

top の期待位置以外に定義1行、参照269行が返った。定義は `RuntimeHints.reflection` と同名のフィールド（RuntimeHints.java の25行目）。比較用の部分解析が見落とした呼び出しもあり、基準外の参照をすべて誤検出とは扱えない。適合率は未確定。

## 主な未検出と改善候補

### 1. 継承したオーバーロードの解決

`AbstractBeanFactory.getBean` は10/1,389行。未検出1,379行のうち1,370行は `DefaultListableBeanFactory.getBean` で、1,379行すべては単純名 `getBean` で検出した。単純名では全体で4,583行が返り、対象外の呼び出しも混在する。

`integration-tests/src/test/java/org/springframework/beans/factory/xml/ComponentBeanDefinitionParserTests.java` の27行目で bf は DefaultListableBeanFactory 型、66行目は `bf.getBean("bionic-family", Component.class)`。子クラスには Class を第1引数に取る getBean があり、親クラスの String を第1引数に取る宣言と区別する必要がある。まず引数個数、可変長引数、文字列リテラル、クラスリテラルを使って候補を絞れるか評価したい。個数だけではこの例は解決しない。

### 2. 入れ子クラスと継承フィールド

top の未検出6,730行のうち2,510行（37.3%）が `spring-expression/src/test/java/org/springframework/expression/spel/SpelCompilationCoverageTests.java` に集中した。外側のクラスには167行目の expression フィールドと、7180行目の parse、7184行目の assertCanCompile がある。内側のテストから修飾なしで呼ぶ assertCanCompile は0/647行、parse は0/274行。継承元 AbstractExpressionTests の parser も使われる。

外側のフィールドとメソッドの探索を追加する際には、ローカル変数や内側の同名宣言、static 境界を区別する。上記2,510行には複数の構文が含まれ、すべてをこの変更だけで回収できるとは限らない。

### 3. ラムダ、ビルダー、配列要素の型推論

- main の `MvcResult.getResponse` は12/57行。ContentResultMatchers.java では `return result -> ... result.getResponse() ...` のように型が省略される。戻り値の関数型インターフェースに抽象メソッドが一つある場合から検討できる。
- top の `MockServerHttpRequest.BaseBuilder.build` は2/244行。未検出242行はすべて別のメソッド呼び出しの結果に対する呼び出し。`WebTestClient.RequestHeadersSpec.exchange` は0/196行、`WebTestClient.UriSpec.uri` は0/191行。ジェネリック型や自己型を返すビルダーを個別に調べたい。
- main で配列アクセスを直接レシーバーにする呼び出しは0/24行。件数は小さいが要素型が明示されていれば回帰テストにしやすい。

## 構築・履歴切り替え・検索

Git 管理下の Java は9,306ファイル（main 5,478、test 3,514、testFixtures 291、jmh 23）。索引は他の対応言語も含めてツリー全体に構築した。Java の比較基準には Kotlin 397ファイルを含めない。

| 形式 | 初回構築 | 初回 DB | HEAD~10 追加 | 増分容量 | HEAD 再利用 |
|---|---:|---:|---:|---:|---:|
| 通常 | 3.35秒 | 75.93 MiB | 126 ms | 348 KiB | 8.13 ms |
| zstd | 2.45秒 | 24.41 MiB | 121 ms | 116 KiB | 8.45 ms |

初回は9,311 blob、HEAD~10 は変更された22 blob を解析し、両形式とも差分索引になった。HEAD 再利用は index を5回実行した中央値。Git の checkout は含めない。初回と履歴追加は各1回で通常版を先に実行し、OS キャッシュの消去はしていない。zstd の容量削減は67.9%。構築時間の差にキャッシュの影響があるため、圧縮によって構築が速くなるとは断定できない。

| top 100語 | def 中央値 | def p95 | ref 中央値 | ref p95 |
|---|---:|---:|---:|---:|
| 通常 | 11.69 ms | 14.69 ms | 14.77 ms | 22.36 ms |
| zstd | 13.38 ms | 16.89 ms | 18.70 ms | 38.30 ms |

構築済み HEAD を対象に、各語ごとに def 通常、def zstd、ref 通常、ref zstd の順で1回ずつ測定。CLI 起動と出力取得を含む。p95 は100語の昇順95番目。3群の全検索で通常版と zstd 版の出力が行順まで一致した。

## 比較方法と限界

- Linux amd64、OpenJDK 25.0.5.1。JDK の JavacTask で `src/*/java/` 配下の9,298ファイルを一括で parse / analyze した。別 JDK 向けの java21 / java24 配下8ファイルは比較基準から外した。注釈処理は無効。Gradle のビルドやテスト実行は行っていない。
- 外部依存を読み込まないためコンパイラ診断でエラーが175,113件発生した。Trees.getElement が Spring 内の名前付き型のメソッドへ解決し、同じ修飾名で宣言位置も取得できた呼び出しだけを比較した。部分解析の誤りや選択の偏りがあり、全呼び出しに対する精度を示す数値ではない。
- 呼び出しの位置はメソッド選択式の末尾、宣言位置は戻り値型の後のメソッド名から取得した。全体で30,376語・215,134参照行、本体で19,610語・71,208参照行が抽出対象。頻出順は期待参照行数の降順、同数なら修飾名の昇順。追加25語は全体上位100語を除いた修飾名の UTF-8 表現の SHA-256 ダイジェストの昇順で選んだ。
