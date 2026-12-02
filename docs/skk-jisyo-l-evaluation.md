# SKK-JISYO.L 全件対応の初期検証

[Issue #257](https://github.com/pitapa79/DIY_IME/issues/257) の開始点は本体 main
`c02de033c09f81ae55ce121d5d3f8c98c52e2aa4`。Node 側の調査対象は
`0f5f0a8a2711cc8208b83a5329b94fb1ecf64f12`。Node 側の実証は
[DIY_IME_node #127](https://github.com/pitapa79/DIY_IME_node/issues/127) で扱う。

## 辞書の取得と確認

以下はリポジトリ外の検証用ディレクトリに取得して実行する PowerShell の例。
辞書は上流の GPL v2 以降の条件で提供されている。出典と条件は
[上流のライセンス説明](https://github.com/skk-dev/dict/blob/0a164e6b990c5eb5b59eb7d8789f08865dc2f644/committers.md)を参照。

```powershell
Invoke-WebRequest -Uri "https://raw.githubusercontent.com/skk-dev/dict/0a164e6b990c5eb5b59eb7d8789f08865dc2f644/SKK-JISYO.L" -OutFile "$env:TEMP/SKK-JISYO.L"
Get-FileHash "$env:TEMP/SKK-JISYO.L" -Algorithm SHA256
python scripts/probe-skk-index.py "$env:TEMP/SKK-JISYO.L"
```

原本の SHA-256 は `c791f578d1b4040fce282db29bc22b2cc7ea46f83e269fab2e0fa779e2967e40`。
EUC-JP を厳密にデコードし、送りあり 15,996 行、送りなし 159,795 行を確認した。
同じ見出しの複数行は原本順に結合した。索引を引き直し、175,789 種類の見出しで
240,299 件の候補本文と順序が取り込み時の列と一致した。6 件の文字列連結形式は
この原本に現れるデータ記法として処理した。照合は索引と取り込み結果の間で行った。
送り仮名の補完、数値プレースホルダの展開、IME 操作はこの照合の範囲外。

## 現行経路と試作の比較

| 項目 | 結果 |
| --- | --- |
| 原本 | 4,489,815 バイト。UTF-8 に変換すると 6,156,797 バイト |
| 現行 Node で使う TSV に全候補を展開 | 6,452,287 バイト、240,299 行 |
| 候補数 | 最大 239 件、64 件を超える見出しは 27 種類 |
| オフセット表と可変長レコードを使った試作索引 | 5,791,565 バイト、最大 18 回の二分探索、最大レコード 968 バイト |

最新 main の Windows Release Host と固定 Wasmtime 50.0.1 で、公式グラフを使った
小規模辞書の変換を 201 回確認した。以下は定常 200 回の nearest-rank。
区間は入力無効化の要求から Host の終端応答をポーリングで観測するまで。
同じ隔離環境で全件 TSV を読み込もうとすると、アクティブ化が
`resource-limit` で拒否され、既存セッションの識別子は維持された。

| 公式グラフの小規模辞書 | 時間 |
| --- | ---: |
| レビュー準備 | 322.40 ms |
| アクティブ化 | 119.52 ms |
| 初回変換 | 110.01 ms |
| 定常 P50 / P95 / P99 | 5.62 / 6.23 / 6.54 ms |

現行の原本 1 MiB、成果物 4 MiB、TSV 10,000 行の制約はそれぞれ独立している。
本体の保持予算には、索引のほかに変換結果と一時的な応答も計上される。

既存の範囲読取を使う候補では、Node が全件を検証して索引を生成し、Host が
許可された不変スナップショットを所有する。次の比較では、Node の準備時の
全件処理と打鍵時の範囲読取を分け、燃料、配送バイト数、保持資源を測る。
同じデータを使った正答照合、未一致、候補の多い見出し、取消・失効・旧版の
回収を確認してから、通常の IME 経路での性能を評価する。

## Windows の隔離 Worker と公式グラフでの試作検証

Node の実験用 Wasm producer は、取り込んだ索引の全件を検証してから Host へ送る。
consumer は既存 SDK の範囲読取で検索する。Windows AppContainer 内で、抽出した
51 入力の全候補と順序が原本の取り込み結果と一致した。最多の見出しの 239 候補、
未知語、空入力、NoOutput、起動前の取消を含む。全件索引の末尾の UTF-8 を壊すと、
producer は索引を返さずに終了した。

準備 Worker は 50M、100M、250M fuel の試行で準備に失敗し、500M の試行で
157.80 ms で成功した。検索側は 50M のまま全件成功。準備時の fuel 消費量そのものは
未計測。索引の全件準備に与える予算を入力ごとの予算と分けて試す根拠とする。

試作用の本体を標準の公式 IME グラフにつなぎ、辞書ノードの相対パスを
`skk-l.diydict` に指定した。現行の保持予算 8 MiB では最初の全件辞書の変換を
`busy` で拒否した。5,791,565 バイトの索引に加え、保持 Worker の応答作業領域
2 MiB と 1 実行あたりの結果領域 1 MiB を予約するため、最初の実行に最低
8,937,293 バイトが必要になる。専用の試験設定を 16 MiB にした比較では、6 種類の確定入力を
小規模辞書と全件辞書でそれぞれ初回 1 件、定常 204 件実行し、全候補と確定結果を確認した。
破損索引への切替が拒否され、既存セッションと正答も維持された。

| 項目 | 小規模辞書 | 全件辞書 |
| --- | ---: | ---: |
| レビュー準備 | 81.20 ms | 74.66 ms |
| アクティブ化 | 110.77 ms | 152.09 ms |
| 初回変換 | 106.68 ms | 123.45 ms |
| 定常 P50 / P95 / P99 | 5.13 / 6.12 / 6.26 ms | 5.92 / 6.68 / 7.01 ms |
| Host 最大ワーキングセット | 67.20 MiB | 71.46 MiB |
| 保持 Worker 最大ワーキングセット | 50.00 MiB | 51.59 MiB |
| 測定終了時点の保持バイト数 | 12,132 | 5,805,214 |

比較は保存済みのテスト許可を使用。変換は入力無効化の要求から Host の終端応答を
観測するまで。メモリ値は個々のプロセスの最大ワーキングセットで、二つの値が
同時に観測されたとは限らない。準備 Worker のメモリは未計測。
Windows TSF の試験はビルドできたが、テストウィンドウが前面を取得できず、
変換の検査に至る前にタイムアウトした。16 MiB の設定はこの比較専用。

試作を再構成するには、Node 側の `large-dictionary-probe` 付き companion を
別ディレクトリにビルドする。二つの SHA-256 を
`DIY_RANKED_DICTIONARY_PRODUCER_SHA256` と
`DIY_RANKED_DICTIONARY_CONSUMER_SHA256` に指定し、
本体の `diy-ime2-external-host` を `resource-integration-probe` 付きでビルドする。
検査用の公式ノードディレクトリに companion をそれぞれ
`ranked-dictionary-producer.wasm` と `ranked-dictionary-consumer.wasm` として置く。
辞書資源ディレクトリに `--index-output` で `skk-l.diydict` を生成し、同名を
公式グラフの `dictionary` ノードの `config.path` に指定する。
Host の試験設定では辞書ファイルと合計サイズを最大 8 MiB、保持予算を 16 MiB
にし、グラフの実行許可と辞書資源の許可を取得する。

TSF の試験ではビルド時に `DIY_RANKED_DICTIONARY_TEST_PATH=skk-l.diydict`
を指定して `diy-ime2-tsf` を `ranked-dictionary-probe` 付きでビルドし、
許可済み Host を指定して `interactive_app_converts_through_official_host`
と `interactive_app_enforces_protection` を実行する。

同じデータを UTF-16LE と 2 バイト区切りで表す場合、32 ビットのオフセット表を
含めて 4,711,944 バイトになる。現行の保持予算で結果領域 3 MiB を予約した後の
5 MiB に収まる。数値はサイズの算出で、UTF-16LE 版の準備・検索性能は未検証。
