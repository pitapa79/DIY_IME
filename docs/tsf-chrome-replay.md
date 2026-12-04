# Chromeでの実キー再生とIME応答計測

CodexやClaudeはこの手順で、専用ChromeにWindowsのキーを送り、DIY_IMEが「ん」を一度だけ確定することを確認できます。WindowsのTSF、公式合成構成、実際の隔離Hostを通す開発用の試験です。

## 前提

- Windows x64、PowerShell 7 x64、Chrome、Git、リポジトリ指定のRustとNode.js。
- x64 Wasmtime C APIの `wasmtime.dll`。版と入手元は[既存のWindows実行環境の手順](security/wasm-external-host.md)と[Windows CI](../.github/workflows/security-regression.yml)で確認します。
- ログイン済みでロックされていない対話デスクトップ。リモート切断後も同じデスクトップが有効かは接続方法ごとに確認します。
- 長く保持できる信頼済みのクリーンなチェックアウト。試験プロファイルが登録されている間は、生成した試験構成、ビルド、Wasmtimeをその場所に保持します。

## Claudeに依頼する

> この文書に沿って、対象コミットの準備、テストIMEの登録または更新、Chromeのキー再生と計測まで担当してください。UACを表示する前に、現在の登録と変更する内容を私に伝え、私が承認できると返答するまで待ってください。承認後は、実行環境で可能ならClaudeが管理者PowerShellを起動してコマンドを実行してください。最後に登録状態と試験結果を報告してください。

この文書と `scripts/ime-replay/` を含む対象コミットのチェックアウトを使います。mainにまだ含まれていなければ、[PR #236](https://github.com/pitapa79/DIY_IME/pull/236)のブランチを使用します。計測結果とともに、実際にビルドしたコミットを控えます。

## 初回登録の準備

1. Claudeは通常のPowerShell 7から、クリーンなチェックアウトのルートで準備と事前確認を実行します。`$wasmtimeDll` は、そのPCで確認した `wasmtime.dll` の絶対パスです。

   ```powershell
   $setup = & ./scripts/ime-replay/Prepare.ps1 -WasmtimeDll $wasmtimeDll
   $installer = (Resolve-Path -LiteralPath ./scripts/ime-replay/Install.ps1).Path
   & $installer -Manifest $setup.manifest -ManifestSha256 $setup.sha256
   ```

   準備ではビルド、公式合成構成の生成、Host検査、SHA-256付きマニフェストの作成を行います。事前確認で既存の段階A/B用プロファイルや配置先が見つかった場合は、[更新と解除](#更新と解除)の手順に進みます。

2. Claudeは対象コミット、配置先 `Program Files\DIY-IME-Local-Replay`、固定ビルドを常設登録することを利用者に伝え、**UACを表示する前に停止**します。利用者が承認できると返答したら、次の節の操作を行います。

## 承認後の管理者操作

Claudeがローカルでプロセスを起動できる場合、通常権限のPowerShellで実行内容を組み立て、承認後に `Start-Process -Verb RunAs` で管理者PowerShell 7を一度起動します。利用者はWindowsのUACだけを承認します。Claudeの実行環境が管理者プロセスの起動を扱えない場合は、Claudeがパスとハッシュを埋めたコマンドを提示し、それを利用者が一度開いた管理者PowerShell 7で実行します。

```powershell
function ConvertTo-PSLiteral([string]$Value) {
    "'" + $Value.Replace("'", "''") + "'"
}

$installLine = '& {0} -Manifest {1} -ManifestSha256 {2} -Install' -f (
    ConvertTo-PSLiteral $installer
), (ConvertTo-PSLiteral $setup.manifest), (ConvertTo-PSLiteral $setup.sha256)
$adminCommands = @($installLine)
```

入れ替え時は、[更新と解除](#更新と解除)のコマンドで `$adminCommands` を「旧版の解除、新版の登録」の順に組み立ててから、次を一度だけ実行します。

```powershell
$adminScript = (@('$ErrorActionPreference = "Stop"') + $adminCommands) -join [Environment]::NewLine
$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($adminScript))
$admin = Start-Process -FilePath (Join-Path $PSHOME 'pwsh.exe') -Verb RunAs -Wait -PassThru -ArgumentList @(
    '-NoProfile', '-NonInteractive', '-EncodedCommand', $encoded
)
if ($admin.ExitCode -ne 0) {
    throw "管理者処理が終了コード $($admin.ExitCode) を返しました。通常権限で登録状態を確認してください。"
}
```

UACの取り消しや管理者処理の失敗後は、Claudeが通常権限で登録状態と配置先を確認します。入れ替えの承認待ちで旧版を無効にしたあと、UACが取り消されて旧版の登録が残っていると確認できた場合は、通常権限で旧版を再度有効化します。入れ替え中に旧版の解除が失敗した場合は、同じ管理者処理内で新版の登録に進みません。追加のUACが必要なら、再表示する前に利用者へ知らせます。

## 登録後の確認

Claudeは通常のユーザー権限に戻り、現在のユーザーでプロファイルを有効化して状態を確認します。

```powershell
$profileTool = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY-IME-Local-Replay/diy-ime2-tsf-test-profile.exe'
& $profileTool status
& $profileTool enable
if ($LASTEXITCODE -ne 0) { throw '試験用IMEを有効化できませんでした。' }
& $profileTool status
```

期待値は `registered=true enabled_for_current_user=true` です。Claudeは続けて再生と計測を行い、「ん」が一度だけ確定して元のIMEが復元されたことを報告します。同じ登録済みビルドの再生と計測は通常権限で行えます。

## 再生と計測

```powershell
pwsh -NoProfile -File ./scripts/ime-replay/Invoke-ChromeReplay.ps1
pwsh -NoProfile -File ./scripts/ime-replay/Invoke-ChromeReplay.ps1 -Measure
```

Chromeが標準のインストール先にない場合は `-ChromePath` で指定します。実行はログイン中の対話セッションで1件ずつ行い、キーを送る間は試験ウィンドウを前面に保ちます。スクリプトは専用の一時Chromeプロファイルとローカル試験ページを開き、試験用IMEを選びます。登録したDLLの読み込みとフォーカスを確認してから `SendInput` でキーの押下・解放を送り、Chromeのループバック接続で試験欄の状態を読み取ります。終了時に元のIMEを復元し、専用の試験ウィンドウを閉じます。

成功時は `scenario=chrome-n-space-enter`、`status=passed`、`value=ん`、`commits=1` が出ます。`-Measure` では `latencyMs` に次の3区間を追加します。

| 項目 | 観測する変化 |
| --- | --- |
| `nToPreedit` | `n` を送ってから未確定文字を確認するまで |
| `spaceToReading` | Spaceを送ってから未確定の「ん」を確認するまで |
| `enterToCommit` | Enterを送ってから「ん」が一度確定したことを確認するまで |

値にはChromeの状態を確認するまでの観測時間が含まれます。各試行では専用Chromeを開き直します。Host内部の処理時間や、同一ウィンドウで連続変換したときの時間は別の計測が必要です。比較は同一PC・同一アプリ版・同一試験構成で行い、試行数と対象コミットを記録します。

## 更新と解除

1. Claudeは新版の準備を通常権限で済ませ、旧版のインストーラー、マニフェスト、控えたSHA-256を特定します。新版の事前確認が既存登録で止まった場合は、対象がこの試験用の常設登録であることを確認します。旧版の記録を特定できない場合は解除前に停止します。
2. Claudeは、旧版と新版のコミット、旧版を解除すること、新版を同じ管理者PowerShellで登録することを伝え、**UACを表示する前に停止**します。承認後、試験専用ウィンドウを閉じ、[登録後の確認](#登録後の確認)と同じ配置先から `$profileTool` を取得し、通常権限で `& $profileTool disable` を実行します。失敗した場合は管理者処理に進む前に原因を確認します。
3. 旧版の手順に対応するインストーラーを使います。旧版が `-ManifestSha256` を受け取る場合、`$oldInstaller`、`$oldManifest`、`$oldSha256` に実際の値を入れ、[承認後の管理者操作](#承認後の管理者操作)の `$installLine` を作ったあとに以下を実行します。

   ```powershell
   $removeLine = '& {0} -Manifest {1} -ManifestSha256 {2} -Remove' -f (
       ConvertTo-PSLiteral $oldInstaller
   ), (ConvertTo-PSLiteral $oldManifest), (ConvertTo-PSLiteral $oldSha256)
   $adminCommands = @($removeLine, $installLine)
   ```

   公開版より前のローカル試作を入れていた場合は、その試作の登録時に使ったマニフェストと削除機能を持つローカルインストーラーを使います。ローカル版が `-ManifestSha256` を受け取らない場合は、Claudeが旧マニフェストのSHA-256と配置ファイルを照合し、旧版の呼び出しだけ `-Manifest ... -Remove` とします。ファイルを特定できない場合は手動でレジストリや配置先を削除せず、利用者に現在の状態を報告します。

4. [承認後の管理者操作](#承認後の管理者操作)の管理者PowerShell起動コマンドを一度実行し、通常権限に戻って[登録後の確認](#登録後の確認)を行います。解除だけの場合は `$adminCommands = @($removeLine)` とし、試験プロファイルが未登録になったことを確認します。

生成されたマニフェスト、`target/` の試験データ、出力ログは各PC内に保持します。GitHubに結果を共有する際は、絶対パス、ユーザー名、ホスト名、試験データを除いた結果を使います。
