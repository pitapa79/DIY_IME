# ローカル推論の実装（#310）

承認済みの[仕様](local-inference-proposal.md)に沿った実装の記録。第1〜4段階とEditorのモデル登録を実装した。第5段階（ノードリポジトリのZenzai型変換ノード #311）は後続。

## 構成

| 部品 | 場所 | 役割 |
| --- | --- | --- |
| 推論Worker | `crates/inference`（`diy-ime2-inference-worker`） | 固定DLLを照合して `llama.dll` を実行時に読み込み、`verify` / `generate` だけを枠付き通信で提供する |
| 固定の版 | `crates/inference/src/pinned.rs`、`scripts/fetch-llama-cpp.ps1` | llama.cpp 公式 `b13024`（CPU版）の zip と各DLLのSHA-256。取得スクリプトは表にあるDLLだけを置く |
| モデルの検査・登録 | `crates/inference/src/gguf.rs`、`registry.rs` | GGUFのメタデータだけを上限付きで読み、zenz設定との整合を確認。`<data>/models` に複製してSHA-256で記録 |
| 隔離起動 | `src/isolated_worker/inference.rs` | 能力ゼロのAppContainer、専用キャッシュ（Worker・固定DLL・モデルの複製）、明示した継承ハンドル、Job（プロセス1つ・メモリ上限）。一時停止で作成し、Job所属とAppContainerトークンを確認してから再開。終了はプロセスの終了待ちで確認 |
| Editorのモデル登録 | `editor/src/InferenceModels.tsx`、`editor/server/bridge.ts`、ノード管理の `modelList` / `modelRegister` / `modelRemove` | 「ノードの導入」画面の「推論モデル」欄。ファイルの中身だけを送り、場所や名前は送らない。登録はノード管理（Rust）が検査・複製・記録する |
| ノードからの呼び出し | `src/isolated_worker/adapter/inference.rs` | 能力 `inference.use`。束縛はホストの起動設定 `inference` で固定。同意 `inferenceUse` の対象に束縛名・モデルのSHA-256・設定・上限を含める |

## ノードからの使い方

マニフェストで宣言する。

```json
"capabilities": [{ "id": "inference.use", "binding": "zenz" }]
```

`execute` の応答で、ネットワークと同じ封筒を返す。束縛名がこのノードの推論の束縛なら推論として扱う（推論とネットワークで同じ束縛名は使えない）。

```json
{"apiVersion":1,"ok":true,"call":{"binding":"zenz","body":<要求JSONのバイト列>,"continuation":{...}}}
```

要求は次のどちらか。応答はネットワークと同じ形で再開（`method: "resume"`）の `response` に入る：`{"status":200,"body":<応答JSONのバイト列>}`。既存の service guest SDK（ノードリポジトリ）の再開処理をそのまま使える。

- `{"method":"verify","prompt":"…","candidate":"…"}` → `{"result":"verify","tokens":[{"piece","logprob","matched","expected"?}],"firstMismatch":n|null,"endLogprob":x}`
- `{"method":"generate","prompt":"…","prefix":"…","maxTokens":n}` → `{"result":"generate","text":"…","tokens":n,"ended":bool}`

zenz v3 のプロンプトは `U+EE00＋カタカナの読み＋U+EE01`（左文脈は前に `U+EE02＋文脈`）。BOSは推論Workerが付ける。

## ホストの起動設定

```json
"inference": {
  "bindings": { "zenz": { "model": "<登録済みモデルのSHA-256>", "threads": 4, "context": 512, "memoryBytes": 1073741824 } },
  "limits": { "maxCalls": 2, "maxRequestBytes": 4096, "maxContinuationBytes": 1024, "requestMs": 2000, "budgetMs": 10000 },
  "workspace": "…", "data": "…", "worker": "…", "runtime": "…"
}
```

インストール版のIMEでは、利用者の `settings.json` に `inference` の `bindings` と `limits` だけを書く。Worker・llama.cpp・作業フォルダーの場所はアプリの配置から決める（`bin/diy-ime2-inference-worker.exe`、`llama/`）。

## 期限・取消・失敗

- 1回の要求は `requestMs`、1回の実行の合計は `budgetMs`、回数は `maxCalls` まで。
- 取消・期限・同意の撤回は要求の前後で確認し、遅れて届いた結果は公開しない。
- 要求の期限切れ・通信異常では推論WorkerのJobごと終了し、次の呼び出しで新しく起動する。
- 推論を使うノードは、ネットワークを使うノードと同様に常駐Wasm（retained・S1）の対象外。

## 検査

- 単体：`cargo test -p diy-ime2-inference`、`cargo test -p diy-ime2-core --lib inference`
- CI：`pinned_runtime_loads_inside_the_isolation`（モデルなしで、固定DLLが隔離の中で読み込めることを確認）
- 実モデル（利用者のモデルが必要なので手元で実行。`DIY_IME_ZENZ_MODEL` に gguf を指定）
  - `cargo test -p diy-ime2-inference --test zenz -- --ignored`
  - `cargo test -p diy-ime2-core --lib isolated_worker::inference -- --include-ignored`
  - `node scripts/check-wasm-inference.mjs HOST PRODUCER WORKER DLL WASM RESOURCE_CONTRACT INFERENCE_WORKER LLAMA_RUNTIME`（Wasmノード→同意→隔離推論→再開の通し。開発PCで1回目約0.7秒、2回目以降約0.16秒）

## 残る課題

- `llama.dll` が必要とする Microsoft Visual C++ 再頒布可能パッケージ（MSVCP140 など）は同梱していない。入っていないPCでは推論Workerの読み込みが失敗し、推論は使えない（`inference-unavailable`）。同梱するか、導入を案内するかはメンテナーの判断事項。

## 配布

`scripts/build-windows-distribution.ps1 -LlamaRuntimeRoot target/tools/llama-b13024` で、`bin/diy-ime2-inference-worker.exe`、`llama/`（固定DLLだけ、ハッシュを照合）、`notices/llama.cpp-LICENSE.txt`（MIT、`distribution/third-party` に固定版の文面を収録）、`notices/LLVM-OpenMP-LICENSE.txt` を収録し、受領記録に `llamaCppRelease` を書く。`scripts/check-windows-distribution.mjs` は、収録した場合に同梱のWorkerが同梱のDLLで自己点検に通ることを確認する。CIは配布ビルドでこれを有効にする。
- Zenzai型変換ノード（#311、ノードリポジトリ）。
