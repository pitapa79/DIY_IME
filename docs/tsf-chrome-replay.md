# Chromeでの実キー再生とIME応答計測

CodexやClaudeはこの手順で、専用ChromeにWindowsのキーを送り、DIY_IMEが「ん」を一度だけ確定することを確認できます。WindowsのTSF、公式合成構成、実際の隔離Hostを通す開発用の試験です。

## 前提

- Windows x64、PowerShell 7 x64、Chrome、Git、リポジトリ指定のRustとNode.js。
- x64 Wasmtime C APIの `wasmtime.dll`。版と入手元は[既存のWindows実行環境の手順](security/wasm-external-host.md)と[Windows CI](../.github/workflows/security-regression.yml)で確認します。
- ログイン済みでロックされていない対話デスクトップ。リモート切断後も同じデスクトップが有効かは接続方法ごとに確認します。
- 長く保持できる信頼済みのクリーンなチェックアウト。試験プロファイルが登録されている間は、生成した試験構成、ビルド、Wasmtimeをその場所に保持します。

## LLMによる初回セットアップ

1. 対象コミットを確認し、通常のPowerShellでリポジトリのルートから準備します。`$wasmtimeDll` は、このPCで確認した `wasmtime.dll` の絶対パスです。

   ```powershell
   $setup = & ./scripts/ime-replay/Prepare.ps1 -WasmtimeDll $wasmtimeDll
   & ./scripts/ime-replay/Install.ps1 -Manifest $setup.manifest -ManifestSha256 $setup.sha256
   ```

   準備ではビルド、公式合成構成の生成、Host検査、SHA-256付きマニフェストの作成を行います。`Install.ps1` をオプションなしで呼ぶ段階は事前確認です。既存の段階A/Bの試験プロファイルと同じ識別子を使うため、既存登録を検出した場合はその登録を調べ、上書き前に止めます。

2. UACを表示する前に、対象コミット、配置先 `Program Files\DIY-IME-Local-Replay`、固定ビルドを常設登録することを利用者に伝え、承認できるという返答を待ちます。承認後、管理者として開いたPowerShell 7で、同じチェックアウトから次を実行します。`$manifest` と `$sha256` には手順1で控えた値を渡します。

   ```powershell
   & ./scripts/ime-replay/Install.ps1 -Manifest $manifest -ManifestSha256 $sha256 -Install
   ```

3. 通常のユーザー権限に戻り、現在のユーザーだけで試験用プロファイルを有効化し、状態を確認します。登録結果が不明な場合も、同じユーザーで状態を確認してから再実行を判断します。

   ```powershell
   $profileTool = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY-IME-Local-Replay/diy-ime2-tsf-test-profile.exe'
   & $profileTool enable
   & $profileTool status
   ```

   期待値は `registered=true enabled_for_current_user=true` です。同じビルドの通常の再生と計測は、この状態から管理者権限を使わずに行います。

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

固定ビルドを使い終わったら、その設定で開いた試験ウィンドウを閉じます。通常ユーザーで `& $profileTool disable` を実行してから、承認を得て管理者PowerShell 7で手順1のマニフェストとハッシュを使い `Install.ps1 -Manifest $manifest -ManifestSha256 $sha256 -Remove` を実行します。実行後に試験プロファイルが未登録であることを確認します。別のビルドは、新しいマニフェストを生成して同じ手順で登録します。

生成されたマニフェスト、`target/` の試験データ、出力ログは各PC内に保持します。GitHubに結果を共有する際は、絶対パス、ユーザー名、ホスト名、試験データを除いた結果を使います。
