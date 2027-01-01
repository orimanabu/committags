# TypeScript の修飾名検索と VS Code・LangChain.js での評価

[修飾名検索のテスト対応表と既知の制約の再現方法](scope-test-coverage.md)

既定の Tree-sitter パーサーで `.ts`、`.tsx`、`.mts`、`.cts` を対象にする。TypeScript コンパイラや言語サーバーの起動、依存パッケージのインストールは不要。

## 使い分け

- `committags ref parse` は単純名で広く探す。
- `committags ref URI.parse` は呼び出し先を推定できた行を探す。Go の同名の修飾名も検索対象になる。
- `committags ref 'src/vs/base/common/uri.ts#URI.parse'` は定義ファイルを指定し、その定義を参照する呼び出しを探す。トップレベル関数も `lib/util.ts#start` の形で指定できる。
- 同じ指定で `def` を使うと定義を探せる。`--rev` で検索対象のコミットを選べる。

## 仕組みと制約

単純名のタグ抽出と同じ構文木を走査する。引数や変数の型注釈、コンストラクターの引数プロパティ、フィールド、`new`、`this` を使い、ブロック内で同名変数が外側の変数を隠す場合も考慮する。クラスとインターフェースのメソッド、namespace の関数に修飾名を付ける。

名前付き import、別名、型専用 import、namespace import、名前のある default 宣言の import に対応する。SQLite の `ts_scopes` には Git blob ごとに修飾名、定義・参照の区別、import 元などと行番号列を保存する。検索時に指定コミットの呼び出し元のパスから相対 import を解決し、該当する定義があるかを確認する。`.js` から `.ts` への対応や拡張子省略、ディレクトリの `index.ts` も候補にする。同じ blob が別ディレクトリへ移動しても再解析せずに参照先を変えられる。

リポジトリ外のパッケージ、Mixin や動的な継承、戻り値型の省略時の推論には未対応。複数の候補ファイルがある場合の優先順位もコンパイラとは異なる。修飾名でのメソッド参照は呼び出し式を対象とするため、関数値として渡した箇所などは漏れる。型名の衝突などによる誤検出もあり得る。

解析設定を tree-sitter-v19 に更新したため、旧版からの初回利用時には索引を再構築する。`--zstd` でも追加の表は SQLite に保存し、行番号列をパックする。追加の表自体には zstd を適用しない。

## パッケージ名とパス別名の解決

```sh
committags ref ChatPromptTemplate.fromMessages
committags ref 'libs/langchain-core/src/runnables/base.ts#RunnableSequence.from'
```

相対パス以外の import・再エクスポートでは、[モジュール解決処理](../src/ts_workspace.rs) が検索対象の Git tree に存在するファイルを次の順で探す。呼び出し元の blob には元の指定を、設定の blob には必要な項目だけを `ts_manifests` に保存する。作業ツリーやインストール済みの依存は参照しない。

1. 呼び出し元のディレクトリから上にたどり、最初の `tsconfig.json` を使う。コメントと末尾カンマを許容する。相対指定の `extends` を親から適用し、子の `paths` があれば親のマッピング全体を置き換える。循環は訪問済み集合で止め、最大64設定まで読む。
2. `compilerOptions.paths` の完全一致を優先し、次に `*` の前が最も長い規則を使う。配列の順に `baseUrl` または paths を宣言した設定のディレクトリから候補を探す。シンボルが存在するかにかかわらず最初に見つかったファイルで決定する。見つからなければ `baseUrl` から直接探す。
3. 同じ tree 内の `package.json` の `name` を使う。スコープ付きの名前にも対応する。同名パッケージが複数ある場合は解決しない。`exports` のルート、サブパス、ワイルドカード、配列を扱い、条件オブジェクトは `input`、`source`、`types`、`import`、`default`、`require` の順に実在するソースを探す。公開されていないサブパスやパッケージ外への指定は追わない。`exports` がない場合はサブパスの直接指定や `source`、`types`、`typings`、`module`、`main`、index を試す。

相対 extends の対象として索引に含めるのは `tsconfig*.json`、`*.tsconfig.json`、`base.json`、tsconfig ディレクトリ直下の JSON。任意の設定名やパッケージからの設定継承、include/exclude、プロジェクト参照、ワークスペースの依存バージョン、Node.js の条件分岐の完全な再現には未対応。配布先 dist しかない指定から src への対応は推測しない。

## VS Code での実測（再エクスポート・継承対応前）

microsoft/vscode の `2b340e82846db589c2575b1aee8aa9edb49c1479` 全体を対象とした（.ts 15,872、.tsx 255 ファイル）。ローカルの共有クローンをチェックアウトせずに作成し、release ビルド、既定の設定、圧縮オプションなしで比較した。初回の `index` は各1回のため時間は目安。容量は構築直後の metadata.sqlite3 のサイズ。

| 指標 | 変更前 37251ec | 修飾名対応版 |
|---|---:|---:|
| 初回構築 | 9.71 秒 | 11.45 秒 |
| DB | 35.53 MiB | 73.38 MiB |
| 単純名 ref parse | 40.64 ms | 38.39 ms |

検索時間は各条件で1回ウォームアップ後、CLI 起動と出力を含む5回の中央値。単純名 dispose、parse、fire、URI、Emitter、DisposableStore の def と ref は変更前と出力が一致した。

| 検索対象 | 単純名 def / ref | 修飾名 def / ref | 定義ファイル指定 def / ref | ファイル指定時の def / ref 時間 |
|---|---:|---:|---:|---:|
| URI.parse | 129 / 19,912 | 3 / 14,496 | 1 / 14,369 | 8.42 / 27.01 ms |
| DisposableStore.dispose | 5,427 / 17,570 | 4 / 1,738 | 1 / 1,625 | 8.97 / 15.02 ms |
| Emitter.fire | 120 / 16,006 | 5 / 2,177 | 1 / 2,111 | 9.56 / 12.74 ms |

単位はファイルと行番号の組。定義ファイルは順に `src/vs/base/common/` 配下の uri.ts、lifecycle.ts、event.ts を指定した。URI.parse は Copilot 内のコピーとテスト用定義が除かれ、uri.ts の271行目だけが残った。

TS と TSX に対する `git grep -n -E '\bURI\.parse\('` の14,494行と、ファイル指定なしの `ref URI.parse` の共通部分は14,474行。grep のみの20行にはコメント、修飾名検索のみの22行には `URI as ResourceURI` 経由の呼び出しが含まれる。文字列検索との比較から適合率や再現率は確定できない。

同名メソッドを絞る効果は大きい一方、初回構築時間は約18%増え、DB は約2.07倍になった。次の改善候補は、繰り返し保存される import 元と修飾名の共有化。

## 再エクスポートと継承

```sh
committags def 'src/vs/base/browser/broadcast.ts#BroadcastDataChannel._register'
committags ref 'src/vs/base/common/lifecycle.ts#Disposable._register'
committags ref 'src/vs/base/common/observableInternal/reactions/autorun.ts#autorun'
```

- `export { X as Y } from './lib'`、型専用の再エクスポート、`export { default as X }`、`export *`、import した名前の再公開をたどる。`export *` は default を転送しない。明示的な転送を優先し、ワイルドカード経由で検索対象の定義が複数見つかった場合は曖昧な候補を除く。
- クラスとインターフェースの `extends` に対応する。派生クラスに同名メソッドの定義があれば親への探索を止める。`super.run()` は親から検索する。コンストラクターと `#` で始まるメソッドは継承探索から除く。
- `def` は宣言元を返す。`ref` は一度宣言元を特定してから、再公開先と派生型を逆方向にたどる。そのため継承したメソッドを派生型名で検索しても、同じ宣言を使う他の派生型からの呼び出しが含まれる。
- 関係は SQLite の `ts_edges` に blob 単位で保存する。相対パスは検索時のスナップショットで解決する。再公開ファイルのみが変更された場合でも呼び出し元の再解析は不要。循環は訪問済みの関係を使って打ち切り、宣言元の探索は最大64段とする。
- `implements`、実行時のディスパッチ、static とインスタンスの同名メソッドの区別、公開範囲の厳密な検査には対応しない。

### VS Code での追加計測

上記と同じコミットで、追加実装の直前と直後を比較した。定義ファイルを指定した `ref` の行数と、変更後の CLI 実行時間（ウォームアップ後5回の中央値）を示す。

| 対象 | 追加前 | 追加後 | 検索時間 |
|---|---:|---:|---:|
| Disposable._register | 0 | 19,214 | 104.50 ms |
| Disposable.dispose | 0 | 1,191 | 52.25 ms |
| autorun | 9 | 2,036 | 17.36 ms |
| URI.parse | 14,369 | 14,369 | 24.01 ms |

`Disposable._register` は2,921ファイルにヒットした。19,209行は Git 上で `this._register(` を含み、残り5行には `super._register(t)` などがある。`autorun` は observableInternal/index.ts と observable.ts 経由の呼び出しを含む824ファイルにヒットし、全行が `autorun(` を含んでいた。文字列の一致のみで参照先の正しさは保証できない。

初回構築は11.69秒から11.42秒（各1回）、DB は73.51 MiB から76.20 MiB（約3.7%増）。初回構築の差は小さく、高速化の判断には反復測定が必要。派生型が多い場合に備え、ワイルドカードの転送元パスは検索ごとに一度だけ展開する。

## 明示された戻り値型の利用（初期実装の記録）

```typescript
class URI {
    static file(path: string): URI { return new URI(); }
    with() {}
}

URI.file("a").with();
const uri = URI.file("b");
uri.with();
```

`committags ref URI.with` で両方の呼び出しを検索できる。関数やメソッドの戻り値型を1段だけたどる。変数やクラスフィールドへの代入、直接の相対 import とその別名、`as` による型アサーション、`satisfies` の左辺も扱う。

宣言側は `ts_edges` に `URI.file()` から `URI` への関係を保存する。呼び出し側は `ts_scopes` に `URI.file().with` と呼び出し元から見た import 元を保存する。型を検索時に結び付けるので、宣言ファイルだけを変更した場合に呼び出し元を再解析せず、変更前後で異なる型を検索できる。通常版と `--zstd` で差分更新と過去コミットの検索をテストした。

### VS Code での追加計測

上記と同じコミットで、追加実装の直前と直後を比較した。定義ファイルを指定した `ref` の行数と、変更後の CLI 実行時間（ウォームアップ後5回の中央値）を示す。

| 対象 | 追加前 | 追加後 | 検索時間 |
|---|---:|---:|---:|
| Disposable._register | 0 | 19,214 | 104.50 ms |
| Disposable.dispose | 0 | 1,191 | 52.25 ms |
| autorun | 9 | 2,036 | 17.36 ms |
| URI.parse | 14,369 | 14,369 | 24.01 ms |

`Disposable._register` は2,921ファイルにヒットした。19,209行は Git 上で `this._register(` を含み、残り5行には `super._register(t)` などがある。`autorun` は observableInternal/index.ts と observable.ts 経由の呼び出しを含む824ファイルにヒットし、全行が `autorun(` を含んでいた。文字列の一致のみで参照先の正しさは保証できない。

初回構築は11.69秒から11.42秒（各1回）、DB は73.51 MiB から76.20 MiB（約3.7%増）。初回構築の差は小さく、高速化の判断には反復測定が必要。派生型が多い場合に備え、ワイルドカードの転送元パスは検索ごとに一度だけ展開する。

## 明示された戻り値型の利用（初期実装の記録）

```typescript
class URI {
    static file(path: string): URI { return new URI(); }
    with() {}
}

URI.file("a").with();
const uri = URI.file("b");
uri.with();
```

`committags ref URI.with` で両方の呼び出しを検索できる。関数やメソッドの戻り値型を1段だけたどる。変数やクラスフィールドへの代入、直接の相対 import とその別名、`as` による型アサーション、`satisfies` の左辺も扱う。

宣言側は `ts_edges` に `URI.file()` から `URI` への関係を保存する。呼び出し側は `ts_scopes` に `URI.file().with` と呼び出し元から見た import 元を保存する。型を検索時に結び付けるので、宣言ファイルだけを変更した場合に呼び出し元を再解析せず、変更前後で異なる型を検索できる。通常版と `--zstd` で差分更新と過去コミットの検索をテストした。

戻り値型は名前付きの型や `this` を対象とする。複数段の戻り値の連鎖、ジェネリック型引数の代入、Union 型、`await` の展開、オーバーロードの選択には未対応。再公開や継承経由で関数・メソッド自体の名前や所在が変わる場合も戻り値を追跡できないことがある。

### VS Code での追加計測

同じコミットで、戻り値型対応の直前と直後の release ビルドを比較した。各定義ファイルを指定した `ref` の行数と CLI 時間（ウォームアップ後5回の中央値）を示す。

| 対象 | 追加前 | 追加後 | 追加前の時間 | 追加後の時間 |
|---|---:|---:|---:|---:|
| URI.with | 251 | 994 | 12.75 ms | 23.39 ms |
| URI.toString | 3,245 | 14,252 | 18.82 ms | 49.27 ms |
| Emitter.fire | 2,119 | 2,125 | 18.17 ms | 18.28 ms |
| DisposableStore.add | 16,513 | 16,521 | 38.17 ms | 41.54 ms |
| Disposable._register | 19,214 | 19,214 | 96.37 ms | 96.15 ms |

URI の2件は追加前の検索結果をすべて含んでいた。増分は参照候補で、全件の正解判定は行っていない。初回構築は11.26秒から12.83秒（各1回）、DB は76.13 MiB から83.38 MiB（約9.5%増）。

## LangChain.js での評価（パッケージ解決の追加前）

対象は langchain-ai/langchainjs の `07dcbf89cd191ab98871fcef04ba1f71c7fad81f`。追跡対象に .ts が2,280ファイル、.tsx が3ファイル、package.json が61ファイルある。committags は `72923a9` を `cargo build --release --locked` でビルドした。既定の Tree-sitter でリポジトリ全体を解析した。

**主な課題は、同じリポジトリにある別パッケージへの import が修飾名検索で漏れること。** 以下で調べた3種類の直接呼び出しでは、459行中335行が該当した。単純名検索にはこの制約がない。

### 構築と履歴の切り替え

ローカル共有クローンを checkout せずに毎回新規作成し、通常版と `--zstd` を交互に測定した。初回の `index` は2,327エントリー、解析した blob は2,241件。DB 容量は初回構築直後の SQLite ファイルのサイズ。初回と HEAD~1 往復は各3回の中央値。OS のファイルキャッシュはクリアしていない。

| 操作 | 通常版 | --zstd |
|---|---:|---:|
| 初回構築 | 850.20 ms | 871.44 ms |
| DB 容量 | 2.87 MiB | 2.10 MiB |
| HEAD → HEAD~1（解析対象の変更なし） | 19.58 ms | 15.22 ms |
| HEAD~1 → HEAD（キャッシュ再利用） | 14.68 ms | 13.38 ms |
| HEAD → HEAD~2（.ts 2件変更、各1回） | 93.17 ms | 93.83 ms |
| HEAD~2 → HEAD（キャッシュ再利用、各1回） | 7.25 ms | 9.53 ms |

直近の変更はリリース用のファイルだけなので、別の新規クローンで `index`、`index --rev HEAD~2`、`index` も実行した。両形式で HEAD~2 は `parsed=2 kind=delta`、HEAD に戻ると `cached=true parsed=0`。再解析対象は ReactAgent.ts と state.test.ts に限られた。

### 検索

各形式の3回目のクローンで HEAD に対して測定した。検索ごとに1回ウォームアップ後、プロセス起動と出力回収を含む5回の中央値。件数はファイルと行番号の組。単純名6種（fromMessages、fromTemplate、from、invoke、pipe、format）と修飾名7種の def/ref 計26検索で、両形式の標準出力が一致した。

| 検索語 | def 行数 | ref 行数 | 通常 def / ref（ms） | --zstd def / ref（ms） |
|---|---:|---:|---:|---:|
| fromMessages | 1 | 226 | 7.30 / 11.85 | 9.60 / 13.16 |
| invoke | 54 | 3,132 | 8.70 / 14.84 | 11.79 / 18.52 |
| ChatPromptTemplate.fromMessages | 1 | 53 | 8.96 / 26.92 | 11.82 / 27.22 |
| PromptTemplate.fromTemplate | 4 | 53 | 11.92 / 18.57 | 10.88 / 19.82 |
| RunnableSequence.from | 1 | 20 | 9.86 / 12.62 | 11.21 / 12.47 |
| BaseChatModel.invoke | 1 | 36 | 9.88 / 22.96 | 10.41 / 22.55 |
| ChatOpenAI.invoke | 1 | 81 | 10.70 / 13.85 | 10.03 / 13.57 |
| Runnable.pipe | 1 | 42 | 9.14 / 132.71 | 11.44 / 147.78 |
| PromptTemplate.format | 1 | 19 | 7.95 / 17.20 | 4.97 / 17.89 |

`ChatOpenAI.invoke` は継承元の libs/providers/langchain-openai/src/chat_models/base.ts の841行目を返した。`PromptTemplate.fromTemplate` の4行は同じファイル内のオーバーロード宣言3件と実装1件。`Runnable.pipe` の ref は他の検索より時間がかかっており、関係の探索コストを調べる余地がある。

### パッケージ経由の参照漏れを切り分ける

別の Tree-sitter 走査で、追跡対象の全 TS/TSX ファイルから `call_expression` の関数部分が `member_expression` で、オブジェクトとメソッドが下表の表記に一致する行を抽出した。コメントと文字列を除き、同一ファイルの同一行は1件とした。これを `ref` の出力と突き合わせ、名前付き import のモジュール名で漏れを分類した。別名、変数、派生型を含むすべての呼び出しの再現率ではない。

| 直接呼び出し | 構文木の行数 | 現行 ref との共通行 | パッケージ経由の漏れ | 相対パスに置換後の共通行 |
|---|---:|---:|---:|---:|
| ChatPromptTemplate.fromMessages | 224 | 51 | 173 | 224 |
| PromptTemplate.fromTemplate | 161 | 53 | 108 | 161 |
| RunnableSequence.from | 74 | 20 | 54 | 74 |
| 合計 | 459 | 124 | 335 | 459 |

`ChatPromptTemplate.fromMessages` の ref 53行には、直接表記の51行に加えて chat.ts の1179行目の `this.fromMessages` と structured.ts の114行目の `StructuredPrompt.fromMessages` が含まれる。

例えば environment_tests/test-exports-tsc/main.ts の2行目で `@langchain/core/prompts` から import した `ChatPromptTemplate` を9行目で使うケースが漏れる。[抽出器](../src/syntax/typescript.rs) は相対パス以外の import 元を修飾名索引から除外している。

原因を確かめるため、一時クローン内でのみ、該当する180ファイルの import 元を libs/langchain-core/package.json の `exports` にある `input` を参考に次の相対パスへ置換した。行数を変えずに `git write-tree` で比較用 tree を作り、通常版の `--rev` で同じ検索を行った。

| 元のモジュール名 | 各呼び出し元からの相対パスの行き先 |
|---|---|
| @langchain/core/prompts | libs/langchain-core/src/prompts/index.js |
| @langchain/core/runnables | libs/langchain-core/src/runnables/index.js |

既存の .js → .ts 解決と再エクスポート処理で、漏れていた335行もすべて取得できた。比較用 tree の変更は実装に含めていない。改善候補はリポジトリ内の package.json の `name` と `exports` をコミットごとに照合し、ソースへの対応が明示されたパッケージを解決すること。この例の `input` はパッケージ固有の設定として扱い、配布先の dist から一律に src を推測しない。

## パッケージと paths の対応後の再評価

LangChain.js の同じ HEAD を変更せず、対応前と同じ方法で再計測した。通常版と `--zstd` の26検索は標準出力が一致した。直接呼び出し459行との共通部分は124行から459行になり、前回漏れた335行をすべて取得できた。これは選んだ3種類の表記に限った検証で、全シンボルの再現率や適合率は未測定。

| 検索語 | ref 行数 前 → 後 | 変更後の通常版 / --zstd（ms） |
|---|---:|---:|
| ChatPromptTemplate.fromMessages | 53 → 226 | 23.83 / 21.23 |
| PromptTemplate.fromTemplate | 53 → 161 | 19.93 / 20.18 |
| RunnableSequence.from | 20 → 74 | 20.14 / 18.89 |
| BaseChatModel.invoke | 36 → 334 | 34.67 / 31.12 |
| ChatOpenAI.invoke | 81 → 130 | 20.40 / 19.62 |
| Runnable.pipe | 42 → 223 | 102.03 / 104.34 |
| PromptTemplate.format | 19 → 42 | 19.21 / 20.63 |

| 指標 | 通常版 前 → 後 | --zstd 前 → 後 |
|---|---:|---:|
| 初回構築 | 850.20 → 911.21 ms | 871.44 → 870.94 ms |
| DB 容量 | 2.87 → 3.77 MiB | 2.10 → 2.98 MiB |

相対パス以外の import 元と設定情報を保存するため、DB は通常版で約31%、圧縮版で約42%増えた。初回構築は2,442エントリー、解析した blob は2,326件。HEAD~1 に切り替えると package.json の変更が対象となり、再解析は1件。HEAD に戻ると両形式で再解析は0件だった。

VS Code の同じ HEAD でも通常版を再測定した。初回構築は11.40秒、DB は85.54 MiB。定義ファイルを指定した `Disposable._register` は19,214行、`autorun` は2,036行、`URI.parse` は14,369行。設定情報の読み込みはパッケージ名による解決が必要になるまで遅らせたが、大規模な tree で設定とファイル一覧を読むコストは残る。例えば `URI.parse` の ref は76.13 ms だった。

## メソッドチェーンと型引数（T1〜T4、v19）

- 検索するメソッドの受け手を決めるために、呼び出し、添字、`await` などを合計8段まで追跡する。`this` を返す場合は呼び出し元の型を引き継ぐ。
- `await` は Promise と PromiseLike の型引数を使う。配列の添字や `at`、Map の `get`、Set の反復なども要素型を使う。
- `Box<Job>.get()` の宣言が `get(): T` なら、T に Job を代入する。関数とメソッドの明示的な型引数にも対応する。型引数の分割と置換処理は Java と共有する。
- クラスやインターフェースの `extends` に沿って型引数を置き換える。親子での引数順の変更、再公開、呼び出し元と宣言元で異なる同名型を扱う。

既存の `ts_scopes` に戻り値、親の型引数、呼び出しの各操作を内部行として保存する。検索時に末尾のメンバー名で候補を絞り、対象コミットの宣言と import を照合する。宣言だけの変更では呼び出し元の再解析は不要。v19 への移行時には索引の再構築が必要。

戻り値の型注釈がない関数、実引数からの型引数の推論、Union 型、オーバーロードの選択には未対応。複数の戻り値候補があると誤検出し得る。

## VS Code と LangChain.js での比較（T5）

`209630e` と変更後を release ビルドで比較した。VS Code は `2b340e82846d`、LangChain.js は `07dcbf89cd19`。各条件で新規ローカルクローンを使い、初回 index の CLI 時間と直後の SQLite 本体サイズを1回測定した。

| 対象 | 初回 秒（前 → 後） | MiB（前 → 後） |
|---|---:|---:|
| VS Code | 11.63 → 12.96 | 85.63 → 90.07 |
| VS Code --zstd | 11.29 → 12.71 | 64.17 → 68.71 |
| LangChain.js | 0.92 → 0.98 | 3.78 → 4.06 |
| LangChain.js --zstd | 0.90 → 1.06 | 3.04 → 3.25 |

変更後に HEAD~1 を索引化すると VS Code では3件、LangChain.js では1件を解析し、HEAD に戻すと両方とも0件だった。以下は通常版での CLI 起動と出力取得を含む測定。各検索を1回ウォームアップして3回の中央値を取った。URI は `src/vs/base/common/uri.ts#` を付けた。

| ref | 候補行数（前 → 後） | ms（前 → 後） |
|---|---:|---:|
| ChatPromptTemplate.fromMessages | 226 → 226 | 22.76 → 19.39 |
| PromptTemplate.fromTemplate | 161 → 161 | 18.14 → 19.48 |
| RunnableSequence.from | 74 → 74 | 20.98 → 18.41 |
| BaseChatModel.invoke | 334 → 362 | 35.83 → 51.83 |
| ChatOpenAI.invoke | 130 → 130 | 23.01 → 43.73 |
| Runnable.pipe | 223 → 265 | 114.21 → 102.16 |
| PromptTemplate.format | 42 → 42 | 19.3 → 21.76 |
| AIMessage.toDict | 1 → 1 | 42.67 → 30.7 |
| Runnable.invoke | 157 → 533 | 30.57 → 37.44 |
| URI.with | 994 → 1047 | 47.3 → 49.15 |
| URI.toString | 14252 → 15247 | 70.49 → 101.11 |
| URI.parse | 14369 → 14369 | 69.58 → 57.85 |
| Emitter.fire | 2198 → 2228 | 40.84 → 93.51 |
| DisposableStore.add | 17185 → 17191 | 63.89 → 104.74 |
| CancellationTokenSource.dispose | 513 → 525 | 39.88 → 83.97 |

15語の def と ref で既存の候補行の欠落はなく、変更後の通常版と --zstd の出力も一致した。VS Code の `src/vs/base/test/common/glob.test.ts` 1166行目の `URI.file(...).with(...).toString()` と LangChain.js の `examples/src/langchain-classic/models/chat/integration_googlevertexai-multimodal.ts` 27行目の `prompt.pipe(model).invoke(...)` が新たにヒットした。全候補の正誤は未判定。候補数がほぼ変わらない Emitter.fire などでも検索時間が約2倍になっており、検索時に照合するチェーンの絞り込みが今後の課題となる。

## v48 の共通化

[JS・TS の定数とフィールド、JS・TS・Python の Union 型の対応範囲と回帰テスト](cross-language-v48.md)を参照。
