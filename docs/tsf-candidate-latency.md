# プロセス内TSFの候補表示計測

Windows x64の通常権限で、[専用テスト](../crates/tsf/tests/support/latency.rs)の文書に `ITfKeystrokeMgr` で `KOUSUI`、Space、Enter を21回渡す。初回と、同じプロセスで続けて変換する20回を分けて測る。前面にテストウィンドウが出るので、終了まで入力やフォーカス移動を控える。マシンのIME登録の更新やUACは不要。

## 準備

リポジトリ指定のRustとNode.jsを用意し、ルートでPowerShell 7 x64を使う。共有PCの利用は[担当表](https://github.com/pitapa79/DIY_IME/issues/213)で調整する。信頼できるビルドと専用の合成構成だけを使い、日常利用の辞書や権限ファイルは指定しない。

[公式の合成構成](../scripts/check-official-bootstrap.mjs)を用意済みなら、対応するHostの実行ファイルと構成ファイルの絶対パスをそれぞれ `DIY_IME_TEST_HOST` と `DIY_IME_TEST_HOST_CONFIG` に設定し、計測へ進む。新規作成時は `$WasmtimeDll` に[指定のx64版DLL](security/wasm-external-host.md)の絶対パスを設定し、次を実行する。

```powershell
cargo build --locked --release --bin diy-ime2-node-manager --bin diy-ime2-external-host --bin diy-ime2-wasm-worker
if ($LASTEXITCODE) { throw 'Build failed' }
$bin = Join-Path (cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).target_directory 'release'
$env:DIY_IME_TEST_HOST = Join-Path $bin 'diy-ime2-external-host.exe'
$output = @(node scripts/check-official-bootstrap.mjs --stage-b-fixture `
    (Join-Path $bin 'diy-ime2-node-manager.exe') $env:DIY_IME_TEST_HOST `
    (Join-Path $bin 'diy-ime2-wasm-worker.exe') $WasmtimeDll `
    (Resolve-Path distribution/official).Path (Resolve-Path tests/contracts/execution_control.json).Path)
if ($LASTEXITCODE) { throw 'Fixture setup failed' }
$prefix = 'Stage B Host configuration: '
$paths = @($output | Where-Object { $_.StartsWith($prefix) })
if ($paths.Count -ne 1) { throw 'Expected exactly one synthetic configuration' }
$env:DIY_IME_TEST_HOST_CONFIG = $paths[0].Substring($prefix.Length)
```

構成の作成時には合成辞書の検証用権限がその専用ディレクトリに保存される。同じ組み合わせの再計測ではこの構成を再利用できる。ビルドや構成、コンパイル済みコードのキャッシュ条件が異なる結果は区別する。

## 計測

```powershell
cargo test --locked --release -p diy-ime2-tsf --test stage_a -- --ignored --exact interactive_app_measures_candidate_latency --nocapture
```

- `space_callback_us` はSpaceの `TestKeyDown` 開始から `KeyDown` 復帰までのマイクロ秒数。
- `space_to_shown_us` は同じ開始点から、対象文書の候補一覧が `IsShown` を返すまでのマイクロ秒数。Windowsのメッセージ到着に合わせて確認する。既存の変換回帰試験にある書き込み拒否の注入や、25ms間隔の確認は含まない。
- `round=0` は新しいテストプロセスでの最初の変換。Spaceより前にHostの準備が始まる場合がある。以降20回から中央値と近順位法の95パーセンタイル（小さい順の19番目）を出す。候補・文書・確定・後始末の検査まで成功した実行だけを集計する。

物理キーからの時間や画面の描画完了はこの数値に含まれない。Chrome上での確認は[実キー再生の手順](tsf-chrome-replay.md)を使う。
