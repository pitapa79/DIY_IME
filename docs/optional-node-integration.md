# 任意配布ノードの導入（正規表現2件とLLM変換）

任意配布は `experimental.text-regex-search`（検索）、`experimental.text-regex-replace`（置換）、`text.zenzai-convert`（ローカルLLMによる変換、[#311](https://github.com/pitapa79/DIY_IME/issues/311)）の3件。LLM変換はメンテナーが2026-12-12に任意配布を承認した。権限を求めるのはLLM変換だけで、求めるのは「このPCの中だけで推論」（`inference.use`、束縛 `zenz`）の1つ。使い方は[LLM変換の試用手順](llm-ime-trial.md)。任意配布だったほかの6件は、[#292](https://github.com/pitapa79/DIY_IME/issues/292) の判断により [#326](https://github.com/pitapa79/DIY_IME/issues/326) で標準同梱に移した。

[本体 #281](https://github.com/pitapa79/DIY_IME/issues/281) と [Node #130](https://github.com/pitapa79/DIY_IME_node/issues/130) で用意した任意導入の手順。[#288](https://github.com/pitapa79/DIY_IME/issues/288) からは、標準同梱54件と同じ Node リリース（DIY_IME_node `4552e04`、[Actions run 48947588681](https://github.com/pitapa79/DIY_IME_node/actions/runs/48947588681)）にあるノード別パッケージを使う。3件はそれぞれ自分だけの Wasm を持つ。1件を導入・更新しても、ほかのパッケージとその許可は変わらない。出自、索引、receipt、各パッケージと Wasm、許諾文のハッシュは [pin.json](../distribution/optional/pin.json) に固定している。

以前の共通 Wasm 版（`0.1.0+g40bcd1f…`）を導入済みの場合、自動では置き換わらない。同梱に移した6件は Editor の「同梱ノードの新しい版があります」から、正規表現の2件は新しいパッケージを「ノードの導入」で選んで更新する。更新した後、そのノードを使う流れの許可を確認し直す。

## Editor と IME で使う

1. 成果物を展開し、Editor 下部の「ノードの導入」から必要な `.diynode` を選択する。検証結果を確認し、「確認して一括導入」を押す。
2. グラフに導入したノードを追加し、入出力を接続して設定する。例えば「実行時テキスト入力 → ローマ字からひらがな → 正規表現の置換」を接続し、置換ノードの `pattern` を `かな`、`replacement` を `カナ` にする。
3. Editor の実行確認で対象の入力と設定を確認し、IME でも使う場合は許可を保存する。すべての許可を保存すると、Editor は IME が使えるように実行Hostとの接続を切る。IMEプロファイルのテキスト出力に末尾ノードの `out` を指定し、プロファイルを保存する。次に起動した段階CのTSFで `kana` を入力し、変換で `カナ`、確定後にも `カナ` が入ることを確認する。

導入と実行の確認は別の操作。実装の実行許可と、設定を含む入力の流れへの許可を確認する。パッケージ更新や設定変更で対象が変わったときは、新しい内容を確認して許可する。任意配布は標準同梱54件と別に提供する。

## 固定成果物の照合と Windows 検査

```powershell
gh run download 48947588681 --repo pitapa79/DIY_IME_node --name node-releases-4552e0456d202e04439c9eff53af7bd99ccbb71f --name optional-nodes-4552e0456d202e04439c9eff53af7bd99ccbb71f --dir target/node-4552e045
node scripts/verify-optional-node-packages.mjs target/node-4552e045
node scripts/check-windows-distribution.mjs target/windows-app --optional-nodes target/node-4552e045
```

3件の `.diynode` は `node-releases-…/node-releases/` にある。許諾文は同じコミットの `optional-nodes-…/notices/` を使う（依存の版は同じ Cargo.lock）。同じ成果物の `optional.wasm` と、それを共有するパッケージは使わない。

Windows 配布の生成は[既存の手順](security/windows-application-distribution.md)を使う。通常の配布検査に `--optional-nodes` を付けると、専用のテストユーザーデータに3件を導入し、カタログ・実Wasm定義・実行許可、破損・旧パッケージ版・未対応のノード版・設定変更・保護入力・取消と終了回収を確認する。同梱54件のインストール済みエントリも比較する。

`DIY_IME_TSF_SAVED_PROFILE_PROBE` に `cargo test --locked -p diy-ime2-tsf --lib --no-run` のバイナリを指定すると、同じプロファイルを段階CのTSFブリッジで読み、保存した許可、取り消した許可、既定IMEへの復帰を確認する。実際のWindows文書で未確定表示と確定を確認する場合は、対話可能なデスクトップで `DIY_IME_TSF_SAVED_PROFILE_INTERACTIVE_PROBE` に `cargo test --locked -p diy-ime2-tsf --test stage_a --no-run` のバイナリも指定する。両方の実行有無は検査結果に出力する。

Actions の元成果物は保存期限がある。[Node側の再生成手順](https://github.com/pitapa79/DIY_IME_node/blob/4552e0456d202e04439c9eff53af7bd99ccbb71f/docs/independent-node-releases.md)で固定SHAから同じ索引・Wasm・パッケージを再生成し、公開したハッシュと比較できる。
