# JavaScript の修飾名検索

v25 から JavaScript 文法で得た構文木を TypeScript と共通の解析処理に渡す。対象は `.js`、`.jsx`、`.mjs`、`.cjs`。標準タグと JSX のクエリで単純名検索を維持し、既存のスコープ索引に修飾名と呼び出しを記録する。履歴の解析に Node.js や npm install は不要。

## 対応範囲

- JS1 では相対 import、別名、再エクスポート、継承、`new`、`this`、`super` をたどる。定義ファイルは `src/math/Vector3.js#Vector3.copy` のように指定できる。継承されたメソッドの参照は宣言元に集約される。
- JS2 では文字列リテラルの `require` を変数に束縛する。分割代入、別名、プロパティ取得、`module.exports` による再公開、オブジェクト形式の公開、`exports.f`、`obj.f`、`Ctor.prototype.f` への関数代入を扱う。直接の require の結果へのメソッド呼び出しは名前付きエクスポートと既定オブジェクトの両方を候補にする。
- JS3 では直前の JSDoc の `@param`、`@type`、`@return`、`@returns` を読む。単純な型名と import 別名、戻り値の `this` に対応する。戻り値は既存の呼び出し列の解決に使う。

動的な require、実行時のプロトタイプ変更、複雑な JSDoc の union やジェネリクス、フレームワークが渡す引数の推論には未対応。同名のオブジェクトや複数候補のあるモジュールでは誤検出があり得る。Express の `(req, res) => res.send(...)` は引数の型が不明なので `ref send` も併用する。

## v24 と v25 の比較

Express はローカルの expressjs/express の 2b406871 を一時クローンした。three.js は指定先の HEAD が未確定だったため、前回取得した mrdoob/three.js の a4b7d83 の src/ のみを使った（JS 766ファイル）。件数は CLI の出力行数で、全件の正解判定はしていない。

| 検索語 | def 変更前 → 後 | ref 変更前 → 後 |
|---|---:|---:|
| send | 2 → 2 | 424 → 424 |
| res.send | 0 → 1 | 0 → 4 |
| lib/utils.js#normalizeType | 0 → 1 | 0 → 3 |
| lib/express.js#createApplication | 0 → 1 | 0 → 428 |
| copy | 114 → 114 | 511 → 511 |
| Vector3.copy | 0 → 1 | 0 → 47 |
| Vector3.multiplyScalar | 0 → 1 | 0 → 22 |
| Vector3.set | 0 → 1 | 0 → 42 |
| Vector3.clone | 0 → 1 | 0 → 4 |
| Mesh.add | 0 → 1 | 0 → 19 |
| src/math/MathUtils.js#clamp | 0 → 1 | 0 → 47 |

`res.send` は lib/response.js の125行目で定義され、同ファイルの250、309、334、933行目で `this.send` として参照される。src/core/BufferGeometry.js の916、917行目では `copy(...).multiplyScalar(...)` の後段も検出した。

リリースビルドの通常版で新規クローンごとに index を1回実行した参考値。容量は初回構築直後の metadata.sqlite3。構築時間と SQLite のページ数は実行ごとに変動する。

| 対象 | 構築時間 v24 → v25 | 容量 v24 → v25 |
|---|---:|---:|
| Express | 230 → 292 ms | 240 → 312 KiB |
| three.js src/ | 245 → 356 ms | 692 → 1448 KiB |

通常版と zstd 版の検索テストは `cargo test --locked --test tree_sitter javascript_` で実行できる。

## ストレージ削減の検討

v25 の通常版で各 HEAD を新規構築し、SQLite の dbstat でページ容量を集計した。three.js は上記と同じ src/ のみ。TypeScript と JavaScript が共有する ts_scopes は、修飾名、定義フラグ、blob、参照元モジュールや呼び出し列、行番号を保持する。主キーが検索索引を兼ねる WITHOUT ROWID 表なので、この表に別の主キー索引はない。

| 対象 | DB 全体 KiB | ts_scopes KiB | ts_edges と ts_edge_names の合計 KiB |
|---|---:|---:|---:|
| Express 2b406871 | 312 | 76 | 8 |
| three.js src/ a4b7d83 | 1452 | 644 | 132 |
| LangChain.js 07dcbf89c | 4132 | 1920 | 376 |
| VS Code 2b340e82846 | 92396 | 52920 | 2676 |

前節とは別の構築で、ページ数には多少の差がある。VS Code では通常参照の source が約11.1 MB、呼び出し列の source が約4.5 MB を占めた。three.js では通常定義の symbol が約124 KB あり、5538行のうち5472種類が異なる。クラス名部分は再利用できる。

### 辞書化の試算

元の行を一時 SQLite 表に再格納した。候補文字列の出現回数を N、文字数を L とし、N × (L − 3) > 2L + 24 の場合だけ辞書に登録した。辞書は整数主キーと一意な文字列を持つ。参照元列は3バイトの BLOB に置換し、修飾名は全文または最初のドットの前だけを同様に置換した。各案で同じ文字列は同じ ID を使った。前半だけを置換する場合はドットを省いて後半を連結した。未登録の文字列は TEXT のまま残した。

以下は VACUUM 後の ts_scopes と辞書、一意索引の合計 KiB。右端は元の DB 全体も VACUUM した上で表の差分を当てはめた推計で、初回構築時の空きページ削減を辞書の効果から除外した。

| 対象 | 現行 | source | source ＋ symbol 全文 | source ＋ クラス名部分 | DB 全体の推計（クラス名案） |
|---|---:|---:|---:|---:|---:|
| Express | 72 | 60 | 56 | 60 | 304 → 292 |
| three.js src/ | 568 | 532 | 512 | 484 | 1320 → 1236 |
| LangChain.js | 1676 | 1404 | 1272 | 1316 | 3728 → 3368 |
| VS Code | 46044 | 34468 | 30608 | 30268 | 81844 → 66068 |

### 実装順と制約

1. source を先に辞書化する。検索条件の symbol は変わらず、取り出した行の復号だけで済む。既存の Rust・Go の辞書を流用する場合は ID 上限と GC の参照追跡に注意する。別辞書なら既存言語との ID 競合を避けられる。
2. クラス名部分を辞書化する。履歴内で TEXT と BLOB が混在するときは検索キーを両方照合する。内部キーの接頭辞も区別する。全文案との併用は検索候補数を増やすので別途評価する。
3. ts_edges の逆引き索引は参照検索に必要。SQLite は WITHOUT ROWID 表の二次索引にも主キーの残りを格納する。パスの辞書化は候補だが、VS Code では表と索引の合計でも全体の約3%にとどまる。

Python のメモリ内 SQLite で内部キーを除く頻出100語の参照行を取得した参考値（6回の中央値）は、現行からクラス名案で three.js が 0.72 → 0.98 ms、VS Code が 28.86 → 29.86 ms。辞書 ID の検索を追加し、変換済みキーは事前集計した対応表から取得した。source は相関サブクエリで復号した。CLI の履歴解決やファイル照合は含まない。採用前には通常版と zstd 版で結果一致、検索時間、差分更新、複数世代の容量と GC を確認する。

## v26 の辞書化の実測

上記の source とクラス名部分の辞書化を実装した。Rust・Go と共通の辞書を使う。[保存仕様](storage-format.md) に登録条件、形式、GC の扱いを記載した。試算と同じコミットで v25 と v26 の新規 DB を比較した。表は辞書と索引を含む DB 全体の KiB。通常版と zstd 版は別々に構築した。

| 対象 | 通常版 v25 → v26 | zstd 版 v25 → v26 | 通常版の ref 中央値 v25 → v26 |
|---|---:|---:|---:|
| Express | 312 → 296 | 300 → 272 | 10.96 → 11.25 ms |
| three.js src/ | 1452 → 1336 | 1192 → 1092 | 9.10 → 9.88 ms |
| LangChain.js | 4132 → 3740 | 3372 → 2944 | 11.03 → 12.17 ms |
| VS Code | 92396 → 74072 | 70436 → 52160 | 61.99 → 64.76 ms |

通常版は各リポジトリで参照行の多い修飾名10語に前回の代表例を加えた延べ49検索条件で、def と ref の標準出力が一致した。空の結果も含む。ref は構築済み DB で各語5回、実行順を交互に変え、CLI 起動を含めた各語の中央値からさらに中央値を取った。今回は全対象で 0.29〜2.77 ms 増加した。実行環境の揺らぎがあり、差をすべて復号コストとは断定できない。

zstd 版では HEAD から第一親を2回遡り、各世代2語の def と ref を比較した。3世代の容量は Express が 304 → 280 KiB、LangChain.js が 3388 → 2956 KiB、VS Code が 70460 → 52176 KiB。three.js は src/ の単一スナップショットのみ。いずれも結果が一致し、cache gc --keep 1 後も最後に検索した世代の ref が変わらないことを確認した。

[three.js 全体での v42 評価と改善候補](javascript-three-v42.md)

## JS4 コンストラクタで代入するメソッド（v43）

名前付きクラスのコンストラクタで `this.render = function (...) { ... }` や `this.clear = () => ...` をクラスのメソッドとして登録する。通常の関数式の本体でも所有クラスを使い、直前の JSDoc の引数型や `@returns {this}` を既存の呼び出し列に反映する。入れ子の通常関数やオブジェクトメソッド、static constructor、コンストラクタ以外のメソッドでの代入は対象外。動的なプロパティ名や変数経由の関数代入は追跡しない。解析設定を v43 に更新した。

[three.js の v42 評価](javascript-three-v42.md) と同じコミット・候補行で再測定した。通常版と zstd 版で関数代入の修飾名 def が 0/80 → 80/80、通常メソッドは 162/162 を維持した。80個の修飾名のうち ref が返ったものは 0 → 24 個、各検索の参照行数の合計は 0 → 40 行で、両形式の出力は一致した。例として WebGLRenderer.clear は4行、LoadingManager.getHandler は5行。WebGLRenderer.render は1665行の定義を検出し、参照は0行のまま。型が特定できない renderer を名前だけで WebGLRenderer とみなすことはしない。

回帰テストは `cargo test javascript_constructor_assignments` で実行できる。

## JS5 メソッド本体から後方のモジュール定数を参照する場合（v44）

import とクラス名の収集後に、ファイル直下の `const x = new ClassName()` を先読みする。export 付きと複数宣言も対象。通常の束縛が見つからないクラスメソッド本体でのみ補完するため、コンストラクタの名前がメソッドの引数に隠れても型の出所は変わらない。引数、分割代入、同じブロックの後方のローカル宣言による隠蔽も確認する。モジュール直下での初期化前の呼び出し、計算されたメソッド名、通常関数単独の本体、let、任意のファクトリ呼び出しは先読みの対象外。実行時にメソッドが初期化前に呼ばれるかどうかは判定しない。

[three.js の評価](javascript-three-v42.md) と同じ標本で、宣言より前の参照は 0/6 → 6/6。通常版と zstd 版ともに宣言後の31件、this の11件、通常定義162件と JS4 の定義80件を維持した。v43 と v44 の通常版で12メソッドの ref 行集合を比較し、Vector3.copy が86行から89行、Vector3.normalize が41行から44行に増え、消えた行はなかった。回帰テストは `cargo test javascript_late_module_constants` で実行できる。

## JS6 JSDoc 付きインスタンスフィールド（v45）

クラス本体のフィールド、コンストラクタ直下の `this.name = value`、および `Object.defineProperties(this, { ... })` の各プロパティの直前にある `@type` を読む。単純な型名、import 別名、配列、先頭に ? が付く nullable 型などを扱う。ローカル変数への代入、配列の添字やコールバック、戻り値の連鎖は既存の型解決を利用する。null の可能性や実行時の再代入は判定しない。

アロー関数と JS4 のインスタンスメソッドにはフィールド情報を引き継ぐ。静的メソッド、通常の入れ子関数、オブジェクトリテラルのメソッドでは引き継がない。動的なキー、条件分岐内の初期化、任意の別インスタンスからのフィールド参照は今回の対象外。回帰テストは `cargo test javascript_documented_fields` で実行できる。

[three.js 評価](javascript-three-v42.md) と同じコミット・12検索で、修飾名ごとの ref 行数の合計が v44 の376行から444行になった。既存行の消失はなく、追加68行はすべて src/ 内。通常版と zstd 版で各検索の行集合が一致し、通常定義162件と JS4 の定義80件を維持した。以下は行数が変化した検索。正解率の測定ではない。

| 修飾名 | v44 | v45 |
|---|---:|---:|
| Vector3.copy | 89 | 135 |
| Vector3.add | 24 | 31 |
| Vector3.normalize | 44 | 46 |
| Matrix4.multiplyMatrices | 17 | 20 |
| Object3D.traverse | 1 | 2 |
| BufferGeometry.setAttribute | 101 | 102 |
| EventDispatcher.dispatchEvent | 25 | 29 |
| Texture.dispose | 9 | 13 |

Object3D.js:1116 の children[i].traverse() は Array<Object3D> と注釈された this.children を経由して検出した。同ファイル472行の this.position.copy() はプロパティ記述子の Vector3 の注釈から検出した。WebGLRenderer.render の参照は引き続き0件。

## v45 時点の残課題と優先順

[three.js の評価対象](javascript-three-v42.md) で追加調査した。以下の件数は構文の候補数で、改善する参照数の予測ではない。

1. JS8 はコンストラクタ直下の `this.field = new Type()` から JSDoc のないフィールドの型を補う。src/ で直前にブロックコメントがなく同じファイルに呼び出しがある候補は32件。型注釈とローカル変数の隠蔽を優先する。
2. JS7 は継承元の検索を計測する。通常版の ref を7回実行した中央値は EventDispatcher.dispatchEvent が96.5 ms、BufferGeometry.setAttribute が52.5 ms、Vector3.copy が8.3 ms。SQL と継承経路の内訳を確認する。
3. JS9 は import されていない JSDoc 型名を一意に解決できる場合に補う。build/ の重複定義に注意する。
4. JS10 は JSDoc の Union 型を扱う。CubeCamera.js の Renderer と WebGLRenderer の組は render 呼び出しが6行ある。src/ で縦棒を含む @param は462行。
5. JS11 の別インスタンスのフィールドと JS12 の戻り値推論は検索時間と容量を見て判断する。JS13 の HTML 内スクリプト解析は後回しにする。new THREE.WebGLRenderer( を含むファイルは HTML 524件、JS 14件だった。

## JS8 と JS7 の実装と評価（v46）

### JS8 初期化式によるフィールド型推論

コンストラクタ直下の `this.x = new Type(...)` で、単純な識別子 Type の束縛を使う。明示的な @type を優先し、コンストラクタ引数や直下のローカル変数が Type を隠す場合、同じプロパティに直下で複数回代入する場合、未対応の型注釈がある場合は初期化式から推定しない。別ファイルのクラスを既定 import して使うため、JS の独立した `export default ClassName;` もローカル宣言と結び付ける。条件分岐や後からの再代入を追う制御フロー解析は行わない。解析設定を v46 に更新した。

[three.js 評価](javascript-three-v42.md) と同じ a4b7d83da1 の src/ から、タブ2段で始まる this.field = new Type( のうち、直前の空白を除いた文字列がブロックコメント末尾で終わらない行を選んだ。同じファイルの this.field.method( を Type.method の ref と照合した。修飾名・ファイル・行で重複を除いた137候補中、v45 は5件、初期化式のみの試作は21件、既定 export 対応後は93件が一致した。既存5件は維持。型名とクラスの同一性を人手で全件確認した正解率ではない。

- AudioListener.js の179、183行で Timer.update と Timer.getDelta を検出した。
- 未一致44件のうち33件は Map、WeakMap、AbortController。残る11件は Vector4 と ShaderNode。WebGLState.js:141 のような new Vector4().fromArray(...) は初期化式がメソッド呼び出しのため対象外。
- 初回の cache stats は通常 5,033,984 → 5,046,272 bytes、zstd 3,768,320 → 3,809,280 bytes。ページ割り当ての変動を含む。

### JS7 ワイルドカード再エクスポートの探索

初期計測で EventDispatcher.dispatchEvent の探索約100 msのうち約93 msがワイルドカード経由の確認だった。検索ごとにファイル別に export * と default を索引化し、名前別の前方の辺を呼び出し列の解決と共有する。参照検索では逆引きを使い、宣言・明示的な辺・次のワイルドカードのいずれにも到達しない経路を省く。曖昧な公開と明示的な上書きを区別するため、競合する候補と元の辺の順序を維持する。DB に索引は追加しない。

JS8 の同一データで JS7 前後の通常版と JS7 後の zstd 版を比較し、フィールドの候補と従来の12検索を合わせた77種類の ref の行集合が一致した。JS8 で既定 export が増えたため、以下は最終的な利用者への影響を測るための v45 と v46 の比較。通常版の構築済み DB に対し release CLI の起動順を交互に変え、各11回の中央値を記録した。負荷が変わるため別の測定回の絶対値とは直接比較しない。

| ref | v45 ms | v46 ms |
|---|---:|---:|
| EventDispatcher.dispatchEvent | 151.90 | 52.52 |
| BufferGeometry.setAttribute | 93.02 | 19.66 |
| Material.dispose | 65.61 | 26.76 |
| Object3D.traverse | 44.03 | 25.19 |
| Vector3.copy | 17.31 | 16.07 |
| Vector3.add | 37.68 | 40.80 |

従来の12検索では Material.dispose が4行増え、ほかの11検索は変化なし。軽い検索では速度差の方向が一定しない。回帰テストは `cargo test javascript_constructor` と `cargo test javascript_wildcard` で実行できる。

## JS9・JS10 JSDoc の未解決型と Union 型（v47）

JS9 では明示 import とローカルの束縛を優先し、束縛のない大文字始まりの単純な型名だけを検索時に解決する。呼び出し側の blob に定義パスを固定しない。JSDoc を記述したファイルを基準に、指定リビジョンの修飾名索引で次の順に候補を選ぶ。

1. 同じファイル内の定義。
2. 最も近い src/ ディレクトリの下にある同名の JS 定義が1ファイルならそれを採用する。複数なら未解決とする。
3. その範囲に候補がなければ、リポジトリ全体の JS 定義が1ファイルの場合に限り採用する。

この規則は three.js の src/ と build/ の重複を区別するための近似。パッケージ境界や実行時の可視性を保証せず、同一ファイル内の同名宣言は区別しない。明示した import は build/ が宛先でも優先する。

JS10 は `@param {(Renderer|WebGLRenderer)} renderer` のような最上位の Union 型を、括弧の有無を問わず最大8要素まで扱う。@type と @returns も同じ規則を使う。null、undefined、void、boolean、number、string は候補から除外する。入れ子の Union や複雑な型式は対象外。呼び出し列の途中で Union 型が返る場合も候補に展開する。同じメソッドが両方にあれば両方の ref に現れる。実行時の型の絞り込みは行わない。

### three.js での評価

a4b7d83da1 のツリー全体を release 版で解析した。JS8 の77検索に Renderer.render と WebGLRenderer.clear のファイル指定検索を追加。v46 から v47 で検索ごとの行集合に合計29行の追加があり、削除は0行。通常版と zstd 版で79検索すべての行集合が一致した。追加行の合計には複数の型に対応する同じ行を含む。

| 対象（src/ の宣言を指定） | v46 | v47 |
|---|---:|---:|
| WebGLRenderer.render | 0 | 6 |
| Renderer.render | 1 | 9 |
| WebGLRenderer.clear | 4 | 5 |
| Object3D.traverse | 2 | 3 |
| Vector3.add | 31 | 32 |

CubeCamera.js の222、226、230、234、238、247行は両方の render の候補。QuadMesh.js の103、118行は Renderer.render のみ。WebGLRenderer.js:1478 の scene.traverse() と WebGLCubeRenderTarget.js:172 の renderer.clear() も検出した。

初回 cache stats は通常 5,046,272 → 5,091,328 bytes、zstd 3,809,280 → 3,858,432 bytes。従来の12検索と追加2検索で、構築済み通常版の CLI を交互に各9回実行した。各中央値の合計は 383.06 → 382.46 ms で、この標本では差が小さい。

`cargo test javascript_jsdoc` で import 優先、同名定義の追加と旧リビジョンへの再訪、GC、配列・戻り値・Union の候補、上限を通常・zstd の双方で確認できる。

## v48 の共通化

[JS・TS の定数とフィールド、JS・TS・Python の Union 型の対応範囲と回帰テスト](cross-language-v48.md)を参照。
