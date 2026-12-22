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

   準備ではビルド、公式合成構成の生成、Host検査、SHA-256付きマニフェストの作成を行います。速さを測るときは `-Release` を付けて、配布版と同じ最適化ビルドにします（付けない場合はデバッグビルドで、応答時間は製品より大幅に遅くなります）。準備では公式モジュールのコンパイル済みコード `official-compiled.bin` も書き出し、マニフェストに含めます。登録時にこのファイルが管理者だけが書き込める版ディレクトリへ置かれ、Hostはそこにあるときだけ使います（ユーザーが書き換えられる場所では使いません）。事前確認の `operation` は、未登録なら `install`、この手順で登録済みなら `update`（`from` が現在の版）です。所有を確認できない登録や配置先が見つかった場合は停止し、[更新と解除](#更新と解除)を確認します。

2. Claudeは対象コミット、配置先 `Program Files\DIY-IME-Local-Replay\<版>`、固定ビルドを常設登録すること（更新なら現在の版から切り替えること）を利用者に伝え、**UACを表示する前に停止**します。利用者が承認できると返答したら、次の節の操作を行います。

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

初回登録と更新は同じ `$installLine` です。次を一度だけ実行します。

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

UACの取り消しや管理者処理の失敗後は、Claudeが通常権限で登録状態と配置先を確認します。更新は新しい版を配置して検証したあとで登録先を切り替えるため、失敗しても現在の版の登録は残ります。追加のUACが必要なら、再表示する前に利用者へ知らせます。

## 登録後の確認

Claudeは通常のユーザー権限に戻り、現在のユーザーでプロファイルを有効化して状態を確認します。

```powershell
$installRoot = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY-IME-Local-Replay'
$current = (Get-Content -LiteralPath (Join-Path $installRoot 'installation.json') -Raw | ConvertFrom-Json).current
$profileTool = Join-Path $installRoot "$current/diy-ime2-tsf-test-profile.exe"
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

値にはChromeの状態を確認するまでの観測時間が含まれます。各試行では専用Chromeを開き直します。Host内部の処理時間は別の計測が必要です。比較は同一PC・同一アプリ版・同一試験構成で行い、試行数と対象コミットを記録します。

### 文章の打鍵（`-Typing`）

同じChromeのまま、ローマ字の文章を1キーずつ打ち、Spaceで変換、Enterで確定する操作を `-Rounds` 回繰り返します。実際の文章入力に近い連続変換の応答を測ります。

```powershell
pwsh -NoProfile -File ./scripts/ime-replay/Invoke-ChromeReplay.ps1 -Typing
pwsh -NoProfile -File ./scripts/ime-replay/Invoke-ChromeReplay.ps1 -Typing -Text kousui -Rounds 10
```

- `-Text`: 打つローマ字（小文字 a〜z、1〜64文字）。既定は `kyouhaiitenkidesune`。
- `-Rounds`: 繰り返す回数（1〜50）。既定は5。
- `-Baseline` とは併用できません。

結果は `scenario=chrome-typing` で、`latencyMs` に次の値が出ます。分布は `n`・`p50`・`p95`・`p99`・`max`（ミリ秒）です。

| 項目 | 内容 |
| --- | --- |
| `firstKey` | 最初の1キーから未確定文字を確認するまで（Hostの起動を含む） |
| `keyToPreedit` | 最初の1キーを除く各キーから、未確定文字の更新を確認するまで |
| `browserKeyToUpdate` | ページ内で記録したキー入力から更新までの時間（観測の遅れを除いた参考値） |
| `spaceToChange` | Spaceから未確定表示が変換結果に変わるまで |
| `spaceUnchanged` | Spaceのあと期限内に表示が変わらなかった回数 |
| `enterToCommit` | Enterから確定を確認するまで |

`keys`・`spaces`・`enters` には回ごと・キーごとの生の値が残ります。各回の `spaces[].preview` で変換結果も確認できます。

1回目のSpaceは、アプリの起動直後に打つと、Hostの準備が終わるまで待つため遅くなります（このPCでは約0.3〜0.6秒）。準備が終わった後の値と分けて扱います。1キー目のあとに間をあけた場合の値と比べると、準備待ちかどうかを確かめられます。

## 更新と解除

各ビルドは `Program Files\DIY-IME-Local-Replay\<コミット先頭12桁>-<マニフェストSHA-256先頭8桁>` に配置され、`installation.json` が版ごとのファイルのハッシュと現在の版を記録します。

- **更新**: 新版の準備を通常権限で済ませ、事前確認が `update` を返すことを確かめてから、[承認後の管理者操作](#承認後の管理者操作)を初回登録と同じ `$installLine` で実行します。新しい版を配置・検証してからCOMの登録先を切り替えます。TSFのプロファイルはCLSIDだけを指すため、再登録や無効化は不要です。旧版のマニフェストも不要です。
- **再起動は不要**: 旧DLLを読み込み済みのアプリ（エクスプローラーなど常駐するものを含む）は、終了するまで旧版と、その隣の旧Hostを使い続けます。新しく起動したアプリから新版を読み込みます。読み込み中で削除できない旧版のディレクトリは残り、次の `-Install` か `-Remove` で削除されます。結果の `keptInUse` に残った版が表示されます。計測では、試験ごとに起動し直す専用Chromeが新版を読み込みます。
- **解除**: `$adminCommands = @('& {0} -Remove' -f (ConvertTo-PSLiteral $installer))` として管理者操作を実行します。プロファイルとカテゴリーを解除し、値の残っていない `HKLM\Software\Microsoft\CTF\TIP\{CLSID}` 配下の空キーを削除してから、COM登録と配置先を削除します。読み込み中の版は残り、`installation.json` に記録されます。
- 版ディレクトリ方式より前の配置（`installation.json` のない平らな配置）は、この手順では扱いません。登録時に使ったインストーラーとマニフェストで照合して片付けるか、利用者に現在の状態を報告します。手動でレジストリや配置先を削除しません。

## UACなしの更新（任意、PCごと）

PCの持ち主が開発用として許可した場合に限り、初回の管理者操作で試験用IMEと更新用タスクを登録すると、以後の更新はUACなしで行えます。タスクは既存の登録だけを更新します。エディターを含めて試験する場合は[Agent版の手順](ime-agent.md)を使います。

- **引き換えになること**: このユーザーとして動くプログラムが、ビルドを用意してタスクを起動できれば、試験用IMEを使うすべてのアプリ（管理者として動くアプリを含む）にDLLを読み込ませられます。実質的にUACの確認を一つ省くことになるので、持ち主の明示的な許可があるPCだけで使います。
- **登録**（UAC 1回）: [承認後の管理者操作](#承認後の管理者操作)で `$adminCommands = @('& {0}' -f (ConvertTo-PSLiteral (Resolve-Path ./scripts/ime-replay/Register-UpdateTask.ps1).Path))` として実行します。管理者だけが書き込める `Program Files\DIY-IME-Local-Replay-Updater` に、PowerShell、`Install.ps1`、`Invoke-UpdateRequest.ps1` の複製を置き、それを最高権限で実行するタスク `DIY-IME Replay Update` を現在のユーザーで登録します。タスクはチェックアウト内のファイルを実行しません。`Install.ps1` を変更したら、もう一度登録し直します。
- **更新**（通常権限）: 準備のあと `& ./scripts/ime-replay/Request-Update.ps1 -Manifest $setup.manifest -ManifestSha256 $setup.sha256` を実行します。要求は `%USERPROFILE%\.diy-ime-replay`（パッケージ化されたアプリからはAppDataが振り替えられるため、その外） を通して受け渡され、`Install.ps1 -Install` と同じ検証と結果になります。
- **解除**: タスクと複製は、管理者操作で `Register-UpdateTask.ps1 -Unregister` を実行すると削除されます。試験IME自体の解除は、これまでどおり `Install.ps1 -Remove` で行います。

生成されたマニフェスト、`target/` の試験データ、出力ログは各PC内に保持します。GitHubに結果を共有する際は、絶対パス、ユーザー名、ホスト名、試験データを除いた結果を使います。
