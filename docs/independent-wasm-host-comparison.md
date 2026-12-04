# 独立Wasmの実Host比較

[本体 #290](https://github.com/pitapa79/DIY_IME/issues/290) の比較スクリプトを、[設計調査](independent-node-distribution-design.md) に沿って使う。必要な入力は、同じ本体コミットの Windows CI 配布フォルダー、[Node #135](https://github.com/pitapa79/DIY_IME_node/issues/135) の試験アーカイブ、Node CI の来歴と照合した `trial-index.json` の完全 SHA-256 となる。配布物の SHA-256 は GitHub の成果物記録とも照合する。

```powershell
& "$bundle/runtime/node.exe" scripts/compare-independent-wasm.mjs $bundle $trial $indexSha $output
```

スクリプトは共通・機能別・ノード別の同じ kind 集合を比較する。各構成と実行モードで新しい試験用カタログを作り、汎用Hostと現行Managerを用いる。初回準備と同一Hostの再準備、最初の入力、定常入力、論理結果と物理終了を区別し、各試行の成否と生の測定値を記録する。S0/S1で実行順を反転する。試験用データルートと合成辞書を使い、利用者のカタログや保存許可と独立して実行する。

- 任意引数はサンプル数、構成（`shared` / `pack` / `independent`）、モード（`s0` / `s1` / `both`）の順。P99の判断には既定の100試行以上を用い、少数試行の結果は接続検査として扱う。
- CPU時間とピークJobコミットは [Job計測](../scripts/measure-windows-benchmark-job.py) の `--command` に本体同梱Node.exe と比較スクリプトの引数を渡し、各構成・モードを別Jobで取得する。5分を超える測定では `--command-timeout 秒` を使う。時間切れや失敗した試行を測定成功に数えない。
- 汎用Host比較の公式固定パイプラインと永続コンパイルキャッシュはオフ。固定公式経路、大規模辞書、Editor、TSFの実文書、Windows配布起動は既存の製品回帰で別途検証する。Nodeの試作物を使った汎用Hostの結果だけから製品の安全性や性能を評価しない。
- 比較結果には、アーカイブの出自、各構成のフレーム容量とモジュール容量、Job集計、実配布ZIPの容量、Windows環境、未検証条件を添える。生成時間は試作スクリプトの記録を利用する。CI時間や製品配布全体の容量も確認してから技術方式を決める。
