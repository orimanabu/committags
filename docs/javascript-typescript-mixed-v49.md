# JS14〜16 混在プロジェクト再評価（v49）

[前回の標本・検索キーと測定方法](javascript-typescript-mixed-v48.md)を使用。対象は Next.js 79f98abfd9 と Socket.IO 14be6b22。ファイル指定の ref で同じ候補行が返るかを比較した。全検索結果の適合率は未測定。

| 対象 | v48 | v49 |
|---|---:|---:|
| Next.js の JS → TS / TS → JS の JSX | 0 / 43 | 43 / 43 |
| 同じく通常の呼び出し・new | 146 / 146 | 146 / 146 |
| NextResponse の json・next・redirect・rewrite | 0 / 532 | 532 / 532 |
| engine.io-client の new Socket | 0 / 77 | 77 / 77 |
| socket.close | 0 / 51 | 50 / 51 |
| socket.send | 0 / 46 | 46 / 46 |
| examples の Server | 0 / 26 | 26 / 26 |

- JS14 は JSX 開始タグと自己終了タグを対象に、別名と名前空間を既存の束縛から解決する。小文字で始まる単独タグを除外した。
- JS15 は関数式・アロー関数を代入した変数の定義抽出を JS と共有した。TS はモジュール直下に限定。engine.io-parser/lib/decodePacket.ts の9行目が def に、lib/index.ts の40・182行目が ref に現れた。
- JS16 は相対ディレクトリ指定（例 `require("..")`）やパッケージ公開先を追跡する。追跡ファイルを優先し、出力先しか分からない場合は rootDir と outDir・declarationDir から一意なソースを逆引きする。Next.js では server.d.ts の再公開を経由する。outDir がない場合、tsconfig.build.json の rootDir と dist 配下の main に対応するソースを確認した場合だけ dist を補う。これはヒューリスティックであり、Node の解決規則全体は再現しない。
- engine.io-client/test/node.js の250行目は未検出。後続の別コールバック内で代入される socket の型を追跡していない。

## 費用

release 版の空キャッシュ構築各1回、検索は各10キーを7回ずつ測った中央値の中央値。各欄は通常 / zstd の順。20キーで両形式の def・ref の行集合が一致し、v48 から消えた行はなかった。

| 対象 | index 秒 | bytes | def ms | ref ms |
|---|---:|---:|---:|---:|
| Next.js | 7.09 / 7.02 | 27,279,360 / 17,891,328 | 12.00 / 11.80 | 81.40 / 79.50 |
| Socket.IO | 0.62 / 0.60 | 724,992 / 598,016 | 10.30 / 10.05 | 13.25 / 13.35 |

通常版の容量は前回比で約1.3%・1.7%増。ref は前回の75.80 ms・11.60 msから増えた。返す行数も変化している。抽出内容と保存する設定項目の変更に伴い、Tree-sitter のキャッシュキーを v49 に更新した。初回は再構築が必要。
