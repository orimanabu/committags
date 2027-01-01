# Rust 5プロジェクト評価

committags 8cb80cd、release、既定のTree-sitter、6並列。チェックアウトなしのローカル共有クローンで測定した。索引は全対応言語を含み、構文の照合はHEADのRust 5,294ファイルに限定した。特にServoは全体の解析対象が69,110 blobあり、Rust単独の速度としては比較できない。

## 構築と切り替え

各セルは通常 / zstd。空の索引から1回ずつ構築し、順番はリポジトリごとに交替した。OSキャッシュは消去していない。秒はCLIの実時間、RSSはGNU timeの最大値、容量は初回直後の cache stats の bytes。

|対象 HEAD|.rs|初回 秒|最大RSS MiB|容量 MiB|削減率|
|---|---:|---:|---:|---:|---:|
|Servo 8fe90067fa7|1803|9.358 / 9.127|572 / 606|47.60 / 31.16|35%|
|Zellij f9f665b2f|844|2.247 / 2.139|134 / 131|7.93 / 4.02|49%|
|Zed a83ce67129|1789|4.205 / 3.676|249 / 250|19.04 / 9.93|48%|
|coreutils d9e719049|687|1.518 / 1.418|58 / 58|3.48 / 1.93|45%|
|Retis b88c0a5|171|0.697 / 0.674|30 / 30|0.75 / 0.45|39%|

HEAD → 親 → Rust変更を含む比較先 → HEAD の順。比較先は第一親を辿った最新のRust変更コミットの親。Zedは親と同じなので1回だけ測定した。parsedは全言語の新規解析blob数。HEAD再訪は全件 cached=true、parsed=0。

|対象|親 ms|比較先|変更.rs|parsed|比較先 ms|再訪 ms|
|---|---:|---|---:|---:|---:|---:|
|Servo|25 / 33|672bd9fc20|1|2|128 / 123|17 / 16|
|Zellij|27 / 19|53cc56c6cc|2|2|264 / 236|15 / 12|
|Zed|558 / 540|d86112499f|21|21|558 / 540|9 / 12|
|coreutils|22 / 23|f2217d1d7f|2|2|118 / 151|8 / 15|
|Retis|22 / 13|e69471aa99|3|8|105 / 92|14 / 15|

## HEADの検索

通常 / zstd、単位ms。CLI起動と標準出力の回収を含む。各形式交互に3回ずつの中央値。修飾名はさらにキー間の中央値。単純名 new を含め計386通りの操作・キー・リポジトリの組で全6回の標準出力がバイト単位で一致した。

|対象|修飾名数|def|ref|def new|ref new|ref new 行数（重複除外）|
|---|---:|---:|---:|---:|---:|---:|
|Servo|37|11.6 / 12.0|12.2 / 14.2|10.71 / 11.24|19.53 / 20.49|9721|
|Zellij|40|11.0 / 10.8|11.5 / 12.0|11.07 / 11.28|25.25 / 24.69|12599|
|Zed|39|11.2 / 11.2|12.7 / 15.0|8.07 / 7.22|43.88 / 51.05|40656|
|coreutils|39|10.9 / 10.9|11.3 / 11.9|10.72 / 10.64|16.13 / 23.67|6055|
|Retis|33|11.1 / 11.3|11.9 / 11.9|10.66 / 13.60|12.01 / 11.37|375|

容量優先ならzstdが有効。初回構築の速度差は単発なので断定できない。大量出力の参照検索はZedで約7msの増加があった。

## 修飾名で拾えた行 / 構文上の候補行

別のTree-sitter走査で impl 内の関数を抽出し、同名の型とメソッドがある呼び出しを分類。各分類で候補行数の多い上位10キー（Retisのチェーンのみ3）を選び、同数なら辞書順。ファイルと行番号で照合した。定義は分類間でキーを重複排除した。

|対象|定義|Type::f()|self.f()|型注釈付き引数 x.f()|Type::g().f()|
|---|---:|---:|---:|---:|---:|
|Servo|32/53|2279/2929|695/742|426/516|195/237|
|Zellij|42/49|1885/3033|353/400|1069/1069|308/676|
|Zed|37/55|8407/10346|986/986|712/1331|904/1833|
|coreutils|40/54|2040/2074|181/181|90/98|109/112|
|Retis|33/33|134/134|29/29|34/34|7/9|

チェーンは先頭メソッドが Self または型名を返す定義があるもの。引数は単純な名前と型の照合。trait実装も含む。外部型への変換実装、同名別型、引数のシャドーイング、fixtureを区別せず、マクロ展開も行わない。たとえばZedの PathBuf::from 1,027行はローカルの変換実装を呼ぶとは限らない。従ってこの表は頻出構文の診断用で、全体の再現率や適合率を示さない。

## 具体例と対応優先度

1. **高優先でtrait実装の定義を扱う。** src/syntax/rust_scopes.rs は固有implに絞っている。Zedの crates/ui/src/components/label/label.rs:147 は impl LabelCommon for Label にある。Label::size は定義0/1、参照0/442。同じく App::theme は0/583で、crates/theme/src/theme.rs:153 の ActiveTheme 実装がある。Servoの components/script/dom/window/window.rs:1652 は WindowMethods 実装で、単純名 Document なら定義と1006行の参照が見つかる。まず具体型のtrait実装を定義候補に加え、固有メソッド優先、複数trait競合時の誤結合をテストする。外部型の From を一律に結び付けるのは避けたい。
2. **高優先で別ファイルの固有メソッドの戻り値を追う。** Zedの Buffer::with_language は1/126。crates/language/src/buffer.rs:977 の local は Self を返し、同ファイル6270行はヒット、crates/benchmarks/benches/editor_render.rs:400 は漏れる。Retisでも retis/src/core/probe/probe.rs:246 の Hook::from は Hook を返すが、retis/src/collect/collector/nft/nft.rs:219 の reuse_map が漏れる。まず一意な固有コンストラクタと1段のチェーンに絞って検証したい。
3. **次に変換と再エクスポートを検証する。** Zellijの default-plugins/about/src/main.rs:569 は Text::from(...).color_range(...)。後段は0/186。Text::color_range と ui_components::text::Text::color_range では定義が見つかるが、pub use text::* を経る ui_components::Text::color_range では見つからない。coreutilsの Metadata::rdev は0/8だが外部traitの解決が絡むため優先度を下げる。

同名の混入を確認した例では、Zedの crates/acp_tools/src/acp_tools.rs の447行 Icon::new と458行 Label::new は各クエリで相手方の行を返さなかった。誤検出の網羅調査には別途正解データが必要。

## 再測定

上記HEADに固定した空のクローンを用意し、リポジトリ直下で cargo build --release --bin committags --example rust_probe を実行する。各クローンで通常と --zstd の双方について index -j 6 --rev REV を上記順に実行後、以下で検索を照合する。

```sh
python3 benches/rust_five.py /path/to/{servo,zellij,zed,coreutils,retis}
```

[構築ログ](index.txt) の先頭列は0が通常、1がzstd。revの後は実時間ms、末尾は最大RSS KiBと容量bytes。[検索ログ](search.txt) の time は結果行数と通常・zstdのms、pool は選抜前のキー数と候補行数、score は一致数、候補数、最初の不一致行と一致行を示す。

## R1・R2 実装後の比較（v60）

同じ5つのHEADと候補選定手順で再測定した。既存のv59キャッシュとは解析キーが変わる。v60の新しい索引を構築後、通常とzstdの386通りの検索出力が一致し、386組の分類別スコアで一致行数の減少はなかった。キーごとの明細は[検索ログ](search-v60.txt)を参照。

|対象|定義|Type::f()|self.f()|型付き引数|チェーン|
|---|---:|---:|---:|---:|---:|
|Servo|36/53|2521/2929|742/742|495/516|195/237|
|Zellij|45/49|2455/3033|400/400|1069/1069|308/676|
|Zed|41/55|8407/10346|986/986|1276/1331|1775/1833|
|coreutils|41/54|2040/2074|181/181|98/98|109/112|
|Retis|33/33|134/134|29/29|34/34|9/9|

### R1 で拾えるようになった例

- Zed の Label::size が 0 → 442/442、Label::color が 0 → 257/257。App::theme は 0 → 564/583。後者は明示的にインポートした型に同じモジュールで宣言した trait を実装するケースで、定義は crates/theme/src/theme.rs:154。
- Servo の self.Document() は 0 → 47/47、Zellij の TerminalPane::set_should_render は 0 → 47/47。
- 同じファイルの同じ修飾名では固有メソッドを優先し、trait 実装が複数ある場合はその trait 候補を登録しない。Zellij の Text::from は複数の実装があり、Text::color_range のチェーンは依然 0/186。型引数に基づく trait 選択は行わない。

### R2 で拾えるようになった例

- Zed の Buffer::with_language が 1 → 91/126。crates/benchmarks/benches/editor_render.rs:400 を含む。残る35行には、インポート先を確定できない Buffer::local 呼び出しなどがある。
- Retis の Hook::reuse_map が 0 → 2/2。retis/src/collect/collector/nft/nft.rs:219 を含む。
- 短い Type::method 検索に限り、記録された戻り値と定義ファイルを照合し、ファイル配置からパッケージ名とモジュールを推定する。親モジュールでの公開も候補とするが、実際の pub use や Cargo 依存グラフは検証しない。差分で戻り値だけが変わる場合と旧版の再訪を両形式のテストで確認した。

### 誤検出と解釈

coreutils の Metadata::rdev は 0 → 8/8 だが、src/uu/cp/src/cp.rs:3253 の標準型 std::fs::Metadata と、検索に出る src/uucore/src/lib/features/safe_traversal.rs:1039 の独自型は異なる。Servo の DOMString::from も 242/242 だが定義は 1/11 で、検出されたのは compile-fail テストの同名型。これらを正しい型解決の増加とはみなせない。次の改善では、追加した標準型の既知の誤検出テストに加え、別クレートやテスト用の同名型も負例にする価値がある。

### v60 の性能

初回構築はテストと重ならないよう空の索引で再測定した。[構築ログ](index-v60.txt)の各値は通常 / zstd。容量の5件合計は通常で約1.05%、zstdで約0.53%増えた。速度は単発の測定で、特に Zed の zstd 初回は前回の3.68秒から4.75秒になった。所要時間の因果関係までは判断できない。

|対象|初回 秒|容量 MiB|修飾名 def ms|修飾名 ref ms|
|---|---:|---:|---:|---:|
|Servo|9.349 / 9.272|47.95 / 31.25|12.4 / 12.9|13.1 / 14.6|
|Zellij|2.231 / 2.105|8.02 / 4.08|11.0 / 11.3|11.6 / 12.0|
|Zed|4.151 / 4.752|19.36 / 10.02|11.1 / 11.8|13.2 / 14.9|
|coreutils|1.458 / 1.580|3.52 / 1.94|10.9 / 11.1|11.6 / 12.0|
|Retis|0.686 / 0.660|0.77 / 0.46|10.7 / 10.5|11.1 / 11.7|
