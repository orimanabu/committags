# G1〜G3 Rust の要素型推論（v41）

[言語間の再利用調査](cross-language-reuse-v40.md)に基づいて実装した。解析設定は Tree-sitter v41。既存の v40 索引は初回利用時に再構築する。SQLite のスキーマ変更はない。

## 対応範囲

- G1 では型引数の個数と位置を照合する `project_argument` を Go と Rust で共有した。Go の map の値は2番目、Rust の Result の成功値は1番目を使う。選択対象が未知なら推測しない。
- G2 では括弧、借用、配列とスライスの添字を扱う。配列・スライスの型表現は Go の仕組みを再利用した。範囲リテラルによるスライスは単一要素にしない。
- G3 では Vec の添字と、Option・Result の `unwrap()`、`expect(...)`、`?` を扱う。型が分かるときはその場で解決し、別ファイルの戻り値が必要なら検索対象コミットの宣言を使う。要素型の所属モジュールは宣言元を基準にする。
- Prelude の短い名前、既知の std・core・alloc のパスと明示 import を識別する。独自の型や別名 import を尊重し、ワイルドカード import があるスコープでは短い名前から標準型を推測しない。定義・参照の検索キーには内部の型識別記号を含めない。

型エイリアスの展開、独自の Index・Try・Deref、マクロ展開、一般の再エクスポート、async/await、範囲を格納した変数の型判定までは行わない。型や変数の出所が不明な場合の取りこぼしや、同名の独自モジュールなどによる誤検出は残り得る。

## 確認結果

調査の合成例で Job::run の参照が1/9から9/9になった。独自の Option<T> の unwrap が Other を返す反例では Other::run のみを返す。通常・zstd の両方で確認した。CLI テストでは宣言だけを変更した履歴で別ファイルの配列、Vec、Option、Result の解決先が切り替わり、旧コミットと GC 後も正しく戻ることを検証した。

## 実リポジトリ

rust-lang/rust（17da35858678）と Firecracker（102366d22f68）を checkout なしでローカルに複製し、v40 と v41 の release バイナリで新規索引を構築した。各形式で HEAD、HEAD~1、HEAD の順に index を実行した。親への差分は Rust で8件、Firecracker で1件を解析し、HEAD の再利用はどちらも0件だった。

| リポジトリ | 通常 DB KiB（v40 → v41） | zstd DB KiB（v40 → v41） | 通常 DB の修飾付き直接参照 |
|---|---:|---:|---:|
| rust-lang/rust | 49,756 → 50,136 | 25,140 → 25,464 | 326,058 → 326,957 |
| Firecracker | 2,972 → 2,972 | 1,656 → 1,660 | 20,479 → 20,744 |

容量は初回構築直後の cache stats。直接参照は HEAD の通常 DB の ranged_tags から .rs ファイルの `::` を含むキーを取り出し、行番号を展開した（キー、パス、行）の組。どちらも既存の組の消失はなく、定義キーの集合も同一だった。検索時に解決する呼び出し列はこの集計に含まない。

### CLI での照合

変更のあったキーと従来の評価語から17語を選び、各版で def と ref を比較した。両形式の結果が一致し、定義の変化と既存参照の消失はなかった。以下は参照行数。増加件数は新たな候補であり、コンパイラによる正解との一致率は測定していない。

| リポジトリ | 検索語 | v40 | v41 |
|---|---|---:|---:|
| Firecracker | `Balloon::set_queue` | 0 | 30 |
| Firecracker | `Balloon::start_hinting` | 1 | 4 |
| Firecracker | `Balloon::update_stats_polling_interval` | 1 | 5 |
| Firecracker | `TokenAuthority::generate_token_secret` | 0 | 5 |
| Firecracker | `FileEngine::drain` | 1 | 3 |
| Firecracker | `I8042Device::push_byte` | 5 | 8 |
| Firecracker | `KvmVm::new` | 13 | 13 |
| rust-lang/rust | `String::as_str` | 39 | 56 |
| rust-lang/rust | `Vec::len` | 520 | 526 |
| rust-lang/rust | `Vec::is_empty` | 376 | 379 |
| rust-lang/rust | `Vec::new` | 2611 | 2611 |
| rust-lang/rust | `Option::unwrap` | 236 | 237 |
| rust-lang/rust | `String::new` | 1776 | 1776 |
| rust-lang/rust | `Symbol::intern` | 444 | 444 |
| rust-lang/rust | `OperandRef::immediate` | 29 | 249 |
| rust-lang/rust | `CompressedSpanPart::recombine` | 0 | 3 |
| rust-lang/rust | `Struct::bar` | 2 | 9 |
