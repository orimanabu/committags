# Python の修飾名検索と実測

既定の Tree-sitter パーサーで `.py` と `.pyi` を解析する。リポジトリの Python コードは実行せず、仮想環境や Python インタープリターも不要。

## 検索の仕組み

- 単純名の定義にはクラス、関数、メソッド、単純な代入先と `self` の属性を含む。参照は識別子から抽出する。コメント、文字列の本文、import 文、キーワード引数のラベルは含めない。
- 修飾名の参照は呼び出しを対象とする。`self`、`cls`、`super()`、型注釈、クラスのインスタンス生成、変数や `self` の属性への代入を手掛かりにする。型が不明な値で上書きされた変数は、元の型との関連付けを解除する。
- `import`、`from ... import`、別名、相対 import、パッケージの `__init__.py` を扱う。例えば vLLM の `from vllm import LLM` は、`vllm/__init__.py` の `TYPE_CHECKING` 内の宣言から `vllm/entrypoints/llm.py` に到達できる。条件分岐の実行可否は判定しない。
- 継承関係と再公開は TypeScript と同じ検索処理を使う。派生クラスで同名メソッドを定義した場合はそのクラスで探索を止める。`super()` は判別できた最初の基底クラスを使う。
- SQLite の既存の `ts_scopes` と `ts_edges` に blob ごとの情報を保存する。相対 import は検索対象のコミットのファイル配置から解決する。通常版と `--zstd` で、ファイル移動時の再解析が0件になること、GC 後の過去コミットでも参照先が正しいことをテストした。解析設定を tree-sitter-v20 に更新したため、旧版の索引は初回利用時に再構築される。

## Django と vLLM での実測（Phase A 前）

`cargo build --release --locked` でビルドし、各リポジトリのローカル共有クローンをチェックアウトせずに使用した。既定設定で全言語を含む HEAD 全体に対して `committags index` を1回実行し、直後の metadata.sqlite3 を計測した。初回構築時間は目安。

| リポジトリ | HEAD | .py 数 | 初回構築 | DB 容量 |
|---|---|---:|---:|---:|
| Django | `f4fa8276dde1587cdc79d5eb6c97ab3122f680b7` | 2,943 | 1.14 秒 | 12.53 MiB |
| vLLM | `efadc5a9cee77f6f3017d7770e8973b3566bdfad` | 7,828 | 7.07 秒 | 74.14 MiB |

各検索は1回ウォームアップ後、CLI 起動と出力を含む5回の中央値を示す。件数はファイルと行番号の組。

| リポジトリ | 検索語 | def 行数 | ref 行数 | def 時間 | ref 時間 |
|---|---|---:|---:|---:|---:|
| Django | save | 32 | 1,060 | 9.33 ms | 10.69 ms |
| Django | Model.save | 1 | 312 | 10.90 ms | 88.52 ms |
| Django | django/db/models/query.py#QuerySet.filter | 1 | 3 | 10.54 ms | 10.16 ms |
| vLLM | generate | 85 | 1,252 | 7.17 ms | 6.82 ms |
| vLLM | LLM.generate | 1 | 297 | 8.89 ms | 11.86 ms |

`Model.save` は django/db/models/base.py の847行目、`LLM.generate` は vllm/entrypoints/llm.py の465行目を特定した。それぞれの参照候補は全行が Git 上の `.save(` または `.generate(` の文字列検索にも含まれた。文字列の一致は呼び出し先の正しさを保証しない。

## Phase A での型注釈と変数束縛の改善

- `Optional[T]`、`T | None`、`None | T`、`Union[T, None]` は `None` を除いた型を使う。[v48](cross-language-v48.md) では `A | B` と `Union[A, B]` を複数の参照候補として扱う。型注釈内の `"T"`、`"module.T"`、`Optional["T"]` も検索時の型の絞り込みに使う。任意の文字列を参照として索引に加える処理は行わない。
- クラス属性、`__init__`、その他のメソッドの順に解析する。コンストラクターより前に記述されたメソッドでも `self.field` の型を利用できる。他のメソッド内での属性の再代入はそのメソッド内に限定する。
- `for` と `with ... as` は同名変数の古い型を上書きし、終了後も束縛を残す。リスト・タプル・集合のリテラルは要素型がすべて一致した場合にループ変数に型を伝える。要素型が不明なイテラブル、分割代入先、コンテキストマネージャーの戻り値は型不明とする。ループが一度も実行されない経路は区別しない。
- `except E as e` はハンドラー内で `e` を例外型 `E` として扱い、終了時に束縛を無効にする。内包表記とジェネレーター式のループ変数は式の外側に影響しない。

### 同一コミットでの再計測

上記の2リポジトリを同じ方法で前後とも再計測した。初回構築は各1回であり、小さな差から速度の改善・悪化は判断できない。

| リポジトリ | 初回構築 前 → 後 | DB 前 → 後 |
|---|---:|---:|
| Django | 1.24 → 1.18 秒 | 12.55 → 12.57 MiB |
| vLLM | 6.59 → 6.77 秒 | 74.14 → 74.83 MiB |

| 修飾名 | 変更前の ref 行数 | 変更後の ref 行数 |
|---|---:|---:|
| Model.save | 312 | 317 |
| PyNcclCommunicator.broadcast | 3 | 10 |
| MPLinearKernel.apply_weights | 1 | 4 |
| StatLoggerManager.record_sleep_state | 3 | 3 |
| LLM.generate | 297 | 297 |

Django では tests/model_fields/test_integerfield.py のクラス属性 `model = IntegerModel` と `instance = self.model(...)` を経由する呼び出しが増えた。vLLM では `self.model_update_group: PyNcclCommunicator | None` などの型注釈を利用できるようになった。表の5件について変更前の参照行はすべて残った。全候補の正解判定は行っていない。

## 要素型と戻り値の追跡（v20）

```python
async def submit(queue: list[Job], jobs: dict[str, Job]):
    for job in queue:
        job.run()
    jobs["next"].run()
    current = await fetch_job()
    current.run()
```

`fetch_job` が `async def fetch_job() -> Job` と宣言されていれば、`committags ref Job.run` で上記3行の呼び出しを探せる。

- `list[T]`、`Sequence[T]`、`tuple[T, ...]` は添字と反復、`Iterable[T]`、`Iterator[T]`、`set[T]` は反復に対応する。`dict[K, V]` と `Mapping[K, V]` は添字と `.values()` の反復に V を使う。辞書自体を反復したキーには V を適用しない。関数から返されたコンテナでも要素型を使う。
- 呼び出し、添字、反復、`await` を合計8段までたどる。同期メソッドの単純な `Self` は呼び出し側の型引数を保つ。型注釈がないメソッドは、最後が `return self` で他に return や yield がない場合だけ同じ型を使う。
- `async def` と `Awaitable[T]` は `await` したときに T を使う。TypeScript と同じ `ts_scopes` の内部行に戻り値、親の型引数、呼び出し順を保存し、検索対象のコミットで照合する。通常版と `--zstd` で、宣言ファイルだけを変更したときの再解析が1件となり、過去コミットの検索結果も維持されることを確認した。
- `Generic[T]` と `class Pair[A, B]` の単純な型引数を置換し、継承による引数順の変更にも対応する。ネストした標準コンテナや実引数からの型推論は対象外。関数自体の再公開や継承によって呼び出し元の名前やパスが宣言と異なる場合も漏れ得る。

### Phase B 前後の比較（v20 以前の測定）

上記と同じコミットで再計測した。初回構築は各1回のため速度差は参考値。

| リポジトリ | 初回構築 前 → 後 | DB 前 → 後 | 容量増加 |
|---|---:|---:|---:|
| Django | 1.21 → 1.21 秒 | 12.59 → 12.81 MiB | 1.8% |
| vLLM | 6.81 → 6.24 秒 | 74.95 → 78.63 MiB | 4.9% |

| 修飾名 | ref 行数 前 → 後 | ref 時間 前 → 後 |
|---|---:|---:|
| Model.save | 317 → 317 | 100.98 → 76.75 ms |
| LLM.generate | 297 → 318 | 14.73 → 13.54 ms |
| MPLinearKernel.apply_weights | 4 → 13 | 14.01 → 17.04 ms |
| Request.is_finished | 20 → 33 | 12.65 → 15.24 ms |
| Request.append_output_token_ids | 36 → 49 | 15.43 → 14.92 ms |

各検索の変更前の行はすべて残った。増加分は静的に推定した参照候補で、適合率や再現率を測ったものではない。

## 制約

- 絶対 import の起点はリポジトリルートとする。任意の `sys.path` や `src` レイアウト、外部パッケージ、動的 import、`__all__` は解決しない。モジュール直下で import した名前は再公開の候補になる。
- 大文字で始まる呼び出し先をコンストラクター候補として扱う。8段を超える連鎖、多重継承の厳密な探索順序、複雑な型注釈、実行時の属性追加や代入の分岐は解決できない。
- Django の `Model.objects.filter(...)` のようにマネージャーが介在する呼び出しは `QuerySet.filter` で漏れる。`ref filter` で広く探せる。派生型が多い `Model.save` の検索時間も改善の余地がある。
