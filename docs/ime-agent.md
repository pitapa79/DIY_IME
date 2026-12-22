# 人間用 MSI と DIY IME Agent

[人間用の導入と入力手順](../README.md#自分で入力を試す)は README にあります。ここでは、コーディングエージェントが開発版を繰り返し更新するための手順を説明します。Agent だけでも使えます。両方を導入した場合は、Windows キー + スペースで入力方式を切り替えます。

| 項目 | 人間用 | Agent |
|---|---|---|
| 入力方式 | DIY IME (Developer) | DIY IME Agent |
| Program Files 配下 | DIY IME Developer | DIY-IME-Local-Replay |
| LocalAppData 配下 | DIY_IME2 | DIY_IME_Agent |
| エディターの既定ポート | 5175 | 5176 |
| 更新 | MSI | 登録済みの更新タスク |

同じ Windows アカウントでのデータの分離は保存場所によるものです。同じユーザーで動く任意のプログラムによるアクセスを遮断する仕組みではありません。両方で外部の同じファイルを指定すれば、そのファイルは共有されます。

## 導入済みの Agent を使う

リポジトリ直下で通常権限の PowerShell 7 x64 を使います。

| やりたいこと | コマンド |
|---|---|
| 登録状態と現在の版を確認する | `./scripts/ime-agent.ps1 status` |
| Agent 用のエディターを開く | `./scripts/ime-agent.ps1 editor` |
| 新しい配布物を検査する | `./scripts/ime-agent.ps1 verify -Bundle $bundle` |
| 検査した版に更新する | `./scripts/ime-agent.ps1 update -Bundle $bundle` |
| 直前の版に戻す | `./scripts/ime-agent.ps1 rollback` |

`$bundle` には、Agent 用の `bundle-manifest.json` が入った展開済みフォルダーのパスを指定します。`status` で `registered` と `agent` が両方とも `true` なら導入済みです。`version` が現在の版、`previous` が切り戻し先です。`previous` が `null` の場合はまだ切り戻せません。

## 初回セットアップ

Agent は旧 Local Replay と同じテスト用 TSF 登録を使います。両方を同時には登録できません。通常権限の PowerShell 7 x64 で `./scripts/ime-agent.ps1 status` を実行します。registered が true で agent が false の場合は、所有者に説明して[旧試験版の解除](tsf-chrome-replay.md#更新と解除)を先に行います。人間用 MSI はそのまま残します。

[配布版のビルド環境](security/windows-application-distribution.md)で、通常権限で次を実行します。出力先は毎回新しいディレクトリにします。コミット番号はビルド元の記録なので、再現試験にはクリーンなチェックアウトを使います。ローカル推論を試す場合は配布版と同じ -LlamaRuntimeRoot も渡します。

```powershell
$bundle = Join-Path $PWD "target/agent-$([guid]::NewGuid().ToString('N'))"
./scripts/build-windows-distribution.ps1 -IncludeAgentIme -SourceCommit (git rev-parse HEAD) -OutputDirectory $bundle -NodeRuntimeRoot $nodeRoot -WasmtimeRoot $wasmtimeRoot
```

**所有者が許可した専用の開発 PC に限定します。** 更新タスクは現在のユーザーが用意した試験 DLL を管理者権限で配置します。このユーザーとして動く別のプログラムも更新を要求でき、管理者アプリにも DLL が読み込まれる危険があります。ハッシュは破損検査用で、提供者を認証しません。信頼できないビルドや PR には使いません。

変更内容を伝え、所有者が UAC に応じられると確認してから、同じユーザーの管理者 PowerShell 7 でリポジトリ直下から次を実行します。別のシェルでは $bundle に上の出力先の絶対パスを設定し直します。

```powershell
./scripts/ime-agent.ps1 install -Bundle $bundle -AcceptUnattendedUpdates
```

## 導入前の検査

通常権限で `./scripts/ime-agent.ps1 verify -Bundle $bundle` を実行すると、登録を変更せずに構成とハッシュを検査できます。旧 Replay の解除前にも実行できます。status の updateTask が Unknown のときはタスクを照会できていません。

MSVC がない開発 PC では、Agent ビルドに限り `-AgentDesktopBundle` と `-DesktopManifestSha256` を併用できます。信頼済みの展開済み配布物と、その bundle-manifest.json の既知の SHA-256 を指定します。元コミットがローカルにあり、デスクトップ部分のソースと同梱通知が一致する場合に限り、ウィンドウ用実行ファイルと通知を再利用します。画面・サーバーと IME はビルドし直します。

## 通常権限での試験

- `./scripts/ime-agent.ps1 editor` で専用エディターを開き、グラフや必要な権限を設定します。人間用の許可は流用しません。
- 次のビルドを作り、`./scripts/ime-agent.ps1 update -Bundle $bundle` で入れ替えます。タスクが無効ならエラーで停止し、自動昇格しません。更新の無人化はノードの再同意を省略しません。
- `./scripts/ime-agent.ps1 status` で登録・コミット・版を確認します。読み込み済みアプリは開き直します。実キー計測は[専用 Chrome での手順](tsf-chrome-replay.md)に従います。Agent では保存したグラフが使われるため、計測前に入力と期待結果を確認します。
- `./scripts/ime-agent.ps1 rollback` で直前の本体に戻します。データはそのままです。
- 試験用のエディターと IME を使用するアプリを閉じてから `./scripts/ime-agent.ps1 reset` でデータを別名に退避できます。更新後に行うと初期状態から試験できます。`./scripts/ime-agent.ps1 restore -Snapshot <previousSnapshot>` は退避したフォルダーを元に戻し、現在のデータも別名で残します。退避先も秘密情報を含み得るため公開しません。エクスプローラーなど閉じられないアプリが Agent を使っている場合は、別の入力方式に切り替えると解放されます。使用中なら、データを変えずに、使っているアプリ名を示して停止します。

## 管理者による保守

- `disable-updates` でタスクを解除します。タスク登録に失敗した場合や更新スクリプトの変更時は `enable-updates -AcceptUnattendedUpdates` で再登録します。
- `uninstall` はタスクと Agent の登録を解除します。利用者データと退避したフォルダーは残ります。
- 旧更新タスクのフォルダー直下に独自のバックアップなどがある場合は、タスクの再登録・解除時にフォルダー全体を同じ親フォルダー内の `.saved-<識別子>` 付きの名前に退避します。退避したスクリプトは自動実行されません。

## 受け入れ検査

`./scripts/check-ime-agent.ps1` は登録を変更しない検査です。実機では MSI と Agent を両順序で導入し、別々のグラフを保存して切り替え、Agent の連続更新と切り戻し、MSI 更新、片方の削除ごとに他方の登録・データ・変換が維持されることを確認します。タスク解除後の更新拒否、UAC の回数、実行中の旧版、更新失敗後の復旧も確認します。
