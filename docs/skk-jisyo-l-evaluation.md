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
本体の保持予算が 8 MiB であっても、同時に所有する版やその他の保持資源の会計は
別途確認が必要。試作は Python のメモリ内検索であり、実行時のメモリ使用量や
範囲読取 IPC を含む遅延は未計測。Windows TSF 上の変換も未計測。

既存の範囲読取を使う候補では、Node が全件を検証して索引を生成し、Host が
許可された不変スナップショットを所有する。次の比較では、Node の準備時の
全件処理と打鍵時の範囲読取を分け、燃料、配送バイト数、保持資源を測る。
同じデータを使った正答照合、未一致、候補の多い見出し、取消・失効・旧版の
回収を確認してから、通常の IME 経路での性能を評価する。
