# Go・Java の変更を他言語に応用する候補（v40）

対象は Go の dbf74cc〜ba5d04b、Java の 06702b3〜4f91d9c と v40 の各言語の実装。試作は一時コピーで行い、本体には未導入。

## 共通化の境界

既に [type_resolution.rs](../src/type_resolution.rs) が型引数の分割、置換、ファイル内の戻り値と未解決の呼び出し列を扱う。[deferred.rs](../src/deferred.rs) は Go と Rust の未解決の呼び出しを保存し、[scoped_search/chains.rs](../src/scoped_search/chains.rs) は TS・JS・Python の検索を共有している。既存の境界を生かして次の順で拡張する。

| 優先 | 共通にできる部分 | 言語側に残す部分 |
|---|---|---|
| 高 | 型引数を一つ取り出す処理。引数位置、個数、未知型、入れ子の処理をテストする | 標準型の識別、操作と位置の対応、型の出所。Go の map は値が第2引数、Python の内部表現 %Mapping は値だけを保存する |
| 高 | 添字や要素取得を呼び出し列に残し、型が分かった時点で同じ規則を適用する設計 | AST、名前の解決、スコープ、独自の添字演算、スライス、失敗時の扱い |
| 中 | コールバックの引数位置から対象型を求める手順とテストパターン | Java の SAM 解決、TS の配列・Promise、JS の JSDoc、変数のシャドーイング |
| 要計測 | Go の検索内で同じ呼び出し列の成否を再利用する方式 | Rust は crate のルート・モジュール、TS は呼び出し元ファイル・再エクスポートを区別する |

[Go の project](../src/syntax/go.rs) と [Go の検索](../src/go_search.rs) が抽出時と検索時の両方で型引数を選ぶ先例。Java の library_result も両方で使う。まず Go と Rust で引数選択だけを共有し、既存の各言語の保存形式は維持する。Java の配列や TS の Iterator のような型の組み立て、未知型の扱いが違う箇所まで一括で置き換えない。Rust の新しい操作を保存する場合は解析設定を更新する。

## v40 の小規模な確認

各言語で Job.run に相当する定義を一つ置き、別々の行で呼び出した。Git に保存した合成例の修飾名 ref を比較した。実プロジェクト全体の検出率ではない。

| 検索 | 検出 | 取りこぼした例 |
|---|---|---|
| Rust Job::run | 1/9 | 括弧、借用、Vec とスライスの添字、Option.unwrap、Result.expect、関数から返る Option、Result の ? |
| TS app.ts#Job.run | 6/9 | xs.find(... )?.run()、xs.forEach(j => j.run())、pending.then(j => j.run()) |
| Python mod.py#Job.run | 4/7 | dict.get の結果、Future.result()、typing.cast |

TS は添字、Map.get、await、as、括弧に対応済み。Python は括弧と list・dict の添字に対応済み。両言語とも戻り値経由を別途検証する必要がある。

### Rust の試作と反例

[ローカル推論](../src/syntax/rust_scopes.rs) で括弧・借用の内側をたどり、添字と標準型の取り出し操作で第1型引数を選ぶよう変更した。スライスには Go の !seq の処理を再利用できた。rustc でコンパイルした次の例は通常・zstd とも9/9になった。

```rust
struct Job;
impl Job { fn run(&self) {} }
fn test(j: Job, xs: Vec<Job>, opt: Option<Job>, res: Result<Job, ()>, ys: &[Job]) {
    j.run();
    (j).run();
    (&j).run();
    xs[0].run();
    ys[0].run();
    opt.unwrap().run();
    res.expect("job").run();
    load().unwrap().run();
}
fn load() -> Option<Job> { None }
fn fallible(r: Result<Job, ()>) -> Result<(), ()> {
    r?.run();
    Ok(())
}
```

独自の Option<T> に unwrap(self) -> Other を宣言した反例では、短い型名を優先した試作は正しい Other::run を失い、Job::run を誤検出した。既知の宣言を優先し、同名の型・別名 import・再エクスポートが競合する場合は推論を保留する。独自の Index、範囲によるスライス、型引数が不明な場合も一律に要素型に落とさない。

[別ファイルの検索](../src/modules/chains.rs)では宣言側のモジュールに型を結び付けた後に取り出し操作を適用する。関数の戻り値だけを変更し、呼び出し側が不変の履歴・旧コミット・GC で検証する。async fn は現在戻り値の登録を抑えている。await は通常の関数呼び出しと区別する設計が必要。

## 実リポジトリでの出現規模

各 HEAD の対象拡張子を git grep で読み、同じ行の構文を正規表現で数えた。行頭の // と # は除外した。複数行の式や引数の入れ子を取りこぼし、コメントや別の型の同名メソッドを含み得る。件数は追加検出の予測値ではない。

| Rust 対象 | unwrap() / expect(...).method() | ?.method() | [単語].method() |
|---|---:|---:|---:|
| rust 17da3585867 compiler・library | 624 | 283 | 917 |
| firecracker 102366d22 src | 460 | 13 | 299 |

| TS 対象 | find 後の呼び出し | forEach(x => x.method()) | then(x => x.method()) |
|---|---:|---:|---:|
| vscode 2b340e82846 src | 239 | 270 | 97 |
| langchainjs 07dcbf89c libs | 35 | 0 | 7 |

| Python 対象 | get 後の呼び出し | result() 後の呼び出し | cast 後の呼び出し |
|---|---:|---:|---:|
| django f4fa8276dd django | 9 | 0 | 0 |
| vllm efadc5a9ce vllm | 81 | 0 | 29 |

## 推奨する順序

1. Rust の括弧・借用、配列・スライスの添字と Go の要素型選択を小さく共通化する。続いて Vec、Option、Result の短い型名の識別と別ファイル解決を扱う。
2. TS の %Array に find・findLast を追加する。forEach と Promise.then は既存の %element・%await を引数に結び付ける。Java の引数位置の考え方を使い、明示型や入れ子の関数のスコープを優先する。JS は型根拠がある場合だけ適用する。
3. Python は型が明示された Mapping.get と typing.cast に絞る。既定値が別型の get、独自の cast と ORM の get に注意。Future.result は今回の範囲では後回しにする。
4. Go の検索キャッシュは Rust のモジュール別の重複率を測ってから判断する。Java の階層一括検索も継承の大きさと検索時間を確認してから検討する。Java のリテラルによるオーバーロード除外は、同名メソッドの扱いが異なる Go・Rust に移植しない。
