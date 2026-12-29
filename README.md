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

## 現在の実装

- SQLite DB を Git common directory の `committags/metadata.sqlite3` に保存し、worktree 間で共有します。
- 同一 tree と解析設定の索引を再利用します。異なる tree 間でもblob ID・拡張子・解析設定が一致するタグを共有します。
- 未解析の blob を一時ファイルに展開し、GNU Global に一括で渡します。参照は対象 tree に同名の定義がある場合のみ表示します。型やスコープによる区別は行いません。
- UTF-8 のパスとタグを想定しています。容量管理と GC は未実装です。

## 完全索引と差分索引

初回は対象ファイルの一覧を保存します。新しい tree では同じ解析設定の完全索引と Git の差分を比較し、変更パス数が最少のものを基準にします。変更パス数が新しい tree の対象ファイル数の 1/8 以下なら差分索引を作ります。rename は削除と追加の 2 件、実行ビットのみの変更は 0 件です。

差分索引には追加・変更後のパスと blob の対応、および基準から除外する変更・削除前のパスを保存します。検索で読むのは基準の完全索引と差分索引の最大 2 層です。新規作成時の標準エラーに出る `kind=full` の `entries` は全対象パス数、`kind=delta` の場合は変更パス数です。`parsed` は実際に再解析した blob 数です。

Phase 1 の既存索引は完全索引として利用できます。旧バージョンは差分索引を解釈できないため、更新後の DB を旧バージョンと共有しないでください。

開発時の確認には `cargo test --locked` を使います。今後の計画は [設計文書](docs/design.md) にあります。
