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
