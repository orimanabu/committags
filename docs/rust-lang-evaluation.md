# rust-lang/rust での Tree-sitter 追加評価

committags `1386c7d`、rust-lang/rust `17da35858678ce18355e8833b330ce02b63b87cf`、8 CPU。既定の Tree-sitter でリポジトリ全体を索引化した。Rust ファイルは 40,418 件で、うち 27,955 件が tests/ にある。コンパイルエラーを意図したテストや独自の同名型を含む。サブモジュールの中身は対象外。

## 構築と切り替え

| 保存方式 | 初回 | 初回 DB | 親への差分更新 | 元の HEAD の再利用 |
|---|---:|---:|---:|---:|
| 既定 | 7.46 秒 | 43.33 MiB | 125 ms | 9.4 ms |
| --zstd | 7.40 秒 | 19.38 MiB | 101 ms | 7.5 ms |

全言語合計で初回は 41,221 エントリ、parsed=40608。第一親 `16c1e12ad7d2c99998ff054021b22fd862b4ec96` への移動では compiler/ の変更された Rust 8 ファイルだけを解析した。HEAD に戻ると cached=true、parsed=0。Git の checkout 時間は含まない。

圧縮で DB は約 55% 小さくなった。初回は既定 7.35〜8.29 秒、圧縮 7.01〜7.56 秒で、速度差の判断には試行数が少ない。容量を重視するなら --zstd が有効。

## 検索

各セルは def / ref の順。両方式で 11 クエリ × 2 操作の標準出力がバイト単位で一致した。

| 検索語 | 件数 | 既定 ms | --zstd ms |
|---|---:|---:|---:|
| `new` | 2573 / 34617 | 18.7 / 60.1 | 28.6 / 72.8 |
| `Vec::new` | 2 / 2551 | 103.2 / 87.7 | 90.0 / 101.2 |
| `crate::vec::Vec::new` | 1 / 8 | 93.1 / 98.9 | 94.3 / 82.9 |
| `String::new` | 2 / 1601 | 84.7 / 98.9 | 92.1 / 100.8 |
| `crate::string::String::new` | 1 / 3 | 95.6 / 98.6 | 97.8 / 63.8 |
| `intern` | 15 / 637 | 9.9 / 11.0 | 6.2 / 17.0 |
| `Symbol::intern` | 2 / 408 | 82.8 / 84.9 | 88.1 / 98.2 |
| `crate::symbol::Symbol::intern` | 2 / 1 | 97.6 / 92.2 | 95.4 / 101.0 |
| `Ident::from_str` | 1 / 14 | 85.4 / 94.7 | 90.6 / 116.2 |
| `Parser::parse_crate_mod` | 2 / 1 | 92.8 / 96.0 | 113.4 / 102.2 |
| `crate::parser::item::Parser::parse_crate_mod` | 1 / 0 | 122.0 / 66.6 | 95.3 / 101.2 |

修飾名は定義候補の絞り込みに有効。Vec と String では tests/ui の同名定義を除外でき、library/alloc/src/vec/mod.rs の 476 行と string.rs の 450 行が残った。一方、crate はリポジトリ内で一意ではない。Symbol の場合は rustc_span と rust-analyzer の intern クレートがどちらも symbol モジュールを持つ。参照を広く探す場合は型名までの指定を先に試すとよい。

## 参照の取りこぼし

追跡対象の .rs を別途 tree-sitter-rust で解析し、call_expression の function フィールドの原文が検索語と完全一致する行を抽出した。パスと行番号の組で重複を除いて ref と照合した。

| 検索語 | 直接呼び出し行 | ref に含まれた行 | ref のその他の行 |
|---|---:|---:|---:|
| `Vec::new` | 2459 | 2459 | 92 |
| `String::new` | 1591 | 1591 | 10 |
| `Symbol::intern` | 400 | 400 | 8 |
| `Ident::from_str` | 14 | 14 | 0 |

この条件では全件を拾えた。同じ文法を使うため、双方が認識できない構文は評価できない。型の一致も検証していない。長いパスや関数値としての参照もあり得るので、その他の行を誤検出とは判定していない。

- **マクロ引数**。単語境界付きの文字列検索 `git grep -nE '\bSymbol::intern\(' HEAD -- '*.rs'` の 451 行中、修飾名で 408 行、単純名で 449 行が見つかった。文字列検索にはコメント等も含み得る。実例として compiler/rustc_lint/src/context.rs の 404 行の `vec![Symbol::intern(...)]` は単純名だけで見つかった。
- **メソッド呼び出し**。追加測定した `ref parse_crate_mod` は 5 行で、`.parse_crate_mod(` の出現行と一致した。型名付きでは compiler/rustc_expand/src/expand.rs の 1140 行だけが残り、compiler/rustc_interface/src/passes.rs の 74 行の `parser.parse_crate_mod()` は漏れた。rustfmt にも同名メソッドがあり、5 行すべてを同一定義の参照とはみなせない。

改善はまずマクロ引数の明示的なパスを対象にし、文字列やコメントの誤検出をテストする。次に、少数の結果でも約 100 ms かかる修飾名検索の処理時間を計測して内訳を調べる。受け手の型推論は同名メソッドの混入を別途検証する必要がある。

## 測定手順

`cargo build --release --locked` の実行ファイルを使用。各回ローカルの `git clone --shared --no-checkout` で空の DB から開始し、以下を実行した。圧縮時は各サブコマンドの前に --zstd を追加した。

```sh
committags index
committags index --rev HEAD~1
committags index --rev HEAD
committags def 'Vec::new'
committags ref 'Vec::new'
```

構築は既定と圧縮をペアにして順序を交互に変え、各 3 回の中央値を採用した。容量は初回直後の metadata.sqlite3 または zstd.sqlite3 本体。検索は各方式の最初の DB で検索語と操作ごとに 1 回予熱後、5 回の中央値を採用した。CLI 起動と標準出力の取得を含む実時間。OS キャッシュはクリアしていない。
