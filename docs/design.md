# committags — 設計・実装計画

## 1. プロジェクト概要

Persistent source code tags across Git commits.

Git の履歴を活用してソースコードのタグ情報を永続化し、任意の commit で定義と参照を高速に検索できる CLI を開発する。GNU Global とは独立したリポジトリで開発する。

- リポジトリ名は `orimanabu/committags`、実行コマンド名は `committags` とする。
- 実装言語は Rust、ライセンスは MIT OR Apache-2.0 を予定する。
- 初期版はコミット済みの C/C++ ソースを対象とする。

## 2. 解決する課題

大規模なツリーでは checkout のたびにタグを更新するコストが大きい。以前解析した commit に戻る際は再解析をゼロにし、初めて訪れる commit でも既知のファイルの解析結果を再利用する。各 commit に完全なタグ DB を複製すると生じる容量増加を抑える。

## 3. 基本設計

| 層 | 役割 |
|---|---|
| Blob cache | ファイル単位の解析結果を共有する |
| Snapshot | Git tree ごとのファイル構成を識別する |
| Inverted index | シンボル名から定義・参照位置を検索する |

### Blob cache

キャッシュキーは `(blob_oid, parser_id, parser_version, parser_config_hash)` とする。元のパスでパーサーを選択し、解析結果がパスにも依存する場合はその情報もキーに含める。ブランチ間や rename 後もキーが同じなら結果を共有する。未解析の内容は `git cat-file --batch` で取得する。

### Snapshot

対象リビジョンを解決し、ルート tree ID と解析設定で索引を識別する。例えば現在の tree ID は `git rev-parse HEAD^{tree}` で取得する。rebase 後など commit ID が異なっても同じツリーと設定なら索引を再利用する。

### 転置索引

定義と参照候補を別々に記録する。参照候補を定義済みシンボルの参照として扱うかは対象ツリーの定義を検索時に調べて決める。別ファイルで定義が消えても呼び出し側の再解析は不要になる。

```text
Definitions
    foo → [(foo.c, 20)]
References
    foo → [(main.c, 15), (bar.c, 30)]
```

行番号はファイルごとにまとめ、差分符号化と可変長整数で圧縮する。

## 4. 完全索引と差分索引

kex の参照索引を参考に、検索で読む索引を最大2つに制限する。

```text
             Full Index A
              /    |    \
         Delta B Delta C Delta D
```

1. 対象の索引が存在すれば直ちに利用する。初回は `git ls-tree -r -z` でファイルを列挙する。
2. 同一設定の完全索引から変更ファイル数が最少のものを選ぶ。差分索引を基準にはしない。
3. `git diff-tree -r --raw -z --no-renames` で基準との差を求める。rename は削除と追加として処理し、解析結果は blob cache で共有する。
4. 基準がない場合、または対象ファイルの変更割合が 1/8 を超える場合は blob cache を利用して完全索引を構築する。閾値は実測で調整する。
5. それ以外は変更・追加ファイルの索引と、変更・削除された基準側のファイル ID 集合を保存する。検索時は基準のヒットから無効な ID を除き、差分のヒットを加える。

## 5. ストレージ

`git rev-parse --git-common-dir` で得たディレクトリの下に保存し、worktree 間で共有する。

```text
committags/
├── metadata.sqlite3
├── blobs/tags.pack
├── indexes/<config-id>/
│   ├── <tree-id-A>/
│   │   ├── paths
│   │   ├── definitions
│   │   └── references
│   └── <tree-id-B>/
│       ├── manifest
│       ├── invalidated
│       ├── definitions.delta
│       └── references.delta
└── tmp/
```

SQLite に解析結果の格納位置、索引の依存関係、設定、最終アクセス日時を記録する。解析結果は追記型 pack に格納する。完成済み索引は不変とし、一時領域で構築後にアトミックに公開する。GC は保持対象の差分索引が参照する完全索引を保護する。

## 6. CLI

```sh
committags index
committags index --rev v6.12
committags def schedule
committags ref schedule
committags def schedule --rev HEAD~100
committags ref schedule --rev v6.12
committags cache stats
committags cache gc
```

既定は HEAD とする。検索時に必要な索引がなければ自動生成する。過去の commit は checkout せずに検索できるようにする。

## 7. パーサーとライセンス

| プロジェクト | ライセンス | 利用方針 |
|---|---|---|
| GNU Global の libparser | GPL-3.0-or-later | 外部コマンド経由の利用を検証 |
| kex | GPL-2.0-only | 設計と実測結果を参考にする |
| committags | MIT OR Apache-2.0（予定） | 独自実装 |

GNU Global と kex のコードは取り込まない。パーサーを交換可能にし、まず GNU Global の `global -f` でタグ DB への依存、定義と未解決の参照候補の取得、複数ファイルの一括解析を検証する。

## 8. リポジトリ構成（予定）

```text
committags/
├── AGENTS.md
├── Cargo.toml
├── LICENSE-MIT
├── LICENSE-APACHE
├── README.md
├── docs/
│   ├── design.md
│   ├── storage-format.md
│   └── benchmarks.md
├── src/
│   ├── main.rs
│   ├── git.rs
│   ├── parser/
│   ├── cache/
│   ├── index/
│   ├── snapshot/
│   └── query/
├── tests/
└── benches/
```

## 9. 実装ロードマップ

| Phase | 作業 |
|---|---|
| 0 — 設計文書 | 英語の AGENTS.md と日本語の設計文書を保存する。GNU Global は変更せず、コード実装と外部公開は行わない |
| 1 — 概念実証 | Git tree と blob を取得し、外部パーサー、SQLite による blob cache、定義・参照検索を試作する |
| 2 — 世代管理 | tree ID による索引管理、完全・差分索引、過去の commit の直接検索、再訪時の再利用を実装する |
| 3 — 性能最適化 | 圧縮バイナリ、並列解析、メモリマップ、容量管理、GC を導入する |
| 4 — 開発環境との連携 | Vim・Emacs 連携、Git hook による先行作成、worktree ごとの未コミット差分、シンボル変更履歴検索に対応する |

## 10. 性能評価と検証

Linux カーネルを主な評価対象とする。

- GNU Global と初回構築時間を比較し、変更ファイル数ごとの差分構築時間を測定する。
- A → B → A の再訪時に再解析件数がゼロであることを確認する。
- 1、10、100、1000 commit 保持時の保存容量と定義・参照検索の応答時間を測定する。
- 同じ対象ファイルと解析設定で毎回完全構築した GNU Global と検索結果を照合する。
- rename、削除、revert、merge、ブランチ切替、同一 tree の別 commit を検証する。
- 構築中断や複数 worktree からの同時実行後も既存の索引が正しく検索できることを確認する。

## 11. 参考資料

- [GNU Global](https://www.gnu.org/software/global/)
- [kex](https://github.com/hikalium/kex)
- [kex の参照索引](https://github.com/hikalium/kex/blob/c96db398f5037cf23820d6677c61f050bb8ab624/docs/uses.md)
- [kex の保存形式](https://github.com/hikalium/kex/blob/c96db398f5037cf23820d6677c61f050bb8ab624/docs/format.md)
- [kex の保持戦略](https://github.com/hikalium/kex/blob/c96db398f5037cf23820d6677c61f050bb8ab624/docs/retention.md)
- [GNU GPL FAQ](https://www.gnu.org/licenses/gpl-faq.html)
