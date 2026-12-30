# committags

Git にコミットされた C/C++ の定義と参照をシンボル名の完全一致で検索する Rust 製 CLI。未コミットの編集は検索対象に含まれません。

## 使い方

Rust（edition 2024 対応）、Git、GNU Global の `gtags` と `global` が必要です。SQLite はビルド時に組み込まれます。

このディレクトリで `cargo install --path . --locked` を実行し、検索対象の Git リポジトリ内で使用します。

```sh
committags index
committags def schedule
committags ref schedule
committags def schedule --rev v6.12
```

索引は初回検索時にも作成されます。標準出力にリポジトリルートからの相対パスと行番号を `path:line` 形式で、標準エラーに tree ID、索引の再利用有無、解析した blob 数を表示します。該当なしの場合は標準出力が空になります。

## 実験機能 — GNU Global 形式の履歴キャッシュ（案 B）

`committags dbpath` は Git にコミットされたソースから GTAGS・GRTAGS・GPATH を構築し、保存先の絶対パスだけを標準出力に返します。検索には通常の global コマンドを使います。既存の index、def、ref は引き続き SQLite を使います。

既定では GNU Global の native-pygments、Universal Ctags、Python 3 と Pygments が必要です。対象は既存の C/C++ に加えて .go、.rs、.js、.ts です。JSX と TSX は対象外です。組み込みパーサーで C/C++ のみを扱う場合は `committags dbpath --cpp-only` を使います。

```sh
export GTAGSROOT="$(git rev-parse --show-toplevel)"
GTAGSDBPATH="$(committags dbpath)" && export GTAGSDBPATH
global -x main
global -rx main
```

過去の索引を参照する場合は、そのコマンドだけに DB を指定できます。作業ツリーは変更しません。行番号は対象リビジョンのものです。ソース本文を読む操作やエディタでのジャンプには、対応するリビジョンのファイルを用意してください。

```sh
db="$(committags dbpath --rev HEAD~1)" && GTAGSDBPATH="$db" global --result=ctags main
```

### エディタ用に固定パスを使う場合（Unix）

```sh
export GTAGSROOT="$(git rev-parse --show-toplevel)"
committags dbpath --activate
export GTAGSDBPATH="$(git rev-parse --absolute-git-dir)/committags/current"
```

checkout 後に `committags dbpath --activate` を再実行すると、構築成功後にこの worktree のリンクを切り替えます。HEAD 専用です。フックは自動登録しません。共有する索引への `global -u` やエディタによる自動更新は無効にしてください。

### 保存と制限

- Git common directory の `committags/snapshots/<設定ID>/<tree ID>/` を共有します。同一設定と tree への再訪ではソースを展開しません。
- 新しい tree では同じ設定で直近に構築した索引を複製し、変更・追加したファイルの内容だけを Git から展開します。未変更パスには更新時刻の古い空ファイルを作って gtags -i に渡します。全対象パスの走査と一時ファイル作成は必要です。標準エラーの extracted は内容を展開したファイル数です。差分更新に失敗すると完全構築を試みます。
- 複製時に cp の reflink を試し、利用できない環境では通常コピーに戻ります。履歴が増えると大量のディスク容量を使う可能性があります。SQLite 用の cache stats、cache gc、--zstd、-j はこの索引には適用されません。
- 設定 ID には GNU Global の版と設定、多言語モードでは Universal Ctags と PATH 上の python3 が読み込む Pygments の版も使います。プラグインが別の Python を使う場合や独自の設定変更は完全には検出できません。
- 多言語の結合テストは `cargo test --locked --test gtags -- --include-ignored` で実行できます。

## SQLite 版の実装

- SQLite DB を Git common directory の `committags/metadata.sqlite3` に保存し、worktree 間で共有します。
- 同一 tree と解析設定の索引を再利用します。異なる tree 間でもblob ID・拡張子・解析設定が一致するタグを共有します。
- 未解析の blob を一時ファイルに展開し、GNU Global に一括で渡します。参照は対象 tree に同名の定義がある場合のみ表示します。型やスコープによる区別は行いません。
- UTF-8 のパスとタグを想定しています。容量管理と GC は未実装です。

## 完全索引と差分索引

初回は対象ファイルの一覧を保存します。新しい tree では同じ解析設定の完全索引と Git の差分を比較し、変更パス数が最少のものを基準にします。変更パス数が新しい tree の対象ファイル数の 1/8 以下なら差分索引を作ります。rename は削除と追加の 2 件、実行ビットのみの変更は 0 件です。

差分索引には追加・変更後のパスと blob の対応、および基準から除外する変更・削除前のパスを保存します。検索で読むのは基準の完全索引と差分索引の最大 2 層です。新規作成時の標準エラーに出る `kind=full` の `entries` は全対象パス数、`kind=delta` の場合は変更パス数です。`parsed` は実際に再解析した blob 数です。

Phase 1 の既存索引は完全索引として利用できます。旧バージョンは差分索引を解釈できないため、更新後の DB を旧バージョンと共有しないでください。

開発時の確認には `cargo test --locked` を使います。今後の計画は [設計文書](docs/design.md) にあります。
多言語対応と保存形式の候補は [案 A・B・C の実装比較](docs/implementation-options.md) にまとめています。

## 並列解析とキャッシュ管理

未解析の blob は最大 128 個ずつに分け、既定で利用可能な CPU 数と 4 の小さい方まで並列に解析します。`-j 1` で直列にできます。ワーカー数を増やすとメモリと一時領域の使用量も増えます。

```sh
committags index -j 4
committags cache stats
committags cache gc --keep 10 --dry-run
committags cache gc --keep 10
```

- `stats` は完全索引数、差分索引数、blob 数、DB 容量、SQLite のメモリマップ上限を表示します。容量と上限の単位はバイトです。
- `gc` は最近利用した索引を指定数（既定 10）と、それらが必要とする完全索引を残します。残る索引の総数は指定数を超えることがあります。容量の制御は手動で、バイト数の上限はありません。
- `--dry-run` は削除予定数と現在の統計を表示します。`--keep 0` は全 worktree で共有するキャッシュをすべて削除します。Git の履歴や作業ファイルは変更しません。
- 削除後に SQLite の VACUUM を実行するため、DB の再構築用に一時的な空き容量が必要です。

同じシンボル・種別・blob の複数行を昇順にまとめ、行番号の差を可変長整数で保存します。旧形式の整数行も読み取れます。既存データは自動再圧縮しません。Phase 3 で作成した DB を古いバージョンから利用しないでください。

[Linux 全ツリーと kernel/ の性能評価](docs/benchmarks.md)

## 索引構築の計測

`COMMITTAGS_PROFILE=1 committags index` で新規構築時の内訳を標準エラーに出力します。既存の索引がある場合は再構築しません。

- `pipeline` は解析とタグ保存の経過時間、`wait` は解析結果待ち、`sqlite_insert` は行番号の圧縮と挿入、`rows` は追加レコード数です。
- `git_workers` と `parser_workers` は各ワーカーの所要時間の合計で、並列実行時には経過時間を超える場合があります。

新規タグは blob ID 1,024 件ごとの範囲に分けて保存します。旧形式のタグも同時に検索できるため、既存キャッシュの削除は不要です。新形式の書き込み後は、同じキャッシュを使うすべての worktree で更新版を利用してください。旧版は新規タグを読み取れません。

## 履歴・復旧テスト

`cargo test --locked` で、2 つの worktree からの同時検索、merge と revert、同一 tree の再利用、索引構築中の強制終了からの復旧（Unix）を検証できます。

Linux カーネルのローカル clone を使った大規模な検証には Python 3 が必要です。以下のスクリプトはそれぞれ target 以下に一時 clone を作り、終了時に削除します。元のリポジトリの作業ツリーやキャッシュは変更しません。

```sh
cargo build --release --locked
python3 benches/gtags.py /path/to/linux --depth 100 --verify
python3 benches/history.py /path/to/linux --count 1000
python3 benches/recovery.py /path/to/linux
```

`gtags.py` は案 B の C/C++ 索引を測ります。Linux の FIEMAP が利用できるファイルシステムが必要です。reflink 非対応の場合、Linux 101 世代で約 170 GB の空きが必要になります。`--verify` は別 clone での完全構築と全タグを照合します。
履歴測定は指定した clone の HEAD から第一親を遡ります。復旧試験は Linux 上で一時 clone の索引構築用プロセスグループだけを強制終了します。いずれも [測定結果と条件](docs/benchmarks.md) を参照してください。

## 実験版の zstd 圧縮

`experiment/zstd-blocks` では `--zstd` を付けると Git common directory の `committags/zstd.sqlite3` を使います。通常版の `metadata.sqlite3` とは独立しており、初回は既存キャッシュがあっても解析します。両方式を使うと両方の DB がディスクを消費します。

```sh
committags --zstd index
committags --zstd def schedule
committags --zstd ref schedule --rev HEAD~100
committags --zstd cache stats
committags --zstd cache gc --keep 10 --dry-run
```

旧実験版（`554e269`）の圧縮 DB は、最初の `--zstd` 実行時に自動で移行します。`cache stats` と `cache gc --dry-run` でも移行は発生します。タグの再解析は不要ですが、テーブルのコピーと VACUUM に一時的な空き容量が必要です。移行後の DB は旧実験版では読めないため、共有する worktree では同じ版を使ってください。通常版の DB は移行対象外です。

圧縮版では `-j` がブロックの並列展開数の上限も指定します。候補が少なければ 1 スレッドで処理します。圧縮前のブロックサイズの目安は `--block-kib`（1～1024、既定 16）、圧縮レベルは `--zstd-level`（1～19、既定 3）で指定します。設定は新たに書くブロックに適用します。設定を変えても既存の索引は再利用します。GC で一部のタグを除去したブロックはその時の圧縮レベルで再圧縮します。

```sh
committags --zstd --block-kib 64 --zstd-level 6 index
```

従来の行番号圧縮のみを使う通常版と比較する場合は、対象リポジトリを別途用意し、このプロジェクトのルートで次のコマンドを実行します。各スクリプトは対象の Git オブジェクトを共有する一時 clone を作成します。

```sh
cargo build --release --locked
python3 benches/zstd.py /path/to/linux
python3 benches/recovery.py /path/to/linux --zstd
python3 benches/history.py /path/to/linux --zstd --count 1000
```

詳細は [圧縮ブロックの保存形式](docs/storage-format.md) と [測定結果](docs/benchmarks.md) を参照してください。
