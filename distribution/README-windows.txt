DIY_IME2 Windows x64 試用版

ZIPを展開し、DIY_IME2.exeを開いてください。専用の Editor ウィンドウが開きます。
Git、Cargo、npmの導入やノードの再ビルドは不要です。
Microsoft Edge WebView2 Evergreen Runtime が必要です。導入先は以下です。
https://developer.microsoft.com/microsoft-edge/webview2/#download
初回は同梱ノードの準備を待ってください。異なる版がある場合は現在の版を保持します。
「接続」してグラフを準備し、必要な実行・入力経路・辞書等の許可を確認して実行します。
同梱のサンプル辞書は「kousui」等の入力確認用です。一般文章の変換精度を保証しません。
ウィンドウの × または「アプリを終了」で終了します。同梱の処理が停止するまで待ちます。
画面との接続が失われた場合も、処理の停止を待って終了します。

データと許可・秘密の保管先は現在のユーザーのLocalAppData内DIY_IME2です。
既存の辞書は上書きしません。下書きは専用 WebView に保存されます。
以前のブラウザー版の下書きは、アプリの起動中にそのブラウザーで http://127.0.0.1:5175/ を
開き、「下書きを JSON で保存」で保存して Editor で開いてください。
エディターの操作は専用ウィンドウだけで行えます。
通信先のHost設定はデータフォルダー内settings.jsonのnetwork項目です。
全件辞書を使うには、利用者が取得・変換した .diydict をデータフォルダー内の
dictionaries に置き、settings.json に "rankedDictionary": "skk-l.diydict"
を指定してからアプリを起動します。変換ツールは tools/import-skk-dictionary.py
です。辞書の入手先と変換・許可の手順は tools/SKK-JISYO-L.md を参照。
秘密の値は画面から登録し、設定ファイルへは秘密の識別名を指定します。

ローカル推論（LLM変換、試験段階）：llama フォルダーの llama.cpp（公式ビルド、版とハッシュを
固定）を、隔離した推論Workerの中だけで使います。モデル（zenz など）は利用者が自分で
入手し、「ノードの導入」画面の「推論モデル」から登録します。使うモデルと上限は
settings.json の inference 項目に、登録したモデルのSHA-256で指定します。推論は
ノードごとの同意が必要で、文章はPCの外へ送りません。llama.dll は Microsoft Visual C++
再頒布可能パッケージ（MSVCP140 など）を必要とします。入っていない場合、推論は使えません。

本品はノードエディターとWasm実行の試用版です。WindowsのIME登録、TSF、ホットキー、
Nativeノードの隔離解除、公開署名には対応していません。
依存コンポーネントの原文表記はnoticesとofficial/noticesを参照してください。
デスクトップの依存一覧、ライセンス、MPL 対象のソースは notices/desktop にあります。
