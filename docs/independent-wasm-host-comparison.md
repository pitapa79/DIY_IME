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

## 接続検査の結果

本体配布は `e6a1b6c1b682de37a71ca121934a31daeb8292a3`、試作の Wasm は `122a126420336bdf263115d1fe303d6f28b28aa7`。両方の取得ZIPをGitHub公表のSHA-256で確認した。試作は [Node CI #47299326959](https://github.com/pitapa79/DIY_IME_node/actions/runs/47299326959) の [成果物](https://github.com/pitapa79/DIY_IME_node/actions/runs/47299326959/artifacts/15823694623)（ZIP `555083dd439f1094e96bfa71e3cb24b52e21fccc3119c54d0e82fdc97dc7973f`）を使用した。

初回の実Managerは `package-definition` で拒否した。JavaScriptでの再直列化が `text.select-candidates` の `0.0` を `0` に変えていた。同じCIの公式・任意パッケージから元マニフェストを取得し、各試作Wasmのバイトと来歴を維持したままマニフェストのWasmハッシュだけを置換した。再フレーム後の索引SHA-256は `5a40d2e5ef112790a41653720a9220269d4a5a86eb28b2dfd9c2529b2b5a0175`。生成側の修正は [Node #138](https://github.com/pitapa79/DIY_IME_node/issues/138) と [PR #139](https://github.com/pitapa79/DIY_IME_node/pull/139) に記録した。

| 構成 | distinct Wasm bytes | DIY2NODE 全10件の bytes | 試作ビルド時間の合計 |
| --- | ---: | ---: | ---: |
| 共通 | 2,516,695 | 25,175,021 | 39.4 s |
| 3パック | 2,645,682 | 8,382,323 | 23.4 s |
| ノード別 | 5,531,925 | 5,539,996 | 79.1 s |

時間はNode CIの1回の試行で、共通版は初回依存ビルドを含む。容量はWasm実体とフレームを別々に集計した。製品ZIPの圧縮後容量は後続検査で測る。

本体は3構成のS0/S1でローマ字・カナ幅・分岐・非選択分岐・小規模辞書を各2回（初回・定常1回）、計60回すべて期待どおりに実行した。全構成で破損パッケージを拒否し、S0の辞書グラフは取消・保護入力・失効に伴って旧結果を拒否し、実行所有者を回収した。ノード別の更新では、本体が同一版の変更を確認なしで拒否し、明示更新と追加後も無関係なフレーム・許可IDを維持した。更新対象の旧許可では実行を開始できなかった。

接続検査は長時間測定や製品回帰の合格を表さない。固定公式経路、大規模辞書、Editor/TSFの実文書、および配布構成変更後の動作は別途証拠を集める。

修正後の [Node CI #47303937869 の成果物](https://github.com/pitapa79/DIY_IME_node/actions/runs/47303937869/artifacts/15826177930) はZIP `23eb0af97a77d10a714de7dd5194a6ebb1c1b00b12a7f4374381f58e59f03788`、索引 `8d7e414e18608ed420a7c7b58f1ec959d279132e02452b61d47548e493b61282`。ソース `7aaa170e5a630d6cfc85874e1d124bb2d728a6cb` からの全18 Wasm、およびソースコミット表記以外の全34マニフェストは、上記の再フレーム版と同一だった。
