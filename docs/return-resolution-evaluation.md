# 戻り値と型引数の追跡による影響

v19（`e181b7d`）と v20（`6573c44`）の通常 SQLite 版を比較した。Rust の参照型に対する回帰を修正した v21 も Rust で再測定した。バージョンは Tree-sitter の索引キーを指す。

## 初回構築

同じ環境で `cargo build --release --locked --offline` を実行し、各条件で別の `git clone --shared --no-checkout` を使用した。HEAD での `committags index` の CLI 経過時間と、直後の metadata.sqlite3 のサイズを示す。各1回で、OS のキャッシュはクリアしていない。Rust と Django は v19、Kubernetes と vLLM は v20 を先に実行した。数％の速度差は参考値。並行してソースを読んだ時間帯もある。

| リポジトリ | HEAD | 解析 blob 数 | 秒 v19 → v20 | MiB v19 → v20 |
|---|---|---:|---:|---:|
| rust-lang/rust | 17da35858678 | 40,608 | 7.68 → 7.82 | 43.58 → 43.68 |
| kubernetes/kubernetes | bc998a1c03da | 18,050 | 6.70 → 7.08 | 39.36 → 39.50 |
| django/django | f4fa8276dde1 | 2,416 | 1.20 → 1.18 | 12.80 → 12.90 |
| vllm-project/vllm | efadc5a9cee7 | 7,962 | 7.05 → 6.59 | 78.66 → 78.47 |

全対象で容量の増減は1%未満。Rust v21 は7.50秒、43.66 MiB。圧縮版の性能は今回未測定。

## 修飾名の検索

同じ検索を各版で1回ウォームアップし、実行順を交互に入れ替えて5回ずつ実行した。CLI 起動・標準出力取得を含む検索語ごとの中央値を取り、さらに対象語間の中央値を示す。両版で定義が見つからなかった5語を除外した。行は検索語・パス・行番号の組で比較した。28語の定義はすべて一致した。

| 対象 | 語数 | def ms v19 → v20 | ref ms v19 → v20 | ref 合計 v19 → v20 | 追加 / 消失 |
|---|---:|---:|---:|---:|---:|
| Rust | 8 | 11.17 → 10.72 | 13.22 → 12.71 | 5,921 → 6,062 | 144 / 3 |
| Kubernetes | 7 | 15.01 → 12.93 | 14.68 → 14.57 | 71 → 80 | 9 / 0 |
| Django | 6 | 11.30 → 10.95 | 13.16 → 16.20 | 345 → 345 | 0 / 0 |
| vLLM | 7 | 11.47 → 11.74 | 14.11 → 15.86 | 579 → 593 | 14 / 0 |

Python の ref は両リポジトリで中央値が上昇した。Django の QuerySet.get は10.84 → 19.89 ms で候補は2行のまま。検索時に照合するチェーン数と時間を別々に測る余地がある。

- Rust で検索した語は `Vec::new`、`String::new`、`Symbol::intern`、`Ident::from_str`、`Parser::parse_crate_mod`、`String::push_str`、`String::as_str`、`Option::unwrap`。
- Kubernetes で検索した語は `kubelet.Kubelet.Run`、`kubelet.Bootstrap.Run`、`k8s.io/api/core/v1.Pod.DeepCopyInto`、`rest.Request.Do`、`rest.Request.Namespace`、`rest.Request.Resource`、`sets.String.Insert`。
- Django で検索した語は `Model.save`、`QuerySet.filter`、`QuerySet.get`、`QuerySet.count`、`QuerySet.exists`、`HttpResponse.set_cookie`。
- vLLM で検索した語は `LLM.generate`、`MPLinearKernel.apply_weights`、`Request.is_finished`、`Request.append_output_token_ids`、`PyNcclCommunicator.broadcast`、`Scheduler.schedule`、`EngineCore.add_request`。
- 除外した語は `TestCase.assertEqual`、`strings.Builder.String`、`bytes.Buffer.String`、`Vec::push`、`Result::unwrap`。

### 消失した参照と修正

Rust の String::as_str は25 → 36行。14行が増える一方、次の3行が消失した。v20 で impl の所有型をパスとして直接処理したため、参照を外す処理が抜けていた。

- `library/alloc/src/string.rs` 2801行目
- `src/tools/rust-analyzer/lib/text-size/src/traits.rs` 26行目
- `src/tools/rust-analyzer/lib/smol_str/src/lib.rs` 286行目

v21 では型を解決した後に型引数を除去する。`rust_reference_impl_preserves_self_receiver` で修正前の失敗と修正後の成功を確認した。String::as_str は39行に回復し、Rust の8語で v19 の候補消失は0行。キャッシュに古い結果が残らないよう索引キーを更新した。

## ソースから抽出した構文別の検出率

次の実例を選び、索引とは独立にソースから期待行を抽出した。Rust と Go は指定ファイルの行頭コメントを除き、同一行の `factory(...).method(` を対象とした。factory の引数に括弧を含まないものに限定し、メソッド名と行番号で重複を除いた。Python は AST で関数直下の llm への単純代入が1回で右辺が LLM.from_engine_args の呼び出しとなる関数を選び、代入後の llm.generate を数えた。これは選んだ構文に限った検出率であり、全参照の再現率や適合率は未測定。

| 対象 | 期待行 | v19 | v20 | v21 |
|---|---:|---:|---:|---:|
| Rust cfg() → ConfigBuilder の14メソッド | 79 | 0 | 79 | 79 |
| Rust parse_use_tree() → UseTree の normalize / flatten / nest_trailing_self | 36 | 0 | 0 | 0 |
| Go claim() → wrapResourceClaim.withRequests | 269 | 0 | 269 | — |
| Go device() → wrapDevice.withDeviceCounterConsumption / withAttribute | 355 | 0 | 355 | — |
| Go buildPod() → podBuilder.name | 25 | 0 | 24 | — |
| vLLM LLM.from_engine_args → LLM.generate | 7 | 0 | 7 | — |

- Rust は `src/tools/compiletest/src/directives/tests.rs` と `src/tools/rustfmt/src/imports.rs`。後者では子モジュールが `use super::*` を使用し、同じファイル内でも親の UseTree まで到達できなかった。ファイル間解決の前にモジュール間の名前解決を改善する価値がある。
- Go は `staging/src/k8s.io/dynamic-resource-allocation/structured/internal/allocatortesting/allocator_testing.go` と `pkg/controller/job/job_controller_test.go`。後者の8245行目にある buildPod().name(...) が漏れた。原因は未特定。
- vLLM では `benchmarks/benchmark_prioritization.py` 110行目などが該当する。Django では比較した6語の変化はなく、構文別の正解集合は用意していない。

固定の検索語と構文別の標本には重複があるため加算しない。次の評価では Rust の親モジュールと、別ファイルの関数を使う呼び出しを分離して測る。

## v22 の親モジュール・ファイル間解決

Rust のインラインモジュールで `use super::*` を検出すると、直接の親の宣言と import を引き継ぐ。子の同名の宣言と明示的な import を優先する。マクロ引数に現れる単純な `factory().method()` も、同じファイルの宣言を使って追跡する。マクロ展開や一般の glob 展開は行わない。

Go と Rust は同じファイルで解決できなかった呼び出し順と戻り値の宣言を blob 単位で `ts_scopes` に保存する。検索時に対象メソッド名で候補を絞り、差分で無効になったファイルを除いてから、各操作に対応する宣言の型引数を置換する。宣言だけを変更した場合、呼び出し元の再解析は不要。索引キーの変更により v22 の初回利用時は再構築する。

- Go はディレクトリと package 名の組で照合する。別パッケージの関数の戻り値、複数の戻り値、インターフェースから具象型への推論は対象外。
- Rust は Cargo ターゲットごとに mod 宣言をたどり、呼び出し元と宣言元のモジュールを区別する。明示的な crate、super、use の別名を扱う。対象定義に到達できるターゲットだけでチェーンを照合する。依存クレート、trait 選択、再公開は追跡しない。同じファイルで宣言を見つけられない `T::new()` には引き続き T を仮定する。

### 実リポジトリでの再測定

上記と同じ HEAD、release、通常 SQLite。構築は各1回で比較元は前回の測定。検索は比較元と交互に5回実行した中央値。Rust は v21、Go は v20 を比較元とした。v21 の修正は Rust のみ。

| リポジトリ | 初回構築 秒 | DB MiB |
|---|---:|---:|
| Rust | 7.50 → 7.63 | 43.66 → 50.44 |
| Kubernetes | 7.08 → 7.04 | 39.50 → 47.27 |

| ref | 候補行数 | ms |
|---|---:|---:|
| UseTree::normalize | 2 → 33 | 13.40 → 49.47 |
| UseTree::flatten | 0 → 2 | 11.41 → 46.46 |
| UseTree::nest_trailing_self | 0 → 4 | 12.71 → 14.03 |
| String::push_str | 962 → 971 | 12.48 → 52.51 |
| Option::unwrap | 217 → 236 | 13.93 → 51.74 |
| Vec::new | 2,611 → 2,611 | 18.80 → 49.71 |
| rest.Request.Do | 6 → 14 | 12.34 → 13.11 |
| rest.Request.Namespace | 5 → 10 | 12.65 → 14.39 |
| rest.Request.Resource | 3 → 10 | 14.29 → 15.27 |
| rest.Request.Body | 4 → 15 | 11.12 → 13.75 |
| sets.String.Insert | 63 → 67 | 13.15 → 17.40 |

前掲の固定検索語（Rust 8語、Go 7語）で消失した候補は0行。前掲の期待行との照合では UseTree が 0/36 → 36/36、ConfigBuilder は 79/79 を維持した。UseTree の検索結果は期待行以外も含む。Go は wrapResourceClaim 269/269、wrapDevice 355/355、podBuilder 24/25 と同じ。追加の全候補の正誤は未判定。

Rust では候補数が増えない場合もモジュールグラフの走査に時間がかかる。現状は宣言と呼び出しのあるファイルを索引から取得し、モジュールの接続情報だけを別途読み込む。今後はグラフの読み込み範囲と、両言語で保存する未解決の呼び出しの量を削減する余地がある。

## v23 の検索速度と容量

v22 と同じ HEAD を使い、同一マシンで変更前後の release バイナリを交互に実行した。v22、v23 はいずれも開発時の索引バージョン。各語を1回ウォームアップして5回測定し、CLI 起動と出力取得を含む中央値を比較した。通常版の ref は Rust 16語、Kubernetes 12語で出力がバイト単位で一致した。全候補の正誤までは判定していない。

| 通常版 ref | v22 ms | v23 ms |
|---|---:|---:|
| Rust 16語の中央値 | 46.96 | 14.58 |
| crate::vec::Vec::new | 106.11 | 7.89 |
| UseTree::normalize | 46.48 | 12.68 |
| String::push_str | 47.43 | 14.86 |
| Option::unwrap | 56.02 | 19.64 |
| Kubernetes 12語の中央値 | 13.48 | 13.99 |
| rest.Request.Do | 14.43 | 16.53 |
| rest.Request.Resource | 18.41 | 17.19 |

Rust はモジュールの対応表を索引化時に作成し、定義検索、直接の参照、戻り値を経由する参照で共有する。Go の検索速度はほぼ横ばい。v23 の初回構築は Rust 7.81秒、Kubernetes 7.18秒（各1回、前回の v22 は7.63秒、7.04秒）。

### 履歴と GC

新規のローカル共有クローンで HEAD から第一親を10回遡って索引を追加した。最古と最新で各言語4語の def と ref を照合してから `cache gc --keep 2` を実行し、HEAD の ref を再確認した。各欄は DB 本体の MiB、v22 → v23。履歴測定は対応表の SQLite 格納型を TEXT から BLOB に変更する直前の同一バイト列の実装を使った。ページ割り当てにより再構築ごとに小差がある。

| 対象 | 初回 | 11世代 | GC 後 |
|---|---:|---:|---:|
| Rust 通常 | 50.50 → 49.80 | 51.94 → 51.22 | 46.70 → 46.15 |
| Rust --zstd | 26.41 → 25.68 | 27.19 → 26.41 | 25.55 → 24.98 |
| Kubernetes 通常 | 47.18 → 44.85 | 48.21 → 45.84 | 43.06 → 40.96 |
| Kubernetes --zstd | 23.68 → 21.25 | 24.33 → 21.84 | 22.77 → 20.65 |

Rust の対応表は完全索引で689行、後続10世代では合計1行の追加となった。v23 の通常版で SQLite ページ使用量を調べると、Rust の deferred は約5.69 MiB、rust_routes は約0.39 MiB、Go の deferred は約5.36 MiB。v22 で ts_scopes が占めた容量はそれぞれ約6.93、7.76 MiB。新形式のキーとデータ本体だけを合計すると Rust は宣言1.60 MiB・呼び出し2.51 MiB、Go は宣言3.41 MiB・呼び出し0.26 MiB。次の圧縮候補は Rust の呼び出し列と Go の長い型名。今回の11世代の結果だけでは、長期運用時の増分を予測できない。

### 再測定

[比較スクリプト](../benches/compare_scopes.py) は別々の一時クローンを使う。比較する2つのバイナリとローカルリポジトリを指定する。圧縮版では `--zstd` を追加する。上記の検索時間の比較には以下の語を使った。スクリプトは履歴についても指定した全語を検証する。

```sh
python3 benches/compare_scopes.py /path/to/rust /path/to/before /path/to/after \
  --rev 17da35858678 Vec::new String::new Symbol::intern Ident::from_str \
  Parser::parse_crate_mod Vec::push String::push_str String::as_str Option::unwrap \
  Result::unwrap UseTree::normalize UseTree::flatten UseTree::nest_trailing_self \
  ConfigBuilder::target ConfigBuilder::build crate::vec::Vec::new

python3 benches/compare_scopes.py /path/to/kubernetes /path/to/before /path/to/after \
  --rev bc998a1c03da kubelet.Kubelet.Run kubelet.Bootstrap.Run \
  k8s.io/api/core/v1.Pod.DeepCopyInto strings.Builder.String bytes.Buffer.String \
  rest.Request.Do rest.Request.Namespace rest.Request.Resource sets.String.Insert \
  rest.Request.Body rest.Request.Param rest.Request.VersionedParams
```

## v23 の辞書化の検討（試算）

Rust と Kubernetes の上記 HEAD で作成した通常版 DB から `deferred` の全行を読み、別のメモリ上の SQLite に blob、symbol 順で再挿入した。ページサイズは4 KiB。表には再挿入したデータ、辞書本体と名前の一意索引を含む。共通のスキーマページは除外した。実装前の容量試算で、検索速度・構築時間・履歴での効果は未測定。

| 方式 | 辞書項目数 | VACUUM 前 MiB | VACUUM 後 MiB |
|---|---:|---:|---:|
| Rust 現行 | 0 | 5.73 | 5.02 |
| 同じ blob・同じ検索語内の共通接頭辞を省略 | 0 | 5.43 | 4.76 |
| 頻出する呼び出し列全体 | 2,639 | 5.11 | 4.49 |
| 頻出する型名・操作単位 | 3,147 | 4.57 | 4.00 |
| 型名・操作単位と接頭辞省略を併用 | 3,147 | 4.50 | 3.95 |
| 4バイト以上の全呼び出し列 | 26,209 | 6.28 | 5.65 |
| Go 現行 | 0 | 5.36 | 4.64 |
| レシーバー名のみ | 2,981 | 4.78 | 4.21 |
| 戻り値のみ | 520 | 5.09 | 4.42 |
| レシーバー名と戻り値で辞書を共有 | 3,810 | 4.64 | 4.07 |
| 両方を16バイト以上に限定 | 2,565 | 4.86 | 4.25 |

### 試算方法と限界

- Rust は呼び出し列 56,075 件中 26,232 種。セミコロンで分けた先頭の型と個々の操作を別々に数えると、後続の呼び出しが違っても共有できる。Go は 53,963 件のレシーバー名が 10,705 種。戻り値の error や string も高頻度で現れる。
- 辞書は `id INTEGER PRIMARY KEY, name BLOB UNIQUE`。頻度順に番号を割り当てた。UTF-8 のバイト長を L、出現回数を N とし、L ≥ 4 かつ N × (L − 3) > 2L + 24 を候補とした。右辺は辞書と一意索引の概算費用で、表の容量は SQLite の dbstat による実測値。閾値は今回の試算用。
- 値の参照はマーカーと16ビット ID の3バイト、Go の検索キーは専用の接頭辞と10進 ID を仮定した。Rust の列は2バイトの長さを付け、接頭辞省略時は共有長1バイトを追加した。既存の行番号差分は維持した。
- リポジトリ全体の頻度を事前に知っている前提。運用ではワーカーがバッチ単位で書くため、2回走査する費用、または逐次集計で候補が減る影響がある。今回の再挿入順序も通常の並列構築とは異なる。

### 実装する場合の順序

1. Rust の値で頻出要素だけを置換する。検索キーを保持し、必要な ID のみを検索ごとにまとめて復元する。生文字列と ID の混在、ID 上限、切り詰められたレコードをテストする。
2. Go はレシーバー名と戻り値の辞書を共有する。既存 blob のキーが生文字列のまま後から同名の辞書が作られ得るため、検索では両形式を照合し、異なる戻り値が競合する場合の判定も維持する。
3. GC では生存する blob から参照される ID を保護する。通常版・圧縮版で出力の完全一致、初回構築、検索中央値と p95、履歴追加と GC 後の DB 全体を比較して採用を判断する。

## v24 の辞書化の実測

[保存形式](storage-format.md)に従い Rust の呼び出し列を要素単位で辞書化し、Go のレシーバー名と戻り値は同じ辞書を使用した。接頭辞の省略は併用していない。v23 と同じ HEAD、release ビルド、同じ検索語を使用した。

| 通常版 | 辞書項目数 | 補助索引 MiB v23 → v24 | ref 中央値 ms v23 → v24 |
|---|---:|---:|---:|
| Rust | 3,147 | 5.71 → 4.45 | 15.85 → 14.16 |
| Kubernetes | 3,810 | 5.37 → 4.65 | 13.63 → 13.56 |

補助索引は dbstat の deferred、scope_names とその一意索引のページ合計。Rust のモジュール対応表は含めない。ref は通常版で各語を1回ウォームアップ後、比較順を入れ替えて5回ずつ実行した。Rust 16語、Go 12語の出力はバイト単位で一致した。時間は語ごとの中央値をさらに集計したもの。個別には遅くなった検索もあり、高速化を保証するものではない。通常版の v24 の初回構築は Rust 8.00秒、Kubernetes 7.36秒（各1回）。

### DB 全体の容量（MiB、v23 → v24）

| 対象 | 初回 | 11世代 | GC 後 |
|---|---:|---:|---:|
| Rust 通常 | 49.82 → 48.50 | 51.26 → 49.86 | 46.15 → 45.04 |
| Rust --zstd | 25.70 → 24.42 | 26.42 → 25.13 | 24.99 → 23.89 |
| Kubernetes 通常 | 44.79 → 44.21 | 45.76 → 45.18 | 40.96 → 40.38 |
| Kubernetes --zstd | 21.27 → 20.57 | 21.86 → 21.15 | 20.68 → 20.07 |

HEAD から第一親を10回遡った。通常版は各版の初回構築済み DB を一時クローンに複製し、圧縮版は新規構築した。両形式で最古と最新の def・ref を各言語4語ずつ比較し、`cache gc --keep 2` 後に最新の ref を再確認した。すべて一致した。旧形式と新形式を同じ DB に保持したときの合算サイズはこの表に含まない。
