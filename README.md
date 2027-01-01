# committags

Git にコミットされたソースの定義と参照をシンボル名の完全一致で検索する Rust 製 CLI。既定では Tree-sitter で多言語のソースを解析します。未コミットの編集は検索対象に含まれません。

## 使い方

ビルドには Rust（edition 2024 対応）と C コンパイラ、実行には Git が必要です。SQLite と Tree-sitter はビルド時に組み込まれます。GNU Global 系のモードには GNU Global の `gtags` と `global` も必要です。

このディレクトリで `cargo install --path . --locked` を実行し、検索対象の Git リポジトリ内で使用します。

```sh
committags index
committags def schedule
committags ref schedule
committags def schedule --rev v6.12
```

索引は初回検索時にも作成されます。標準出力にリポジトリルートからの相対パスと行番号を `path:line` 形式で、標準エラーに tree ID、索引の再利用有無、解析した blob 数を表示します。該当なしの場合は標準出力が空になります。

## パーサーの選択

| 指定 | 対象 | Git 以外の実行時依存 |
|---|---|---|
| 省略または `--parser tree-sitter` | C/C++、Go、Rust、Java、JS、TS、JSX、TSX、Python | なし |
| `--parser ctags` | Universal Ctags の対応拡張子（定義のみ） | Universal Ctags |
| `--parser ctags-hybrid` | Universal Ctags の定義と一部言語の参照候補 | Universal Ctags |
| `--parser global` | C/C++ | GNU Global |
| `--parser global-pygments` | C/C++、Go、Rust、JS、TS | GNU Global、Pygments プラグイン、Python、Pygments、Universal Ctags |

パーサーはコマンドごとに指定します。従来の `--parser default` は互換性のため引き続き `global` を選択します。同じコミットでもパーサーごとに索引が分かれ、切り替えて戻ると以前の索引を再利用します。全モードで `--zstd` を利用できます。

## Tree-sitter による多言語検索

`--parser tree-sitter` を指定すると GNU Global、Universal Ctags、Python インタープリターを使わずに解析・検索できます。インデックス作成と検索で同じオプションを指定してください。

```sh
committags --parser tree-sitter index
committags --parser tree-sitter def parse_batch
committags --parser tree-sitter ref parse_batch --rev HEAD~1
committags --parser tree-sitter --zstd def parse_batch
```

| 文法 | 拡張子 |
|---|---|
| C | .c、.h（C++ の特徴がない場合） |
| C++ | .cpp、.cc、.cxx、.c++、.hpp、.hh、.hxx、.C、.H、.h（内容で判定） |
| Go | .go |
| Rust | .rs |
| Java | .java |
| JavaScript / JSX | .js、.jsx、.mjs、.cjs |
| TypeScript | .ts、.mts、.cts |
| TSX | .tsx |
| Python | .py、.pyi |

Git blob をメモリ上で直接解析します。ワーカーごとにパーサーとコンパイル済みクエリを再利用します。C/C++ は [独自クエリ](queries/) と宣言の構造を使って定義と参照を分類します。Go、Java、Python は構文木を走査してスコープと型を記録します。他言語は文法付属のタグクエリを基に、Rust の型注釈、ジェネリック引数、use、修飾付き関数値（`HashSet::new`）、定数、JSX/TSX のコンポーネント参照なども抽出します。

- 同じ SQLite DB 内でパーサーごとに索引を分けます。Tree-sitter 関連のロック済みパッケージ情報と追加クエリの内容を解析設定に含めます。以前の既定パーサーの索引を再利用するには `--parser global` を指定します。`--zstd` の DB は通常版と別です。
- C/C++ では関数本体を持つ定義とプロトタイプを区別し、関数ポインタ、値として渡す識別子、列挙定数、複数行のマクロ本体も検索します。マクロ本体では ASCII の識別子を対象に、仮引数、通常の文字列、文字定数、コメントを除外します。マクロの展開や条件付きコンパイルの評価は行いません。
- C++ の修飾名は `committags def Envoy::StringUtil::trim` や `committags ref THD::is_error` のように検索できます。2要素の検索は名前空間を省略した末尾一致です。型を明示した引数・局所変数、メンバー変数、明示・暗黙の `this` によるメソッド呼び出しを追跡します。`typedef` と `using` による単純な型別名は、別ファイルの宣言にも対応します。`.h` は行頭の `class`、`namespace`、`template` などを手掛かりに文法を選びます。名前空間内の省略された型名と暗黙の呼び出しは外側へ宣言を照合します。別ファイルの型別名は引用符付き include を直接、間接の順に最大2段までたどります。`--cpp-include-root` を指定すると相対パスで見つからない場合に Git ツリー直下も探します。一部の `auto` 初期化、標準スマートポインタ、明示された戻り値を経由する呼び出し（中間2回まで）、単一継承も追跡します。修飾名の `ref` で `--cpp-diagnostics` を指定すると、型照合前の候補数、探索上限と継承の循環を標準エラーで確認できます。[頻出名と履歴の性能評価](docs/cpp-history.md)、[v59 の仕様と評価](docs/cpp-v59.md)、[C++ の評価と制限](docs/cpp-v54.md)、[索引容量と検索時間](docs/cpp-v55.md)、[フィールドとスマートポインタの評価](docs/cpp-v58.md)も参照してください。
- 引数や局所変数と同じ名前の参照は C/C++ の構文上の範囲で抑制します。型・言語をまたぐ同名シンボルの厳密な区別はできません。Rust の `impl` に現れる型名は参照として扱います。マクロ引数内では `::` を含むパスや `offset_of!` の型名を構文から抽出します。マクロ展開は行いません。Rust の定数参照は大文字の名前を引数や式で使う場合などに対応します。検索例と計測値は [案 A の改善結果](docs/parser-comparison.md#案-a-の改善結果) を参照してください。
- 旧版の Tree-sitter 索引は解析設定が異なるため、更新後の初回検索時に再構築します。古い索引は GC まで保持されます。
- 構文エラーがあっても抽出できたタグは保持します。NUL を含むファイルはスキップします。ビルド済みバイナリでは外部の文法ファイルやクエリファイルは不要です。

### Java の修飾名検索（実験的）

```sh
committags def KafkaProducer
committags ref KafkaProducer.send
committags def org.apache.kafka.clients.producer.KafkaProducer.send
committags ref KafkaProducer.KafkaProducer
```

型名、メソッド、フィールド、enum 定数、record コンポーネントを検索できます。明示的なコンストラクタは `型名.型名` で指定します。呼び出し先は宣言型、明示的な import、static import、直接の new 式などから推定します。継承先からの呼び出しや、フィールドとメソッドの戻り値を合わせて最大32段たどる呼び出し列にも対応します。`Map.Entry.getKey()`、`List.get()`、`Optional.get()` などは宣言の型引数を使います。独自のクラス、インターフェース、record でも、宣言時の型引数を継承先からたどって戻り値の型を解決します。オーバーロードはまとめて返します。ラムダを固定長のメソッド引数として渡す場合は、引数の総数と位置から関数型インターフェースを探します。明示的なキャストや単一継承で引き継いだ抽象メソッドにも対応します。型を推定できない場合は単純名でも検索してください。[Kafka での測定と制約](docs/java-scopes.md)も参照してください。

### Python の修飾名検索（実験的）

```sh
committags def Model.save
committags ref 'django/db/models/base.py#Model.save'
committags ref LLM.generate
committags --rev HEAD~1 def 'vllm/entrypoints/llm.py#LLM.generate'
```

`クラス名.メソッド名` で宣言と呼び出しを検索します。定義ファイルのリポジトリ相対パスを `#` の前に付けると同名の定義を区別できます。モジュール直下の関数も `pkg/core.py#helper` と指定できます。`Optional[T]`、`T | None`、文字列の型注釈、クラス属性と `__init__` の代入も参照先の推定に使います。コンテナの要素型や関数・メソッドの戻り値型を最大8段たどります。`Self`、`await`、`Generic[T]` や `class Box[T]` の型引数にも対応します。動的に決まる呼び出し先も広く探すには `committags ref generate` のように単純名を使います。[仕組み・制約・Django と vLLM での実測](docs/python-scopes.md)

### JavaScript の修飾名検索（実験的）

```sh
committags def res.send
committags ref 'lib/utils.js#normalizeType'
committags ref Vector3.copy
```

JavaScript / JSX でも TypeScript と共通のスコープ解析を使います。ES Modules、CommonJS、クラス継承、prototype への代入、JSDoc による型の絞り込みに対応します。型が分からないコールバック引数などは `ref send` のように単純名で検索してください。[対応範囲と Express・three.js の評価](docs/javascript-scopes.md)

### TypeScript の修飾名検索（実験的）

```sh
committags def URI.parse
committags ref DisposableStore.dispose
committags ref 'src/vs/base/common/uri.ts#URI.parse'
committags --rev HEAD~1 def 'src/vs/base/common/event.ts#Emitter.fire'
```

TypeScript / TSX ではクラスやインターフェースのメソッド、namespace の関数をドットで指定できます。同名の定義が複数ある場合は、定義ファイルのリポジトリ相対パスを `#` の前に指定します。型注釈、`new`、`this`、相対 import から呼び出し先を推定します。リポジトリ内の `package.json` の `name`・`exports` と、呼び出し元に最も近い `tsconfig.json` の `paths`・`baseUrl` も対象コミットから読み取ります。`URI.file(path).with(...).toString()` のような呼び出しでは、明示された戻り値型を最大8段たどります。`await`、配列や Map の要素型、独自型や継承元の型引数にも対応します。再エクスポートとクラス・インターフェースの `extends` をたどります。例えば `committags ref Disposable._register` には派生クラスからの呼び出しも含まれます。型が不明な呼び出しも調べるには `ref dispose` のように単純名で検索してください。[仕組み・制約・VS Code と LangChain.js での実測](docs/typescript-scopes.md)

### Go の修飾名検索（実験的）

```sh
committags def Kubelet.Run
committags ref kubelet.Bootstrap.Run
committags def kubelet.NewMainKubelet
committags ref k8s.io/kubernetes/pkg/kubelet.NewMainKubelet
committags --rev HEAD~1 def k8s.io/api/core/v1.Pod.DeepCopyInto
```

型名・パッケージ名・import パスをドットで連結します。`A.B` では型 A のメソッドとパッケージ A の関数・型を両方探します。同名パッケージを区別するには完全な import パスを使います。ポインタやジェネリックのレシーバーも `Job.Run` のように指定します。別パッケージを含む関数・メソッドの戻り値を最大8段たどります。`c, err := api.New()` のような複数戻り値、明示的な型引数、構造体フィールド、埋め込みで昇格したメソッドにも対応します。配列・スライス・マップでは添字アクセスと `range`、マップでは `v, ok := m[k]` の値の型も追跡します。Go のツールチェーンや LSP は不要です。

`ref` は型注釈、構造体リテラル、`new(T)`、import 別名などから候補を絞ります。インターフェース経由の呼び出しには宣言されたインターフェース名を使ってください。呼び出し先の型が不明な場合は `ref Run` のような単純名で広く検索できます。[仕組みと制約](docs/go-scopes.md)・[containerd、etcd、Traefik の評価](docs/go-repository-evaluation.md)

同じファイルのパッケージ直下にある `type Alias = Job` は、`ref Job.Run` で別名型の変数からの呼び出しも検索できます。`type Values[K comparable, V any] = map[K][]V` のような別名では型引数を置換します。`type Different Job` は別の型として扱います。別ファイルや関数内で宣言された別名の展開は対象外です。

型別名への対応に伴い索引キーを `tree-sitter-v64` に更新しました。初回利用時に再構築されます。旧索引は GC まで残ります。[検索時間と11世代の容量比較](docs/return-resolution-evaluation.md)

### Rust の修飾名検索（実験的）

```sh
committags def 'CgroupV1::new'
committags ref 'CgroupV1::new'
committags --rev HEAD~1 ref 'left::Job::run'
committags def 'crate::arch::aarch64::vm::KvmVm::new'
```

Tree-sitter は固有メソッドやインラインモジュールの関数を修飾名でも索引化します。呼び出し側では明示パス、`self`、`Self`、型注釈、単純な `use` と別名、構造体リテラルや `T::new()` から推定した型を使います。同じクレート内の別ファイルも含めて、関数・固有メソッドの明示された戻り値を最大8段たどり、型引数や `Self` を置換します。`T::new()` は同一ファイル内で解決できる戻り値を優先します。同じ修飾名の定義が対象 tree にある場合に参照候補を返します。

同じモジュールに宣言された構造体・列挙型・共用体では、一意な trait 実装のメソッドも検索できます。同名の固有メソッドを優先します。明示的にインポートした外部型については、同じモジュールで宣言した trait のレシーバー付きメソッドも対象です。

短い `ref 'Type::method'` では、別ファイルの `Type::factory().method()` も候補にします。既存のモジュール解決に加え、ファクトリの記録済みの戻り値が一意に `Self` または同じ型を指し、両メソッドの定義ファイルが一致する場合に、`src/` 以下の配置と呼び出しパスを照合します。パッケージ名はディレクトリ名から推定するため、依存名の変更や独自の配置では漏れや誤検出があり得ます。[Rust 5プロジェクトの評価](docs/rust-five/README.md)を参照してください。

定義をモジュールで限定するには `def 'crate::foo::Job::run'` を使います。対象リビジョンの各クレートルートから `mod foo;` をたどり、`foo.rs`、`foo/mod.rs`、明示的な `#[path = "..."]` を解決します。`Cargo.toml` はターゲットの検出用に索引化します。Cargo の実行は不要です。`crate::` を省略すると従来のファイル内の修飾名にも一致します。複数のクレートや cfg 分岐で同じ名前があれば全候補を返します。

`ref` は明示的な `use crate::…` を経由した呼び出しにも対応します。例えば次の 3 通りのうちいずれかを使っている場合、`committags ref 'crate::left::Job::run'` で呼び出し行を検索できます。

| インポート | 呼び出し |
|---|---|
| `use crate::left::Job;` | `Job::run()` |
| `use crate::left::Job as A;` | `A::run()` |
| `use crate::left::{Job, start};` | `Job::run()` |

`crate::` を付けると、対象の定義があるクレートから到達できるファイルに絞ります。グループ内の自由関数も `committags ref 'crate::left::start'` で検索できます。対象は呼び出し行です。インラインモジュールの `use super::*` は親の宣言を参照します。[ファイル間の戻り値解決と実測](docs/return-resolution-evaluation.md)も参照してください。一般のワイルドカードインポート、依存クレートの解決、trait の選択には対応していません。型名が重複すると候補が混ざり、型が不明な呼び出しや関数値は漏れます。広く探す場合は `committags ref run` のように単純名で検索してください。[実測と制約](docs/tree-sitter-scopes.md)

同じ型を返す `From::from` と `Default::default` では、複数の変換候補があっても後続メソッドを検索できます。短い検索名でのファイル間推定には、変換の署名と後段の定義が同じファイルにあり、一意に絞れることなどの条件があります。入力型から個々の変換実装を選択する処理はありません。

同じクレートの `pub use` と `pub(crate) use` は、グループ、別名、ワイルドカードを含め最大4段まで追跡します。公開パスの定義は `committags def 'crate::prelude::Text::color_range'` のように検索できます。通常の `use foo::*` の完全な名前解決や依存クレート経由の再公開には対応していません。[v61 の評価と制約](docs/rust-five/r3-r4.md)も参照してください。

短い `ref '型名::メソッド名'` では、明示された標準ライブラリのパスとテスト専用の定義による同名型の混同を抑制します。タプル、`Some`・`Ok`・`Err` のパターン分解、型が分かるコールバックの先頭引数に対応します。同名の別クレートや独自の型ラッパーがあると候補が混ざる場合があります。[v62 の対象範囲・評価](docs/rust-five/r5-r7.md)を参照してください。

Rust の `async fn` は `.await` 後に明示された出力型を使用します。例えば `load().await?.run()` では、`load` の出力が `Result<Job, E>` なら `ref Job::run` の候補になります。同一クレート内の別ファイルにある宣言も対象です。任意の Future 実装や非同期ブロックの出力型は推定しません。

同じモジュールにある `type` 別名は型引数を置換して追跡します。`type A = Counter<0>` の場合、`def A` は別名の宣言、`def A::id` は対応するメソッド、`ref A::id` は別名を明記した呼び出しを検索します。`ref Counter::id` は別名経由も含めて集約します。別ファイルの別名宣言そのものの追跡は対象外です。[v63 の評価と制約](docs/rust-five/r8-r9.md)を参照してください。

## Universal Ctags による定義検索（実験版）

`--parser ctags` は PATH 上の Universal Ctags の `ctags` を直接呼び出します。GNU Global は不要です。Universal Ctags 6.2.1 で動作を確認しています。

```sh
committags --parser ctags index
committags --parser ctags def schedule
committags --parser ctags def schedule --rev HEAD~1
committags --parser ctags --zstd def schedule
```

- `index` と `def` で定義のみを保存します。`ref` は未対応のためエラーで終了します。関数に加え、同名の構造体フィールドなども定義に含まれます。
- `ctags --options=NONE --list-map-extensions` の拡張子を対象にします。Git blob は ID と末尾の拡張子を使った一時ファイルに展開するため、Makefile など拡張子のないファイルや元のファイル名に依存する言語判定には対応しません。
- 個人の ctags 設定は読み込みません。バージョンと拡張子マップをキャッシュキーに含めます。通常版と `--zstd` 版の結合テストは `cargo test --locked --test ctags -- --include-ignored` で実行できます。

## Universal Ctags と字句解析による参照検索（実験版）

```sh
committags --parser ctags-hybrid index
committags --parser ctags-hybrid def schedule
committags --parser ctags-hybrid ref schedule --rev HEAD~1
committags --parser ctags-hybrid --zstd ref schedule
```

定義は `ctags` と同じ方法で抽出します。Universal Ctags が拡張子を認識するファイルのうち C/C++、Rust、Go、JavaScript/TypeScript、Python では、同じ一時ファイルを字句解析して参照候補も保存します。その他の言語は定義のみです。GNU Global と Pygments は不要です。既存の `ctags` とは独立した索引を作ります。

- コメント、文字列、よく使われる予約語を読み飛ばし、ASCII の識別子を抽出します。同じ名前・行の出現から定義の件数を引き、同じ行の再帰呼び出しなどを残します。NUL を含むファイルは定義・参照ともに抽出を省きます。
- 検索対象のコミット内に同名の定義がある場合に参照候補を表示します。スコープや型は解決しません。同名のローカル変数、宣言やマクロ引数も候補になり得ます。テンプレート文字列の埋め込み式、正規表現、複雑なリテラル、非 ASCII 識別子などでは取りこぼしや誤検出があります。

## GNU Global による多言語検索（global-pygments）

`--parser global-pygments` を指定すると C/C++ に加えて Go（.go）、Rust（.rs）、JavaScript（.js）、TypeScript（.ts）を検索できます。JSX と TSX は対象外です。通常版と `--zstd` の両方で使えます。

```sh
committags --parser global-pygments index
committags --parser global-pygments def parse_batch
committags --parser global-pygments ref parse_batch --rev HEAD~1
committags --parser global-pygments --zstd def parse_batch
```

GNU Global の native-pygments 設定、Pygments プラグイン、Universal Ctags、Python と Pygments が必要です。組み込みパーサーが C/C++ を扱い、追加言語では Universal Ctags が定義、Pygments が参照候補を抽出します。名前の一致で検索するため、別の型、スコープ、言語の同名シンボルも混在します。元のパスに依存する言語判定には対応していません。

- インデックス作成と検索の両方で同じ `--parser` を指定してください。旧名 `--parser native-pygments` も互換用に受け付けます。
- 永続化先は従来の SQLite です。GTAGS 一式は解析中の一時ファイルです。解析設定が異なると C/C++ も別々に保存します。`cache stats` と `cache gc` は選択した DB 内の全パーサー設定が対象です。
- GNU Global の設定・版、Universal Ctags と Pygments の版、プラグインと補助スクリプトの内容をキャッシュキーに含めます。Universal Ctags の個人設定など外部ツールの設定変更をすべて検出するわけではありません。
- 起動時は GNU Global の版と有効な設定を毎回確認します。追加ツールの版とハッシュは各 SQLite DB の `pygments_probe` に 1 件保存します。実行ファイル、プラグイン、Python のパッケージや検索パスなどの変更を検出すると再確認します。
- 新規解析する追加言語ごとに、同じバッチで小さな関数の定義と呼び出しを抽出できるか確認します。失敗した場合、その索引は保存されません。
- 追加依存をインストールした環境では `cargo test --locked --test native_pygments -- --include-ignored` で多言語の結合テストを実行できます。

## バイナリと不正なタグの扱い

全モードで NUL バイトを含む blob をバイナリとみなし、タグを作りません。拡張子だけでは除外しないため、同じ拡張子のテキストは解析対象です。NUL を含む UTF-16 のテキストも除外されます。

GNU Global 系と Universal Ctags 系のモードでは、タグ出力のうち UTF-8 として不正な行だけを破棄します。除外した blob 数と不正な行数は発生時にバッチごとに標準エラーで警告します。外部コマンドの異常終了やタグ形式のエラーは引き続き索引構築の失敗として扱います。

この除外規則の導入に伴い、外部パーサーの索引は初回利用時に再構築します。Tree-sitter のキャッシュキーは変わりません。

## 現在の実装

- SQLite DB を Git common directory の `committags/metadata.sqlite3` に保存し、worktree 間で共有します。
- 同一 tree と解析設定の索引を再利用します。異なる tree 間でもblob ID・拡張子・解析設定が一致するタグを共有します。
- GNU Global 系のモードでは未解析の blob を一時ファイルに展開し、GNU Global に一括で渡します。参照は対象 tree に同名の定義がある場合のみ表示します。型やスコープによる区別は行いません。
- UTF-8 のパスとタグを想定しています。キャッシュの使用量確認と手動 GC には `cache stats` と `cache gc` を使えます。

## 完全索引と差分索引

初回は対象ファイルの一覧を保存します。新しい tree では同じ解析設定の完全索引と Git の差分を比較し、変更パス数が最少のものを基準にします。変更パス数が新しい tree の対象ファイル数の 1/8 以下なら差分索引を作ります。rename は削除と追加の 2 件、実行ビットのみの変更は 0 件です。

差分索引には追加・変更後のパスと blob の対応、および基準から除外する変更・削除前のパスを保存します。検索で読むのは基準の完全索引と差分索引の最大 2 層です。新規作成時の標準エラーに出る `kind=full` の `entries` は全対象パス数、`kind=delta` の場合は変更パス数です。`parsed` は実際に再解析した blob 数です。

Phase 1 の既存索引は完全索引として利用できます。旧バージョンは差分索引を解釈できないため、更新後の DB を旧バージョンと共有しないでください。

開発時の確認には `cargo test --locked` を使います。Rust・Go・TypeScript の[修飾名検索のテスト対応表](docs/scope-test-coverage.md)には、既知の取りこぼしや誤検出の再現方法もまとめています。[設計文書](docs/design.md) と [課題・ロードマップ案](docs/issues.md) も参照してください。

## 並列解析とキャッシュ管理

未解析の blob は最大 128 個ずつに分けます。Tree-sitter では合計が 8 MiB を超える手前でも分割し、単体で 8 MiB を超える blob は単独で解析します。各ワーカーは複数のバッチで同じ `git cat-file --batch` を使い、同じバッチ内の次の blob を 1 件先読みします。

Tree-sitter の C/C++ 解析では、64 KiB 以上のソースで単純な数値マクロ定義だけが並ぶ場合、構文木の生成を省略します。ファイル全体を確認し、対応できない条件分岐、行継続、複雑なマクロなどがあれば通常の構文解析に戻ります。

既定の並列度は利用可能な CPU 数を基準に、Tree-sitter の解析は最大 6、GNU Global・Universal Ctags の解析と圧縮ブロックの展開は最大 4 です。`-j 1` で直列にできます。ワーカー数を増やすとメモリと一時領域の使用量も増えます。

```sh
committags index -j 4
committags cache stats
committags cache gc --keep 10 --dry-run
committags cache gc --keep 10
```

- `stats` は完全索引数、差分索引数、blob 数、DB 容量、SQLite のメモリマップ上限を表示します。容量と上限の単位はバイトです。
- `gc` は最近利用した索引を指定数（既定 10）と、それらが必要とする完全索引を残します。残る索引の総数は指定数を超えることがあります。容量の制御は手動で、バイト数の上限はありません。
- `--dry-run` は削除予定数と現在の統計を表示します。`--keep 0` は全 worktree で共有するキャッシュをすべて削除します。Git の履歴や作業ファイルは変更しません。
- 削除後に SQLite の VACUUM を実行するため、DB の再構築用に一時的な空き容量が必要です。

同じシンボル・種別・blob の複数行を昇順にまとめ、行番号の差を可変長整数で保存します。旧形式の整数行も読み取れます。既存データは自動再圧縮しません。Phase 3 で作成した DB を古いバージョンから利用しないでください。

[Linux 全ツリーと kernel/ の性能評価](docs/benchmarks.md)

## 索引構築の計測

`COMMITTAGS_PROFILE=1 committags index` で新規構築時の内訳を標準エラーに出力します。既存の索引がある場合は再構築しません。

- `pipeline` は解析とタグ保存の経過時間、`wait` は解析結果待ち、`sqlite_insert` は行番号の圧縮と挿入、`rows` は追加レコード数です。
- `git_workers` と `parser_workers` は各ワーカーの所要時間の合計で、並列実行時には経過時間を超える場合があります。

新規タグは blob ID 1,024 件ごとの範囲に分けて保存します。旧形式のタグも同時に検索できるため、既存キャッシュの削除は不要です。新形式の書き込み後は、同じキャッシュを使うすべての worktree で更新版を利用してください。旧版は新規タグを読み取れません。

## 履歴・復旧テスト

`cargo test --locked` で、2 つの worktree からの同時検索、merge と revert、同一 tree の再利用、索引構築中の強制終了からの復旧（Unix）を検証できます。

Linux カーネルのローカル clone を使った大規模な検証には Python 3 が必要です。以下のスクリプトはそれぞれ target 以下に一時 clone を作り、終了時に削除します。元のリポジトリの作業ツリーやキャッシュは変更しません。

```sh
cargo build --release --locked
python3 benches/history.py /path/to/linux --count 1000
python3 benches/recovery.py /path/to/linux
```

履歴測定は指定した clone の HEAD から第一親を遡ります。復旧試験は Linux 上で一時 clone の索引構築用プロセスグループだけを強制終了します。いずれも [測定結果と条件](docs/benchmarks.md) を参照してください。

## 実験版の zstd 圧縮

`experiment/zstd-blocks` では `--zstd` を付けると Git common directory の `committags/zstd.sqlite3` を使います。通常版の `metadata.sqlite3` とは独立しており、初回は既存キャッシュがあっても解析します。両方式を使うと両方の DB がディスクを消費します。

```sh
committags --zstd index
committags --zstd def schedule
committags --zstd ref schedule --rev HEAD~100
committags --zstd cache stats
committags --zstd cache gc --keep 10 --dry-run
```

旧実験版（`554e269`）の圧縮 DB は、最初の `--zstd` 実行時に自動で移行します。`cache stats` と `cache gc --dry-run` でも移行は発生します。タグの再解析は不要ですが、テーブルのコピーと VACUUM に一時的な空き容量が必要です。移行後の DB は旧実験版では読めないため、共有する worktree では同じ版を使ってください。通常版の DB は移行対象外です。

圧縮版では `-j` がブロックの並列展開数の上限も指定します。候補が少なければ 1 スレッドで処理します。圧縮前のブロックサイズの目安は `--block-kib`（1～1024、既定 16）、圧縮レベルは `--zstd-level`（1～19、既定 3）で指定します。設定は新たに書くブロックに適用します。設定を変えても既存の索引は再利用します。GC で一部のタグを除去したブロックはその時の圧縮レベルで再圧縮します。

```sh
committags --zstd --block-kib 64 --zstd-level 6 index
```

従来の行番号圧縮のみを使う通常版と比較する場合は、対象リポジトリを別途用意し、このプロジェクトのルートで次のコマンドを実行します。各スクリプトは対象の Git オブジェクトを共有する一時 clone を作成します。

```sh
cargo build --release --locked
python3 benches/zstd.py /path/to/linux
python3 benches/recovery.py /path/to/linux --zstd
python3 benches/history.py /path/to/linux --zstd --count 1000
```

詳細は [圧縮ブロックの保存形式](docs/storage-format.md) と [測定結果](docs/benchmarks.md) を参照してください。
