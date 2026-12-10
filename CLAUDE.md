# DIY_IME — Claudeの作業入口

ユーザーはリポジトリにアクセスできるClaudeへ「CLAUDE.mdを読んで、Issue #番号を開始して」と依頼できます。**現在の作業先は `pitapa79/DIY_IME` です。** 旧 `DIY_IME2` へ誤ってpushしないでください。

権限・承認・マージ条件は[開発ガバナンス v1.2](docs/development-governance.md)、エージェント共通ルールは[AGENTS.md](AGENTS.md)、具体的な並行作業は[docs/parallel-development.md](docs/parallel-development.md)を正本として参照します。このファイルはClaude向けの起動手順だけを定めます。

## Windowsでテスト用IMEを登録・計測する

利用者から登録・入れ替え・実アプリ計測を依頼されたら、[Chromeでの実キー再生とIME応答計測](docs/tsf-chrome-replay.md)に従って、準備から結果確認まで実行します。UACが必要な場合は、表示する前に予定している変更を知らせ、利用者の準備ができるまで待ちます。

## 1. Issueを確認する

```powershell
gh issue view <番号> --repo pitapa79/DIY_IME --comments
gh pr list --repo pitapa79/DIY_IME --state open
git remote -v
```

- Issueの承認済み仕様、受け入れ条件、依存、既存PR、担当者を確認します。Issueの存在だけで新機能の実装許可があると判断しないでください。
- 既存仕様内のBug/Documentation/Test、条件を満たすMaintenance/Performanceはガバナンスに従って自主着手できます。
- 利用者向け機能・体験、公開契約、許可される権限・隔離等の安全保証を変える場合は事前承認が必要です。既存保証を維持する隔離方式・Worker管理・権限検査などの内部技術判断はAIが担当し、必要な検証を行います。技術的不確実性は未検証のままマージせず、メンテナーに専門的な方式選択を丸投げしません。
- 旧DIY_IME2のIssue番号は新DIY_IMEのIssue番号ではありません。
- Node側の個別処理実装は別リポジトリ `DIY_IME2_node` の責務であり、本体へ戻さないでください。Node作業を依頼されたらNodeリポジトリ側の現行ルールを確認してください。

## 2. 作業場所を確定する

```powershell
git fetch origin main
git rev-parse origin/main
git worktree list
```

既存PRを再開する場合はその引継ぎSHAを優先します。新規タスクは現在のmainの完全SHAから専用のブランチとworktreeを用意し、開始記録をIssue/PRに残します。別担当の作業場所や未コミット変更を上書きしてはいけません。

## 3. 実装・検査・PR

- 担当範囲のみ実装し、正式な契約・セキュリティ境界を弱めないでください。依存変更が必要ならIssue/PRで分離します。
- 早い段階でDraft PRを作成し、変更、検査結果、残作業を記録します。
- Rust、Editor、Windows境界の必要な検査はガバナンスとAGENTS.mdに従います。
- 最新のPR差分を自己点検し、その結果と不確実性を記録してください。独立レビューは原則任意です。必要な場合は別Codexセッションなどの差分中心のレビューを利用できますが、Claudeや別モデルを必須としません。文書のみのCI例外はガバナンスに従います。
- **Level 1・2は**共通条件を満たす場合にAIマージ可能。Level 3は事前の仕様承認とマージ時のメンテナー承認が必要です。外部PRは自動マージしません。
- 中断する場合、HEAD SHA、成功/失敗した検査、未完了作業をPRに残してください。

既存の軽量Nodeキットや旧初期タスクの手順は、現在の本体への新Node追加の許可ではありません。
