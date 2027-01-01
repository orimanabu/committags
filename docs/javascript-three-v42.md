# three.js での JavaScript 評価（v42）

committags 69348d7 の release ビルド、既定の Tree-sitter。対象は mrdoob/three.js の a4b7d83da139eb98d1db64a93deef319751abfc4。ローカルの checkout なしクローンで、build・examples・test を含むツリー全体を索引化した。旧評価の src/ 限定の数字とは直接比較できない。元リポジトリの作業ツリーやキャッシュは変更していない。

## 定義と参照の取りこぼし

src/ の実コードから構文を絞って候補を抽出し、ファイル指定付きの修飾名で CLI の出力に該当ファイルと行番号が含まれるかを確認した。全構文の再現率や適合率を示すものではない。

| 対象 | 一致行 / 候補行 |
|---|---:|
| 通常のメソッド定義 | 162 / 162 |
| コンストラクタ内の this.name = function 形式の定義 | 0 / 80 |
| 同じ80件を単純名で def | 80 / 80 |
| 定義ファイル内の this.method() | 11 / 11 |
| ファイル直下の const で new した変数の呼び出し、宣言が先 | 31 / 31 |
| 同上、宣言が後 | 0 / 6 |

通常定義はタブ1段で引数と開き波括弧が同じ行にある単純な名前のメソッド（constructor 除外）。Vector3 73件、Object3D 42件、BufferGeometry 31件、Texture 9件、Material 7件。代入形式はファイル名と同名のクラスがあり、タブ2段で this に関数式を代入する行。WebGLRenderer 48件、WebXRManager 23件、LoadingManager 9件。参照は下表の12メソッドについて、直接呼び出しを行単位で照合した。

### 改善候補

1. **コンストラクタ内の関数代入**。src/renderers/WebGLRenderer.js:1665 の this.render は def render では見つかる。クラス所有者を修飾名に反映し、関数式の引数と直前の JSDoc を関連付けたい。別の this を持つ入れ子の通常関数は除外する。
2. **後方にあるモジュール定数**。src/math/Box3.js:131 と Vector3.js:911,925 の _vector.copy、Matrix4.js:499,516,521 の _z / _x.normalize が漏れる。宣言はそれぞれ764、1261、1332 / 1330行。トップレベルの const と単純な new の組を先読みし、メソッド本体で参照する場合に限って補う。ローカルの同名変数や初期化前の直接実行には注意する。
3. **JSDoc 付きフィールドと配列**。Object3D.js:137–139 の Array<Object3D> 型の this.children をローカル変数に移し、1116行で children[i].traverse() を呼ぶ参照が漏れる。WebGLRenderer.js:1478 の scene.traverse() も漏れるが、こちらは関数代入と明示 import のない JSDoc 型名も絡む。
4. **継承元の検索時間**。EventDispatcher.dispatchEvent は25行の参照に約94 ms。継承経路の探索や DB アクセスの内訳を計測してから改善を判断する。

## 検索の内訳

各ファイルを指定し、例として committags ref 'src/math/Vector3.js#Vector3.copy' を実行。通常・zstd の def / ref 出力は全件一致。v41（d73497e）との比較でも12検索の ref 行集合は同じで、今回の標本では G4 の増分を確認できなかった。単純な Vector3.copy は build/three.core.js も定義に含むため区別が必要。

| 修飾名 | def | ref 全体 | ref のうち src/ | ref 通常 ms | ref zstd ms |
|---|---:|---:|---:|---:|---:|
| Vector3.copy | 1 | 86 | 47 | 8.55 | 11.07 |
| Vector3.add | 1 | 24 | 19 | 21.90 | 15.80 |
| Vector3.clone | 1 | 13 | 4 | 10.87 | 10.37 |
| Vector3.normalize | 1 | 41 | 25 | 11.91 | 11.33 |
| Matrix4.multiplyMatrices | 1 | 17 | 13 | 9.10 | 8.86 |
| Object3D.add | 1 | 51 | 19 | 23.19 | 28.57 |
| Object3D.traverse | 1 | 1 | 0 | 16.61 | 22.41 |
| BufferGeometry.setAttribute | 1 | 101 | 71 | 40.28 | 46.22 |
| Material.dispose | 1 | 2 | 1 | 33.38 | 32.40 |
| EventDispatcher.dispatchEvent | 1 | 25 | 23 | 94.26 | 95.73 |
| Texture.dispose | 1 | 9 | 8 | 13.19 | 10.81 |
| WebGLRenderer.render | 0 | 0 | 0 | 4.92 | 6.23 |

## 性能と履歴

各クエリ7回の中央値を取り、検索の代表値は未検出も含む12件の中央値。CLI 起動込み。index は各条件1回、通常 → zstd の順で OS キャッシュは消去していない。容量は cache stats の bytes。

| 項目 | 通常 | zstd |
|---|---:|---:|
| 初回 index（1,775 blobs） | 1.481 s | 1.557 s |
| 初回容量 | 4,898,816 B | 3,719,168 B |
| def | 5.26 ms | 5.16 ms |
| ref | 14.90 ms | 13.57 ms |
| HEAD~1 初回 | 36.13 ms | 36.10 ms |
| HEAD~2 初回 | 36.40 ms | 41.78 ms |
| 3世代の容量 | 4,907,008 B | 3,727,360 B |
| HEAD 再訪 | 7.04 ms | 5.22 ms |
| HEAD~1 再訪 | 5.28 ms | 7.80 ms |

両形式とも過去2世代への移動で各1 blob だけ解析し、再訪は cached=true、parsed=0。初回容量は zstd で約24%減。短い測定のため速度の優劣は断定しない。
