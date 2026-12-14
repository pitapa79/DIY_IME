# 辞書集合で完全一致検索を試す

[#385](https://github.com/pitapa79/DIY_IME/issues/385) の実験用構成。[集合宣言](dictionary-set-declarations.md) と[実行例](../tests/contracts/dictionary_set_search.json)を使用する。外部実行の Editor と Windows Host が対象。既存の単一ファイル検索、個別検索と Choice の組み合わせはそのまま使える。

## 準備

[Node 側 #148](https://github.com/pitapa79/DIY_IME_node/pull/148) の独立ゲストは標準同梱されない。開発用に試す場合、信頼できるソースを確認し、次の例でパッケージを作る。既定の公式バンドルには追加しない。PowerShell 7 で本体ルートから実行する。隣の DIY_IME_node は [確認した版](https://github.com/pitapa79/DIY_IME_node/tree/f25a391ace2da33504423108ef3747ba47af3bd6/wasm/dictionary-exact-merge) とし、Rust の wasm32-unknown-unknown ターゲットを使用する。

```powershell
cargo build --locked --bin diy-ime2-node-package
$guest = Resolve-Path ../DIY_IME_node/wasm/dictionary-exact-merge
cargo build --manifest-path "$guest/Cargo.toml" --locked --release --target wasm32-unknown-unknown --target-dir target/set-guest
$wasm = Resolve-Path target/set-guest/wasm32-unknown-unknown/release/dictionary_exact_merge.wasm
node "$guest/check.mjs" $wasm
if ($LASTEXITCODE) { throw "guest check failed" }
$spec = Get-Content tests/contracts/dictionary_set_merge_manifest.json -Raw | ConvertFrom-Json
$spec | Add-Member -NotePropertyName moduleSha256 -NotePropertyValue (Get-FileHash $wasm -Algorithm SHA256).Hash.ToLowerInvariant()
$spec | ConvertTo-Json -Depth 12 | Set-Content target/set-guest/manifest.json -Encoding utf8NoBOM
./target/debug/diy-ime2-node-package.exe pack target/set-guest/manifest.json $wasm target/set-guest/merge.diynode
```

1. Editor で上記パッケージを確認して導入する。公式のローマ字変換と完全一致検索も必要。統合ゲストの要求能力は空であることを確認する。
2. 読み取り対象の辞書フォルダーに UTF-8 の G.tsv と S.tsv を準備する。1行目は両方とも reading、surface、weight のタブ区切り。G に「こうすい・香水・1」、S に「こうすい・香水・8」「こうすい・降水・5」を各行タブ区切りで保存する。
3. 実行例を読み込む。手動で作る場合、同じ読み出力を各完全一致検索の in へ接続し、各検索で「辞書入力だけ追加」を選ぶ。各検索の out を統合ゲストの a から順に一つずつつなぐ。集合を追加したグラフで統合ゲストの「集合入力を追加」を押し、集合または選択の out をその dictionary につなぐ。辞書数と検索数を一致させる。辞書数の異なる組へ切り替えるときは検索の分岐数も変更する。
4. 計画を準備し、検索ごとに実行・入力経路・ファイルの許可を確認する。切替後に kousui を入力し merge.out を見る。香水、降水の順で香水の点数は 1。辞書の順を逆にして再準備すると香水の点数は 8。sora なら「そら」1件。

## 実行契約

- Graph v3 で experimental.dictionary-exact-merge@1 の宣言入力 dictionary を使うとき、対応する text.dictionary-exact@1 の各 dictionary 入力も明示する。各分岐に個別の資源線・設定を重ねない。すべて同じ読み出力を受け、各結果の出力先は統合入力一つに限定する。集合から単一辞書検索への直接接続は拒否する。
- Host は集合の順から a〜d に対応する検索の path と統合側の count を導出する。許可は従来どおり各公式検索パッケージ単位で照合する。統合側に辞書やパスは渡さず、追加能力を持つパッケージを拒否する。導入したゲストの真正性・動作は名前だけでは保証されない。導入元、ダイジェスト、実行とデータ経路を確認する。
- 各ファイルは既存の取得上限と版管理に従う。全検索の許可と準備が揃うまで切り替えない。更新は再準備し、撤回時は計画単位で無効にする。検索失敗、入力不足、不整合から一部だけの候補を出さない。全入力が NoOutput なら NoOutput。
- 1〜4辞書の行順を保ち、同一表記は先着の点数を保持する。辞書間の再順位付けは行わない。全不一致だけ原文1件を返す。重複除去後の先頭64件で出力を打ち切り、後続の入力異常も検査する。SDK、ABI、既存の権限を変更しない。形態素の混合探索、学習、アプリ識別は対象外。

## 検査と実測

通常のテストは共有 JSON で構造と接続を確認する。実ゲストとの統合テストは自分で検査した上記パッケージを DIYIME_SET_GUEST 環境変数に絶対パスで指定して editor の tests/resources-real.test.ts を実行する。テスト内の一時 Host で実験パッケージの実行を許可するため、未確認のファイルを指定しない。標準 CI は別リポジトリのゲストを取得しない。

2026-12-15 JST、実 Windows のデバッグ版 Editor ブリッジと外部 Host、独立ゲスト 65025d6。各条件で新規 Host を開き、同一の合成読みを順次投入した。単一は G のみを直接検索、複数は G と S と統合ゲスト。各辞書に「こうすい」1行と互いに異なる読みの補助行を入れた。準備は審査・テスト許可・有効化を含む。初回、2回目、続く100回の分位点は入力要求から終端結果と物理終了を確認するまでの時間。10 ms 間隔の照会を含む。時間の単位は ms。

|各辞書の行数|辞書数|Host開始|準備|初回|2回目|p50|p95|p99|Hostピーク MiB|準備IPC B|102回のIPC B|
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
|2|1|71|332|578|127|136|284|388|82.0|4160|574770|
|2|2|59|513|612|219|225|444|724|82.0|7375|782886|
|9000|1|61|441|190|133|130|186|313|82.0|4160|546075|
|9000|2|67|450|227|216|217|231|250|81.9|7375|698993|

9,000行×2の初回測定は52回目で両検索がエラーになり中断。部分結果なし。単独再試行は2回とも102件成功し、表は最後の試行。最初の失敗原因は未特定。OS キャッシュは消去していない。ピークは Host の PeakWorkingSet64、IPC はブリッジと Host 間の標準入出力の合計。Worker のメモリ・内部通信、TSF の実打鍵や画面表示、配布版の速度は未測定。性能目標への適合や連続稼働の保証には使えない。
