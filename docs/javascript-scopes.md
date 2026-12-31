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
