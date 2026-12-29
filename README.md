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
- 同一 tree と解析設定の索引を再利用します。新しい tree ではパス一覧を保存し、blob ID・拡張子・解析設定が一致するタグを共有します。
- 未解析の blob を一時ファイルに展開し、GNU Global に一括で渡します。参照は対象 tree に同名の定義がある場合のみ表示します。型やスコープによる区別は行いません。
- UTF-8 のパスとタグを想定しています。初期版では tree ごとにファイル一覧を全件保持します。差分索引、容量管理、GC は未実装です。

開発時の確認には `cargo test --locked` を使います。今後の計画は [設計文書](docs/design.md) にあります。
