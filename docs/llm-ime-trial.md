# 別のPCでLLM変換のIMEを試す（試験版）

[#309](https://github.com/pitapa79/DIY_IME/issues/309) の試用手順。ローカルLLM（zenz）によるZenzai型変換を、Windowsの入力方式として使う。打った文章はPCの外へ送らない。開発中の試験版なので、大事な文書での利用は避ける。

## 用意するもの

- Windows 10/11（x64）。CPUだけで動く（GPU不要）。メモリ8GB以上を推奨。
- 開発用インストーラー `DIY_IME_Developer_x64.msi`（[#306](https://github.com/pitapa79/DIY_IME/issues/306)）。CIの成果物 `windows-developer-installer-<コミット>` に入っている。LLM変換の部品（推論Workerと固定版のllama.cpp）も含む。
- 任意配布ノード `text.zenzai-convert.diynode`。ほかの任意配布ノードと同じ Node リリースにあり、ハッシュを [pin.json](../distribution/optional/pin.json) に固定している（[任意配布ノードの導入](optional-node-integration.md)）。
- 変換グラフの例 [`docs/examples/llm-zenzai-ime-graph.json`](examples/llm-zenzai-ime-graph.json)。
- zenzモデル：Hugging Face の `Miwa-Keita/zenz-v3-small-gguf` の `ggml-model-Q5_K_M.gguf`（約72MB、CC-BY-SA 4.0）。各自で入手する。
- Microsoft Visual C++ 再頒布可能パッケージ（2015-2022、x64）。多くのPCには入っている。LLM変換が動かないときは、Microsoftの公式サイトから導入する。

## 1. インストール（管理者の確認が1回）

1. `DIY_IME_Developer_x64.msi` を開いてインストールする。ユーザーアカウント制御（UAC）の確認が出る。
2. 入力方式に「DIY IME (Developer)」が追加される。スタートメニューに「DIY IME Developer Editor」ができる。
3. 新しい版への更新は、新しいMSIを開くだけでよい。IMEを使っている最中でもサインアウトは不要（[#320](https://github.com/pitapa79/DIY_IME/issues/320)）。更新前から開いていたアプリは、開き直すまで変換しない。
4. 解除は Windows の「インストールされているアプリ」から「DIY IME (Developer)」をアンインストールする。

## 2. ノードとモデルの導入（エディター）

1. スタートメニューの「DIY IME Developer Editor」を起動する。初回は公式ノードの準備に少し時間がかかる。
2. 「ノードの導入」を開き、`text.zenzai-convert.diynode` を選んで「確認して一括導入」。
3. 同じ画面の「推論モデル」で、入手した `.gguf` を選び、覚え書き（入手元・ライセンス）を書いて「モデルを登録」。
4. 登録したモデルの「LLM変換に使う」を押す。
5. 画面の「アプリを終了」で終了し、もう一度エディターを起動する（LLM変換の設定を読み込むため）。

## 3. 変換グラフの準備と同意

1. 右側の「グラフ JSON」に `llm-zenzai-ime-graph.json` の中身を貼り付け、「JSON を適用」。読み → ひらがな → LLM変換 → IME出力 のグラフになる。
2. 上部の「IMEで使う」を押す。このグラフに必要な許可（ノードを動かす、**このPCの中でLLMを使う**）がまとめて表示される。
3. 内容を確かめて「許可してIMEで使う」。許可とIMEの設定が一度に保存される。IMEは保存した許可だけを使う。
4. （任意）エディターの中で試すときは、「実行Hostに接続」→「グラフを確認」→「このグラフへ切替」→ 入力に `kyouhaiitenkidesune` と入れて「承認済みグラフを実行」。`今日はいい天気ですね` が出れば準備完了（初回はモデルの読み込みで1〜2秒かかる）。

MSIで更新すると、プログラムが変わるため保存した許可は未許可に戻る。更新後にエディターを開くと「IMEの変換に許可の確認が必要です」と表示されるので、「確認する」から許可し直す（やり直すまでIMEは変換せず、打った文字をそのまま入れる）。

## 4. IMEで使う

1. Win + Space で「DIY IME (Developer)」を選ぶ。すでに選んでいた場合は、いったん別の入力方式に切り替えてから選び直す（構成は選び直したときに読み込まれる）。
2. メモ帳などで `kyouhaiitenkidesune` と打ち、Space で変換、Enter で確定。
3. 変換は辞書を使わず、モデルが読みから直接作る。1回目はモデルの読み込みで少し待つ。2回目以降は1秒未満の見込み。

## うまくいかないとき

- **変換されない・読みのまま**：MSIで更新した直後なら、「IMEで使う」で許可し直す。Visual C++ 再頒布可能パッケージを入れ、IMEを選び直す。エディターで「承認済みグラフを実行」が成功するかを先に確かめる。
- **IMEの一覧に出ない**：「設定」→「時刻と言語」→「言語と地域」→「日本語」の「言語のオプション」で、キーボードに「DIY IME (Developer)」を追加する。
- **既定の変換に戻したい**：エディターの「IMEで使う」で「最初の構成に戻す」。LLM変換をやめるには「推論モデル」の「使うのをやめる」。
- 設定とデータは `%LOCALAPPDATA%\DIY_IME2` にある。

## 開発者向けの確認

IMEの登録には触れず、一時データフォルダーで、IMEが使う経路（公式ノードの準備→ノード導入→モデル登録→LLM選択→同意の保存→新しい `--installed-ime` Host での変換）を確かめる。

```powershell
$env:DIY_IME_ZENZ_MODEL = 'C:\path\to\zenz-v3-small-Q5_K_M.gguf'
node scripts/check-llm-ime-trial.mjs 'C:\Program Files\DIY IME Developer\versions\<版>' 'C:\path\to\text.zenzai-convert.diynode'
```

## 現在の制限

- 入力中の表示は打ったローマ字のまま。変換候補はモデルの結果1つ（下書きを与えた場合は下書きも並ぶ）。
- 辞書の下書きを使う構成、文節ごとの候補、学習は未対応。
- `text.zenzai-convert` は任意配布で、標準同梱ではない（[#311](https://github.com/pitapa79/DIY_IME/issues/311)）。
