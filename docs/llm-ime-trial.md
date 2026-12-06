# 別のPCでLLM変換のIMEを試す（試験版）

[#309](https://github.com/pitapa79/DIY_IME/issues/309) の試用手順。ローカルLLM（zenz）によるZenzai型変換を、Windowsの入力方式として使う。打った文章はPCの外へ送らない。開発中の試験版なので、大事な文書での利用は避ける。

## 用意するもの

- Windows 10/11（x64）。CPUだけで動く（GPU不要）。メモリ8GB以上を推奨。
- 試用パッケージ（`DIY_IME-LLM-trial.zip`）。中身はアプリ本体（`DIY_IME`）、実験ノード（`llm\text.zenzai-convert.diynode`）、変換グラフの例（`llm\zenzai-ime-graph.json`）。
- zenzモデル：Hugging Face の `Miwa-Keita/zenz-v3-small-gguf` の `ggml-model-Q5_K_M.gguf`（約72MB、CC-BY-SA 4.0）。各自で入手する。
- Microsoft Visual C++ 再頒布可能パッケージ（2015-2022、x64）。多くのPCには入っている。LLM変換が動かないときは、Microsoftの公式サイトから導入する。

## 1. 展開とIMEの登録（管理者で1回）

1. zipを消さない場所に展開する（例：`C:\DIY_IME`。以下この場所で説明）。
2. 「Windows PowerShell」を「管理者として実行」で開き、次を実行する。
   ```powershell
   Set-ExecutionPolicy -Scope Process Bypass
   & 'C:\DIY_IME\ime\Install-DIYIME.ps1'
   ```
3. 詳しくは `C:\DIY_IME\ime\README.txt`。解除は同じ場所の `Uninstall-DIYIME.ps1`。

## 2. ノードとモデルの導入（エディター）

1. `C:\DIY_IME\DIY_IME2.exe` を起動する。初回は公式ノードの準備に少し時間がかかる。
2. 「ノードの導入」を開き、`C:\DIY_IME\llm\text.zenzai-convert.diynode` を選んで「確認して一括導入」。
3. 同じ画面の「推論モデル」で、入手した `.gguf` を選び、覚え書き（入手元・ライセンス）を書いて「モデルを登録」。
4. 登録したモデルの「LLM変換に使う」を押す。
5. 画面の「アプリを終了」で終了し、もう一度 `DIY_IME2.exe` を起動する（LLM変換の設定を読み込むため）。

## 3. 変換グラフの準備と同意

1. 右側の「グラフ JSON」に `C:\DIY_IME\llm\zenzai-ime-graph.json` の中身を貼り付け、「JSON を適用」。読み → ひらがな → LLM変換 → IME出力 のグラフになる。
2. 「実行Hostに接続」→「グラフを確認」。
3. 「このグラフに許可する操作」の項目（実行、入力、**このPCの中だけで推論**）をすべて選び、「選択した操作の許可を保存」。IMEは保存した許可だけを使う。
4. 「このグラフへ切替」→ 入力に `kyouhaiitenkidesune` と入れて「承認済みグラフを実行」。`今日はいい天気ですね` が出れば準備完了（初回はモデルの読み込みで1〜2秒かかる）。
5. 上部の「IME構成」を開き、「IME用に保存」。

## 4. IMEで使う

1. Win + Space で「DIY IME Stage A (test)」を選ぶ。すでに選んでいた場合は、いったん別の入力方式に切り替えてから選び直す（構成は選び直したときに読み込まれる）。
2. メモ帳などで `kyouhaiitenkidesune` と打ち、Space で変換、Enter で確定。
3. 変換は辞書を使わず、モデルが読みから直接作る。1回目はモデルの読み込みで少し待つ。2回目以降は1秒未満の見込み。

## うまくいかないとき

- **変換されない・読みのまま**：Visual C++ 再頒布可能パッケージを入れ、IMEを選び直す。エディターで「承認済みグラフを実行」が成功するかを先に確かめる。
- **IMEの一覧に出ない**：管理者で `Install-DIYIME.ps1` を実行したかを確認する。
- **既定の変換に戻したい**：エディターの「IME構成」で「既定に戻す」。LLM変換をやめるには「推論モデル」の「使うのをやめる」。
- 設定とデータは `%LOCALAPPDATA%\DIY_IME2` にある。

## 現在の制限

- 入力中の表示は打ったローマ字のまま。変換候補はモデルの結果1つ（下書きを与えた場合は下書きも並ぶ）。
- 辞書の下書きを使う構成、文節ごとの候補、学習は未対応。
- 実験ノード `text.zenzai-convert` は正式採用前（[DIY_IME_node#141](https://github.com/pitapa79/DIY_IME_node/pull/141)）。
