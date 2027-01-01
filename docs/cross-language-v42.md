# G4〜G6 の実装と評価（Tree-sitter v42）

[共通化候補](cross-language-reuse-v40.md)の続き。新しい型操作を保存するため解析設定を v41 から v42 に更新した。旧設定の解析結果は再利用しない。

## G4・G5 の対象

- TS・JS は配列の find / findLast の戻り値と、find / findLast / forEach のコールバックの第1引数を要素型として扱う。Promise.then は成功側の第1引数だけを解決する。TS の明示型を優先し、JS は Job[]、Array.<Job>、Promise<Job> などの単純な JSDoc 型を利用できる。未知の配列、添字引数、失敗側の引数には適用しない。
- Python の Mapping.get はキーのみ、または第2引数が None の場合に値型を引き継ぐ。別の既定値や引数展開は推測しない。typing / typing_extensions からの cast は別名 import を含めて注釈を読む。Future.result は対象外。
- いずれも値の存在や実行時の安全性は保証しない。v40 の合成例で Job.run の参照行は TS 6/9 → 9/9、Python 4/7 → 6/7。

## 実プロジェクトでの確認

ローカルの各 HEAD を checkout せず複製し、release 版で通常・zstd の初回 index 後に cache stats の bytes を比較した。時間は各1回の通常版で負荷の影響を含む。比較元は d73497e。G6 は検索時だけの変更。

| 対象 | 通常 bytes v41 → v42 | zstd bytes v41 → v42 | 通常 秒 v41 → v42 |
|---|---:|---:|---:|
| vscode 2b340e82846 | 75968512 → 75890688 | 53383168 → 53354496 | 11.09 → 15.07 |
| langchainjs 07dcbf89c | 3837952 → 3854336 | 3031040 → 3002368 | 0.86 → 0.86 |
| three.js a4b7d83da1 | 4894720 → 4919296 | 3682304 → 3715072 | 2.32 → 2.07 |
| django f4fa8276dd | 13598720 → 13606912 | 9940992 → 9936896 | 0.95 → 0.94 |
| vllm efadc5a9ce | 83042304 → 83001344 | 53645312 → 53723136 | 7.26 → 6.49 |

次の18件の ref を比較。VS Code で URI.toString が2行、Disposable.dispose が5行、DisposableStore.dispose が1行増え、追加行は find または forEach 内だった。ほかの検索は行集合に変化なし。参照の正解率を測ったものではない。

```text
vscode src/vs/base/common/uri.ts#URI.with src/vs/base/common/uri.ts#URI.toString src/vs/base/common/lifecycle.ts#Disposable.dispose src/vs/base/common/lifecycle.ts#DisposableStore.dispose src/vs/base/common/event.ts#Emitter.fire
langchainjs Runnable.pipe Runnable.invoke RunnableSequence.from
three.js Vector3.copy Vector3.add Object3D.add Vector3.clone
django django/db/models/base.py#Model.save django/db/models/query.py#QuerySet.filter django/db/models/query.py#QuerySet.get
vllm vllm/entrypoints/llm.py#LLM.generate LLMEngine.step SamplingParams.clone
```

## G6 の判断

rust-lang/rust と Firecracker の計測では crate ルート・モジュール・呼び出し列を合わせると72件中重複なし。個々の操作も75件中重複1件で、Rust のキャッシュ追加は見送った。

上の18検索でもファイルと呼び出し列の組は重複しなかった。一方、最終的な型の照合は4,952回中3,361回が重複。Go の成否の再利用処理を共有し、TS・JS・Python は宣言ファイルと import 元を含む型 ID をキーとした。検索終了時に破棄し、別のリビジョンや検索対象に持ち越さない。呼び出し行は個別に復元する。

同じ v42 DB でキャッシュ有無を交互に実行し、通常版の出力とキャッシュあり zstd 版の出力は全件一致。CLI 起動を含む各検索の中央値の合計は5回ずつで 603.06 → 609.12 ms、11回ずつで 598.10 → 586.39 ms。照合回数は約68%減るが、検索時間の安定した短縮は確認できなかった。
