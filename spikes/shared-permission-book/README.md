# 共有台帳の試作（#342）

製品・配布物に含めない。採用判断のための検証コードで、mainへのマージを予定しない。

- `model.py`：取消側1つとHost 2つの手順の、すべての割り込み順序を調べる。
- `src/main.rs`：本物のプロセス（模擬Host 3、模擬Editor 2、取消を無視する模擬Worker）を強制終了・一時停止しながら動かし、取消完了後の配送・Worker実行がないことを調べる。

```powershell
python model.py
cargo run --release -- harness <空の作業フォルダー> 60 none 1
```

`none` の代わりに `nolease` / `earlydrop` / `nowait` を渡すと手順を壊した版になり、違反を検出できたときに成功とする。作業フォルダーは開始時と終了時に**中身ごと削除する**。
