# TypeScript の修飾名検索と VS Code での評価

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

`tsconfig.json` のパス設定、外部パッケージ、Mixin や動的な継承、戻り値型の省略時の推論には未対応。複数の候補ファイルがある場合の優先順位もコンパイラとは異なる。修飾名でのメソッド参照は呼び出し式を対象とするため、関数値として渡した箇所などは漏れる。型名の衝突などによる誤検出もあり得る。

解析設定を tree-sitter-v9 に更新したため、旧版からの初回利用時には索引を再構築する。`--zstd` でも追加の表は SQLite に保存し、行番号列をパックする。追加の表自体には zstd を適用しない。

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

## 明示された戻り値型の利用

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
