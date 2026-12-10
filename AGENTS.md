# DIY_IME AI開発エージェント向けルール

この文書はCodex・Claudeなどに適用する。**開発権限・承認・マージ条件の正本は[開発ガバナンス v1.2](docs/development-governance.md)**、人間とAIに共通の参加手順は[CONTRIBUTING.md](CONTRIBUTING.md)とする。相違があれば、権限を拡大する解釈を採用せず、メンテナーに確認する。

現在の本体は `pitapa79/DIY_IME`。旧 `DIY_IME2` のIssueやコミットは過去の記録であり、新リポジトリへの着手許可ではない。

## Repository routing / リポジトリ選択

- 現行の開発正本は本体 `pitapa79/DIY_IME`、処理Node `pitapa79/DIY_IME_node`。新規Issue・PR・コード変更は責務に応じてこの2件へ行う。
- `DIY_IME2`、`DIY_IME2_node`、`DIY_IME-private-backup`、`DIY_IME_prototype` は通常の新規開発先ではない。明示指示がない限り書き込まない。
- GitHubへの書き込み前に owner/name、対象の公開状態、README/移行記録、Issueの所属リポジトリを確認する。旧Issue番号を現行番号として流用しない。矛盾があれば書き込みを止めて確認する。
- 歴史的な参照・成果物の来歴は維持する。公開先への転記は非公開情報を除外してから行う。

## 開始時

**[現在の開発方針](docs/current-development-plan.md)** を最初に確認し、担当・着手範囲・凍結・停止点を遵守する。恒久的なガバナンスの自主着手権限は、凍結中の独立作業の再開を認めない。CodexのIME化と高速化の並行作業は現在の開発方針（#210）に従う。メンテナーの明示指示に従う。

1. 現在のリポジトリ・ブランチ・対象Issue・PR・依存作業を確認する。
2. [設計思想](docs/design-philosophy.md)、担当に関係する契約、[Windows IME化計画](docs/windows-ime-roadmap.md)、セキュリティ文書を確認する。
3. 新規作業では現在のmainの完全SHA、目的、受け入れ条件、対象外、担当worktreeを明示する。再開時は既存PRの引継ぎを確認する。
4. 既存仕様のBug、Documentation、Test、条件を満たすMaintenance/Performance、既存の保証を維持するInternal Engineering/Security Implementationは自主着手できる。利用者体験・新機能・公開契約・許可される権限・安全保証の変更は承認なしに開始しない。
5. Issueの起票自体を実装の承認と混同しない。

## 作業

- 原則 `1 Issue = 1専用ブランチ/worktree = 1 PR`。他担当のフォルダー・プロセス・未コミット差分には触れない。
- 本体はCore、system、Host/Worker/broker、権限、Windows/TSF、Editor、配布。外部処理Nodeは別リポジトリ `DIY_IME_node` 側が担当する。処理Nodeを本体へ戻さない。
- Node側SDKは固定snapshot。API変更は本体で仕様承認・契約・検査を整えてから別PRで反映する。
- `tests/support` や合成Hostは検査用で、製品Nodeではない。正式fixture、v1 ABI、既存Graph/Packetをテスト都合で弱めない。
- 変換に関わる処理・指定（どの処理を通すか、結果をどこへ出すか等）は[設計思想 9](docs/design-philosophy.md)に従いノードで表す。**グラフの外に専用画面や設定項目を追加する前に、ノードで表せないか確認する。** 表せない場合は理由を示し、メンテナーに確認する。システムノードの中身は本体に組み込む。
- 文章候補の `Text / Sequence / Choice` は、将来の全IMEデータ型への制限ではない。
- 実行Hostの隔離、明示許可、取消、物理的な終了確認、秘密情報・入力の保護を維持する。**同じ安全保証を保つ内部実装方式の変更はLevel 2以下**。許可される権限・保護水準・利用者への保証の変更はLevel 3。
- 無関係な機能をついでに実装しない。利用者体験・公開契約・保証が未決定なら選択肢と利用者側への影響を示して決定を待つ。**内部の設計・アルゴリズム・安全技術の選択はAIが調査・検証して決める。** 技術的な安全性を実証できなければ保留し、技術的な二択をメンテナーに丸投げしない。

## Windowsでの試験IMEと実アプリ計測

試験用IMEの登録・入れ替え、Chromeでのキー再生と応答計測を頼まれたら、[Chromeでの実キー再生とIME応答計測](docs/tsf-chrome-replay.md)に従う。UACが必要な操作は、表示する前に変更内容を利用者へ伝え、準備ができたと言われるまで待つ。同じPCを複数のエージェントが使う場合は、入れ替えや打鍵の前に担当表へ記録し、同時に行わない。

## 検査・レビュー・マージ

- [ガバナンスのLevel 1/2/3](docs/development-governance.md#5-変更レベルとマージ権限)を適用し、最も高い影響レベルで扱う。
- **Level 1・2は**必要なCI・検査の成功、最新差分の自己点検、仕様・安全性の維持などの共通条件を満たせばAIがマージできる。実行・ビルド・テスト・配布に影響しない純粋な文書PRは[ガバナンスの文書例外](docs/development-governance.md#文書のみの変更に対する検査レビュー例外)によりCIを省略できる。
- **Level 3**は仕様の事前承認とマージ時のメンテナー承認が必要。外部PRも自動マージしない。変更の分類に迷う場合は高いレベルとする。
- 独立レビューは原則任意。実装AIが確信できない場合、安全上の重大な懸念がある場合、メンテナーが要求した場合などに追加する。別Codexセッションでもよく、Claudeの利用を前提としない。要求済みレビューが未完了ならマージしない。自己点検を独立レビューと呼ばない。
- Rust変更は原則 `cargo test --locked`、`cargo fmt --all -- --check`、`cargo clippy --locked --all-targets -- -D warnings`。UI/bridgeはCLI buildおよび `editor/` のnpm test/build。Windows境界は実Windows検査を追加。
- CI未起動・タイムアウト・請求拒否・スキップは成功ではない。ローカル検査とCI合格を区別する。純粋な文書変更でCIを省略した場合も、成功したとは報告しない。
- PRに変更、Issue、開始/HEAD SHA、検査、自己点検、未検証、互換性・安全性、必要に応じた独立レビューを記録する。最終PRのみ `Closes #番号`、途中は `Refs #番号`。
- 中断時はPRへ残作業・テスト・引継ぎSHAを残す。担当外PRを勝手にマージしない。

## 禁止する自己承認

AIは自分の権限、承認条件、マージ条件、CI安全ゲート、ライセンス、公開範囲、第三者コードの取込条件を無断で変更・マージしてはならない。ルール改定はLevel 3。公開設定・旧リポジトリのArchiveは明示指示がある場合のみ。
