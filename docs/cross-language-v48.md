# JavaScript の型推論の共有（Tree-sitter v48）

[JavaScript の評価](javascript-scopes.md)から JS5・JS8・JS10 を展開した。blob の解析設定を v48 に更新したので旧設定からの初回利用時に再解析する。DB スキーマと CLI は変更していない。

## 共通化した処理

- JS と TS は [bindings.rs](../src/syntax/typescript/bindings.rs) でモジュール直下の const とクラスのコンストラクタ直下の `this.field = new Type()` を先に調べる。後から宣言した定数はメソッド本体でのみ補う。引数・分割代入・ブロックの束縛を優先し、競合する代入を推定に使わない。静的フィールドとインスタンスフィールドの型は別に保持する。
- オブジェクトリテラルのメソッドは外側のクラスと this が異なる。単純な getter が `const that = this` を介して `return that.uri` のように返す場合はその型を引き継ぐ。VS Code の extHostNotebookDocument.ts:218 で確認した。
- TS でもクラス宣言と分けて書いた `export default ClassName` を既定 import から参照できる。
- JS の JSDoc、TS の Union 型、Python の `A | B` と `typing.Union[A, B]` は [type_resolution.rs](../src/type_resolution.rs) で候補を重複排除し、同じ [検索処理](../src/scoped_search/chains.rs) で定義ファイルを区別して展開する。上限は8要素。上限超過時に先頭だけを採用しない。null や None を除いて1型なら通常の型を使う。Python の `A | list[B]` のようにコンテナの種類が異なる場合は推定しない。
- JS7 の検索最適化は以前から3言語で共有している。JS9 の未 import 型名に対する src/ 優先規則は JS に限定した。TS のモジュール解決や Python のパッケージ境界を迂回しない。

## 実コードでの比較

v47（4c48054）と v48 の release 版で、[v42 の18検索](cross-language-v42.md)と同じリビジョンと検索語を使用。初回 index 後の通常版 cache stats と ref の行集合を比較した。

| 対象 | 検索数 | 追加候補 | 消失 | bytes v47 → v48 |
|---|---:|---:|---:|---:|
| VS Code 2b340e82846 | 5 | 792 | 0 | 75,952,128 → 77,541,376 |
| LangChain.js 07dcbf89c | 3 | 3 | 0 | 3,829,760 → 3,850,240 |
| three.js a4b7d83da1 | 4 | 0 | 0 | 5,070,848 → 5,054,464 |
| Django f4fa8276dd | 3 | 0 | 0 | 13,639,680 → 13,692,928 |
| vLLM efadc5a9ce | 3 | 3 | 0 | 83,214,336 → 83,214,336 |

合計798件は検索語別の追加行数。URI.toString が664件、Disposable.dispose が66件を占める。VS Code の容量増は約2.1%。ページ割り当てに伴う小さな変動も含む。

VS Code の初回 index は、別の空キャッシュでもう一度 v48、v47 の順に計測したところ、v47 が17.59秒、v48 が21.65秒だった。v48 の計測開始時はテスト実行と重なったため、この差を実装による遅延とは断定できない。

**既知の制約**　分岐条件を使った型の絞り込みは行わない。vLLM の SamplingParams.clone は6行から9行になったが、input_processor.py:555 は isinstance(params, SamplingParams) の else 側であり、追加行のうち少なくとも1件は誤検出。候補の増加をそのまま正解数の増加とはみなせない。

回帰テストは通常・zstd の両方で実行する。`cargo test union_receivers` で同名型の import 元、引数・配列・戻り値、上限、分岐の既知の制約を確認する。`cargo test shared_union_return` は戻り値だけを変更し、旧リビジョンへの再訪と GC 後の検索を3言語で確認する。
