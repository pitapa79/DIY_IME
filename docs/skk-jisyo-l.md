# SKK-JISYO.L を使う

Windows 配布版の公式辞書グラフに、取得・変換した SKK-JISYO.L 全件を指定できます。
SKK-JISYO.L は上流の GPL v2 以降で提供されています。配布物には変換ツールが入っています。
辞書と変換済み索引はローカルで用意します。 [上流の利用条件](https://github.com/skk-dev/dict/blob/0a164e6b990c5eb5b59eb7d8789f08865dc2f644/committers.md)

## 取得と変換

配布アプリを一度起動して閉じます。配布物のルートから PowerShell で実行します。
Python 3 を使用します。索引は約 4.71 MB です。

```powershell
$source = Join-Path $env:TEMP 'SKK-JISYO.L'
$dictionary = Join-Path $env:LOCALAPPDATA 'DIY_IME2/dictionaries/skk-l.diydict'
Invoke-WebRequest -Uri 'https://raw.githubusercontent.com/skk-dev/dict/0a164e6b990c5eb5b59eb7d8789f08865dc2f644/SKK-JISYO.L' -OutFile $source
Get-FileHash -Algorithm SHA256 $source
python tools/import-skk-dictionary.py $source --index-output $dictionary
```

固定原本の SHA-256 は `c791f578d1b4040fce282db29bc22b2cc7ea46f83e269fab2e0fa779e2967e40` です。
変換スクリプトは 175,789 種類の見出しと 240,299 件の候補について順序と内容を照合します。
既に同名の索引がある場合は、別名の出力を指定してください。

## アプリで有効にする

`%LOCALAPPDATA%\DIY_IME2\settings.json` に以下を追加し、アプリを再起動します。
既存の設定項目がある場合は、同じ JSON オブジェクトに項目を追加してください。

```json
{
  "rankedDictionary": "skk-l.diydict"
}
```

アプリで実行 Host に接続し、サンプル「公式辞書で変換」を開きます。辞書ノードの
`config.path` に指定した相対パスが入ります。「グラフを確認」で対象辞書と入力経路を
確認して許可し、「このグラフへ切替」を押します。`kou` の辞書ノード出力で
239 件の候補を照合できます。設定項目を外してアプリを再起動すると、
公式辞書サンプルは既定の `dictionary.tsv` を使用します。

Windows TSF の既存の Stage B 設定を使う場合は、`ime-execution.json` の
`packageManager.dictionaryBindings.dictionary` に同じ `rankedDictionary` 項目を追加します。
辞書はその binding の `root` に置き、同じ Host 設定で公式グラフの実行と辞書の
読み取りを事前に許可してください。TSF は起動時にその設定を読み、保存済みの許可を使います。
同名の辞書を更新した場合は、新しい計画の準備と切替を行います。

索引は完全一致検索用です。送りありの見出しや数値プレースホルダを含む見出しも取り込みます。
送り仮名の組み立てや数値置換は、SKK 入力方式の機能です。
