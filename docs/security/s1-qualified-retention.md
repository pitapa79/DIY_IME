# S1: Host資格付きのNode別Worker保持（一般経路）

Issue [#109](https://github.com/pitapa79/DIY_IME/issues/109)（Goal B）の子タスク [#255](https://github.com/pitapa79/DIY_IME/issues/255)。正本の仕様は [安全性クラス別仕様 v1.0](wasm-execution-classes-v1.md)。この文書は実装した方式・維持する保証・緩和・適用制限を説明する。**S1の製品採用・既定有効化は含まない**（Level 3、別途承認）。

## 有効化と既定

- 通常Hostの信頼側設定 `s1Retention: {"maxWorkers": N}`（1〜64）でのみ有効になる。設定がなければOFFで、Hostのstatusも従来と同じ形になる。
- パッケージ、guest、Graph、環境変数、Editorからは選択できない。
- 固定公式経路（[固定公式経路の契約](official-retained-pipeline.md)、[通常Host接続](retained-host-integration.md)）とは別のOwnerで動く。その契約・選択条件・動作は変更しない。S1は固定公式経路が選ばれない計画にだけ適用する。

## Hostの資格（仕様§4）

Activateのたびに、承認済み計画の実Nodeを `adapter/s1.rs` が審査する。審査記録には、Host自身が捕捉・検証した次の値を結び付ける。記録はstatusの `s1.qualified` に出すが、権限トークンではなく、読み戻して使うこともない。

| 項目 | 内容 |
| --- | --- |
| コード | 捕捉したworker/dll/moduleのSHA-256（`runtime`、`moduleSha256`） |
| 実装 | 検証済みパッケージの実装identity（パッケージ、ランタイム、Node定義、資源/通信方針のハッシュ） |
| 定義 | kind、version |
| 設定 | 準備時にguestが検証した設定snapshotのハッシュ。未検証の設定は不適格 |
| 方針 | 有限のfuel、Wasm memory、walltime、termination grace |
| 能力 | v1では空のみ。ネットワーク・秘密・辞書・準備済み資源を持つNodeは不適格 |

- 不適格なNodeはS0のまま実行し、理由を `s1.refused` に記録する。理由は `unverified-package`、`network-capability`、`resource-capability`、`config-not-validated`、`policy`、`worker-capacity`、`host-policy` のいずれか。グラフ自体は拒否しない。
- 名前、公式という表示、`primitive` などの分類、外部から渡されたハッシュでは適格にしない。作者が公式でも第三者でも同じ規則を適用する。
- 計画・設定・権限・カタログが変わると、Activateで旧計画のOwnerを破棄して新しく審査する。旧資格を再利用・rollbackしない。

## Node別Worker

- 適格なNode 1個につき、Owner 1個、AppContainer Worker 1個（別プロセス、別profile、別Job）を持つ。同じWasmを使う複数のNodeでも、Worker・プロセスは共有しない。
- 呼出しごとに、Store/Instanceを新しく作る。既存の保持Worker driverと同じ方式。
- Ownerは同じ計画の新しいSessionでだけ動く。新しいOwnerのWorkerを起動するのは、旧計画のOwnerを破棄し、旧Workerの実終了・IO・ACL・profileの回収を待った後に限る。
- 寿命は有限。60秒アイドルで退役し、1 Workerあたり4096呼出し、1入力の期限、Worker全体の上限がある。退役したWorkerは、次の入力の兆候（入力の更新）か実際の変換で作り直す。
- 次の場合、Workerは物理的に終了する。
  - 取消・入力置換で、そのWorkerが現在の入力を持っていた場合
  - 保護
  - 権限失効
  - 計画の入れ替え
  - 配送世代の変更でスコープが古くなった場合
  - 異常終了
  - Session close
  
  終了の後は、元のprocess handleの終了とIO・ACL・profileの回収まで物理枠を保持する。S1では、待機中のWorkerが上記の理由で終わった場合、代わりのWorkerを入力を待たずに作り直す（1秒に1回まで）。代わりのWorkerは入力を持たない新しいプロセス。
- 会計
  - 1 Workerは物理枠1と返信作業域2×256 KiBを保持する。
  - Worker数は `maxWorkers`、物理枠−1、`maxRetainedBytes − maxActiveRuns × maxResultBytesPerRun` を返信作業域で割った数のうち、最小の値までとする。保持Workerが入力の受付を妨げないようにするため。
  - 上限を超えたNodeは `worker-capacity` としてS0で実行する。

## 維持する保証（仕様§3）

- 明示許可を越える能力は与えない。v1の適格Nodeは能力を持たない。
- 結果は、現在のCore CompletionPermitを通して公開する。公開前に、Session、計画、RunKey、配送世代、Node、設定を照合する。古い入力・別Sessionの結果は公開しない。guestの成功申告をHostの検証の代わりにしない。
- fuel、Wasm memory、walltime、出力上限、物理枠、待ち枠は従来と同じ。保持寿命を使って予算を回避できない。
- 元Workerのprocess handle、Job、IO、ACL、profile、予約を実終了まで追跡する。Coreの完了やguestの応答を終了の証明にしない。
- Core処理をWorkerへ移さない。Graph、Packet、guest API v1、SDK、公開APIは変更しない。

## 緩和すること（仕様§2のS1列）

- 正常な入力のたびにプロセスを終了することは保証しない。
- 過去の入力は、Store破棄後もWorkerプロセスの割当領域などに残り得る。完全消去は保証しない。
- 上の2点は同じNodeのWorker内に限る。Node間のOS隔離（別AppContainer・別プロセス）は維持する。

## S0への移行と再実行

次の場合、その呼出しをS0の単回Workerで実行し直す。

- Workerの起動・準備待ちに失敗した
- 返信が上限を超えた
- `busy`
- 残りの寿命が一段分に足りない

公開前なので、二重公開は起きない。v1では能力を持たないNodeだけを適格にしているため、入力Packetから出力を作る以外の副作用がなく、再実行で外部の副作用が重複しない。能力を持つNodeへS1を広げる場合は、この移行条件を再設計する（仕様§4の「失敗した呼出しを自動的に再実行する許可ではない」）。

## 保護・入力先の境界

- Hostの保護（`protection`）で、全S1 Workerを実終了させ、予約を回収する。解除後も旧資格は復活しない。
- 文書・入力先の境界は、Hostの公開時の照合（Session、計画、入力revision、配送世代）まで。実TSF入力先への誤配送防止は、この変更では検証していない（[#49](https://github.com/pitapa79/DIY_IME/issues/49) の範囲）。

## 検査と測定

- 実Host検査 `scripts/check-s1-host.mjs`（Windows CIの `check-wasm-v3.ps1` に組込み）
  - 既定OFF
  - 20 Nodeの資格と別プロセス
  - 計画入替時の旧Worker実終了
  - 分岐・合流と未実行Node
  - 能力・上限による不適格
  - 取消後の復旧
  - 保護・失効での全回収
- 測定 `scripts/measure-s1-host.mjs`: 同じバイナリでS1とS0を交互に測る。測定結果は [measurements/s1-host-2026-12-02.json](measurements/s1-host-2026-12-02.json) と、下の「測定結果」。
- 長時間運用 `scripts/soak-s1-host.mjs`: 結果は下の「長時間運用」。
