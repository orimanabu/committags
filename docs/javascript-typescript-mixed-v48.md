# Next.js と Socket.IO の JS・TS 混在評価（v48）

committags 48e3402 と v47（4c48054）の release 版を比較した。対象はローカルの vercel/next.js 79f98abfd9 と socketio/socket.io 14be6b22。各 HEAD の checkout なしクローンでツリー全体を索引化した。依存パッケージのインストールや対象プロジェクトのビルドは行っていない。

| 対象 | JS 系 | TS 系 | v48 の全言語解析 blob 数 |
|---|---:|---:|---:|
| Next.js | 12,931 | 16,324 | 26,648 |
| Socket.IO | 202 | 183 | 474 |

JS 系は js・jsx・mjs・cjs、TS 系は ts・tsx・mts・cts の追跡ファイル。型宣言、テスト、サンプル、追跡済み配布物を含む。解析 blob 数は同じ内容を再利用するためファイル数とは一致しない。

## 1. ソースを直接指す相対 import

Next.js の呼び出し側から相対 import と変数に代入する require を抽出した。500,000文字を超えるファイルと呼び出し側の .d.ts を除き、拡張子の補完、index、対応する .js → .ts / .tsx を考慮してソース候補が1件に決まるものを選んだ。対象は定義元で直接 export された名前付き関数・クラス（名前を持つ default 宣言を含む）。別名を反映した呼び出し位置を Tree-sitter の call_expression、new_expression、JSX の開始タグ・自己終了タグで照合し、文字列内の候補4件を除外した。正解集合の全数調査ではなく、対応可否を比較するための標本。

| 呼び出し側 → 定義側 | 構文 | ファイル指定 ref | 単純名 ref |
|---|---|---:|---:|
| JS → TS | 呼び出し・new | 83 / 83 | 80 / 83 |
| TS → JS | 呼び出し・new | 63 / 63 | 61 / 63 |
| JS → TS | JSX | 0 / 34 | 34 / 34 |
| TS → JS | JSX | 0 / 9 | 9 / 9 |

定義元78キーすべてでファイル指定 def が宣言行と一致。ファイル指定 ref は v47・v48 通常版・v48 zstd 版で上表の各行の有無が一致した。単純名は定義側の名前で検索した。無関係な行の混入率は未測定。

- JS → TS の .github/actions/pr-stack-ci-gate/gate.test.js:184 は runGate を gate に変更して呼ぶ。ファイル指定では別名でも検出できた。
- TS → JS の examples/with-sfcc/pages/index.tsx:44 は ../sfcc.js の既定 import の getProducts を検出した。
- test/unit/link-without-router/link-without-router.test.tsx:12 の Hello は単純名では検出する。queries/jsx.scm でタグ名を収集する一方、スコープ付きの参照としては記録していない。

Socket.IO では同じ抽出条件で言語をまたぐ相対 import が2組あり、上表の対象となる呼び出しはなかった。examples/ReactNativeExample/index.js:9 は App を関数値として返し、App.tsx の60行目の定義は見つかるが、この参照は拾えない。逆方向の App.tsx:19 で import する socket.js:3 は export const に格納したインスタンスで、ファイル指定 def も未検出だった。

## 2. パッケージ経由の呼び出し

### Next.js

next/server から NextResponse を名前付き import し、NextResponse.method(...) と呼ぶ構文を抽出。packages/next/src/server/web/spec-extension/response.ts の各メソッドを指定した ref と照合した。

| メソッド | JS 系候補 | TS 系候補 | ファイル指定の一致 | メソッド単純名の一致 |
|---|---:|---:|---:|---:|
| json | 39 | 147 | 0 | 186 |
| next | 78 | 78 | 0 | 156 |
| redirect | 18 | 46 | 0 | 64 |
| rewrite | 81 | 45 | 0 | 126 |
| 合計 | 216 | 316 | 0 | 532 |

NextResponse.json のようにクラス名を付けてファイル名を省略しても、この標本では一致しなかった。packages/next/server.js は next/dist/... の require をオブジェクトにまとめて公開し、server.d.ts も next/dist/... を再公開する。対象コミットに packages/next/dist/ はない。再公開と生成先から元ソースへの対応の両方を検討する必要がある。別経路では同じ定義の NextResponse.json に33行の参照がある。

### Socket.IO

packages/engine.io-client/test/ の .js で new Socket( を含むファイルについて、構文木の直接呼び出しを行単位で照合した。socket という名前だけでは全箇所の実行時の型を保証できない。

| 対象 | ファイル指定 ref | 単純名 ref |
|---|---:|---:|
| new Socket() | 0 / 77 | 77 / 77 |
| socket.close() | 0 / 51 | 51 / 51 |
| socket.send() | 0 / 46 | 46 / 46 |
| examples/ の socket.io からの名前付き import / require による Server 呼び出し | 0 / 26 | 26 / 26 |

- packages/engine.io-client/test/connection.js:2,10,14 は require("../").Socket、new Socket()、socket.close() を含む。パッケージの main は build/cjs/index.js で、tsconfig.json の rootDir は lib/、outDir は build/cjs/。lib/index.ts が ./socket.js から Socket を再公開する。
- packages/socket.io/package.json の main は ./dist/index.js。上記 build と dist の出力はどちらも追跡されていない。
- 別の問題として packages/engine.io-parser/lib/decodePacket.ts:9 の export const decodePacket = (...) => ... は単純名 def では検出するが、ファイル指定 def では検出しない。lib/index.ts:40,182 の呼び出しもファイル指定で未検出。ここでは ./decodePacket.js からの相対 import を使っている。

## 3. 性能、容量、履歴

空キャッシュから各1回の index と直後の cache stats。通常版と zstd 版の実行順は固定で OS キャッシュは消去していない。構築速度の小さな差を圧縮効果とは断定できない。

| 対象 | v47 通常 秒 / bytes | v48 通常 秒 / bytes | v48 zstd 秒 / bytes |
|---|---:|---:|---:|
| Next.js | 6.96 / 26,972,160 | 7.18 / 26,931,200 | 6.86 / 17,612,800 |
| Socket.IO | 0.63 / 720,896 | 0.60 / 712,704 | 0.61 / 589,824 |

両形式とも HEAD → HEAD~1 → HEAD~2 → HEAD の順に検索対象を変更。通常版で Next.js は83.9 ms（1 blob）、39.0 ms（21 blobs）、15.5 ms（0 blob）。Socket.IO は17.5 ms（0 blob）、24.1 ms（1 blob）、15.3 ms（0 blob）。zstd 版の HEAD 再訪は13.3 ms と13.8 ms。いずれも cached=true、parsed=0。

以下は構築済みの v48 で各検索7回、通常と zstd を交互に実行した CLI 起動込みの中央値を、さらに各10キーで中央値にした。0件の検索も含む。通常版と zstd 版は全20キーで def と ref の行集合が一致した。

| 対象 | def 通常 / zstd ms | ref 通常 / zstd ms |
|---|---:|---:|
| Next.js | 11.95 / 12.30 | 75.80 / 74.90 |
| Socket.IO | 10.25 / 10.00 | 11.60 / 11.05 |

v47 と v48 の20キーの def は同じ。ref は Socket.IO の Server が40行から46行に増えた。追加6行は packages/socket.io/lib/index.ts:363,364,423,424,438,439 の this とプリミティブ型の Union 戻り値注釈。言語をまたぐ呼び出しの改善には数えない。残る19キーは変化なし。

### 再測定用キー

各リポジトリで以下のキーを committags def と committags ref に渡す。シェルではキー全体を引用する。

#### next.js

```text
packages/next/src/server/web/spec-extension/response.ts#NextResponse.json
packages/next/src/server/web/spec-extension/response.ts#NextResponse.redirect
packages/next/src/server/web/spec-extension/response.ts#NextResponse.next
packages/next/src/server/web/spec-extension/request.ts#NextRequest
packages/next/src/server/web/next-url.ts#NextURL.clone
packages/next/src/shared/lib/router/router.ts#Router.push
packages/next/src/client/router.ts#createRouter
packages/next/src/client/resolve-href.ts#resolveHref
packages/next/src/shared/lib/router/utils/parse-url.ts#parseUrl
packages/next/src/server/next.ts#NextServer.prepare
```

#### socket.io

```text
packages/engine.io-client/lib/socket.ts#Socket.close
packages/engine.io-client/lib/socket.ts#Socket.send
packages/socket.io/lib/socket.ts#Socket.join
packages/socket.io/lib/socket.ts#Socket.disconnect
packages/socket.io/lib/index.ts#Server
packages/socket.io-client/lib/socket.ts#Socket.connect
packages/socket.io-client/lib/socket.ts#Socket.disconnect
packages/socket.io-client/lib/manager.ts#Manager.open
packages/engine.io-parser/lib/decodePacket.ts#decodePacket
packages/socket.io-adapter/lib/in-memory-adapter.ts#Adapter.broadcast
```

## 4. 改善の優先順位

| 順 | 候補 | 実装の見込み | 回帰テストの観点 |
|---|---|---|---|
| 1 | JSX タグ名を修飾名の参照にも記録 | 低〜中 | JS・TS 双方向の43行、別名、同名コンポーネント、組み込みタグの除外 |
| 2 | JS で行っている関数式・アロー関数の変数定義処理を TS に共有 | 低〜中 | decodePacket の定義と呼び出し、型付き変数、同名ローカル |
| 3 | パッケージ入口とビルド出力からのソース解決 | 中〜高、対象行数が最大 | Socket.IO の相対ディレクトリ require と rootDir / outDir を先行検証。Next.js の再公開を別に扱う。候補が複数なら推定しない |
| 4 | 関数値・インスタンス公開の参照 | 中〜高 | ReactNativeExample の App と socket。呼び出しと値渡しを区別する |

単純名で拾える箇所は既存のタグを利用できる。上記の主な改善対象は定義元と呼び出し側の関連付け。今回の評価ではパーサーと検索処理を変更していない。
