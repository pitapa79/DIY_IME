# 単一辞書を検索へ配線する保存・検査契約

[#381](https://github.com/pitapa79/DIY_IME/issues/381) の実装記録（実装事前承認済み、マージは別承認）。親 [#380](https://github.com/pitapa79/DIY_IME/issues/380)、[設計記録](dictionary-resource-nodes.md) の第1段階。基準 main は `45fdb728de8de537d9ca0fd80db72e30f8435cea`。現行の製品が以下の v2 を受け付けるという説明ではない。

## 実装範囲

Graph の保存版を明示的に分け、辞書ファイル一つを公式の完全一致検索一つ以上に接続する。初期の利用者にとっての変更は、辞書を一か所で指定し、参照する複数の検索を同時に変更できること。共有先は個別に許可を受ける。旧設定のまま使い続けることもできる。

#381 の実装対象は本体の読込・保存、構造検査、消費者照合、実効設定の導出、旧形式への展開と共通試験。#382 で Windows の外部 Host に取得・公開・失効を実装した。#383 の画面操作、集合、アプリ判定、学習・書込、新しい実行時 Packet、SDK と ABI の変更は含めない。事前承認とマージ時の承認は別に扱う。

[Windows Host の GraphDocument](../src/isolated_worker/package/resource_graph.rs) は from_json / to_json で文書を往復し、review で元の文書と実効設定を対応付ける。GraphReview の inputs は各入力の出所、パッケージのダイジェスト、provider の方針識別子を保持する。export_v1 は明示的な旧形式への展開に限る。v1 の場合は既存の読込・保存を委譲し、実行時の検査を代替しない。

新しい文書入口は 4 MiB まで。v2 は宣言を含めて 4096 ノード、処理線と資源線の合計 16384 本、展開する相対名の合計 4 MiB までとする。既存 v1 入口の上限は変えない。実効設定の構造的な照合と、後続の隔離 Worker での設定検証は別段階である。

## 1　保存形式

[現行 Graph](../crates/runtime/src/graph.rs) は未知項目を拒否し、設定省略時には既定値全体を採用する。[公式例](../examples/graphs/official-dictionary.json) も辞書設定を省略する。このため、設定の不在だけで配線方式を判定すると旧構成と未接続を区別できない。**消費者の資源入力枠を辺とは別に記録する**。線を消しても枠が残り、知らないうちに既定辞書へ戻らない。

次は保存例 F01。入力は既存の [完全一致の例](../examples/graphs/dictionary-exact.json) と同じ経路でひらがなにし、二つの検索の出力を個別に要求する。並列検索結果の統合は行わない。

```json
{
  "version": 2,
  "nodes": [
    {"id":"input","kind":"input.text","version":1},
    {"id":"kana","kind":"text.romaji-to-hiragana","version":1},
    {"id":"a","kind":"text.dictionary-exact","version":1},
    {"id":"b","kind":"text.dictionary-exact","version":1}
  ],
  "edges": [
    {"from":{"node":"input","port":"out"},"to":{"node":"kana","port":"in"}},
    {"from":{"node":"kana","port":"out"},"to":{"node":"a","port":"in"}},
    {"from":{"node":"kana","port":"out"},"to":{"node":"b","port":"in"}}
  ],
  "resources": [
    {"id":"g","kind":"dictionary.file","version":1,"reference":"shared/words.tsv"}
  ],
  "resourceInputs": [
    {"node":"a","port":"dictionary"},
    {"node":"b","port":"dictionary"}
  ],
  "resourceEdges": [
    {"from":{"node":"g","port":"out"},"to":{"node":"a","port":"dictionary"}},
    {"from":{"node":"g","port":"out"},"to":{"node":"b","port":"dictionary"}}
  ]
}
```

| 項目 | 読込・保存の規則 |
| --- | --- |
| version | 整数 1 は既存経路のみ。2 は上記6項目をすべて必須とし、追加項目、欠落、null、未知版を拒否する。失敗時に別版として再試行しない |
| nodes / edges | v1 の処理ノードと端点の形を維持。処理線で資源を指定できない。空の設定、設定省略、null を同一視しない |
| resources | 組込みの dictionary.file@1 のみ。処理入力なし、辞書出力 out のみ。ID は処理ノードと共通の名前空間で一意。reference は既存の相対参照で、内容の版・許可・実パスを保存しない |
| resourceInputs | 既存の検索インスタンスに付ける編集用の入力。組 (node, port) は一意。この枠を持つ検索の config は省略必須。枠のない検索には v1 の設定規則をそのまま適用 |
| resourceEdges | 枠ごとにちょうど一本。資源出力は複数の枠へ分岐可能。入力枠のない消費者への接続、重複辺、逆向きは拒否。配列の順番に優先度の意味はない |

資源側の構造も列挙した項目に限定し、空 ID、重複キー、未知のポート、数値への文字列変換を認めない。JSON の重複キーは辞書型に変換する前に検出する。文書サイズ・深さの上限を先に適用し、ノード数には宣言、辺数には資源線も算入する。入力枠は消費者一つにつき最大一つ。未使用の宣言は編集用に保持できるが審査・取得・起動の対象にしない。無効な配線を含む下書きと有効化できる計画は区別する。

## 2　対応表と本体の解決手順

| 項目 | 初期対応の条件 |
| --- | --- |
| 宣言と消費者 | dictionary.file@1 の out → 本体が対応を確認した公式 text.dictionary-exact@1 の dictionary。これは Wasm の通常入力 in とは別の枠 |
| 能力 | [公式パッケージ](../src/isolated_worker/package/official.rs)の同一性、定義、dictionary.read と binding の dictionary を照合。同名の別パッケージや異なる版は不可 |
| 束縛 | [固定 provider](security/wasm-dictionary-broker.md) の referencePointer が /path で、既存の設定検査に合格する場合だけ。相対名は [既存の reference 検査](../src/isolated_worker/adapter/dictionary.rs) を共用する |
| 出力 | 消費者ごとに完全な設定オブジェクトを新たに作成。F01 の a と b はともに `{"path":"shared/words.tsv"}`。任意の JSON Pointer、部分マージ、環境変数展開、独自のパス補正は扱わない |

1. 生の文書を版別に検査する。原図の処理ノードと資源宣言を合わせて ID と端点を確定する。両種の辺を含む全体を反復的に走査し、自己参照と間接循環を拒否する。正しい単一資源線だけでは循環しないが、不正な辺を先に消して循環を見落とさない。
2. 処理線の型・版・言語・root、必須数、入力重複と資源枠の整合を調べる。設定競合と参照文字列を検査する。この段階は信頼済みの定義情報だけを用いる。[compile_with_resources](../crates/runtime/src/graph.rs) は Legacy の prepare まで呼ぶため、構造検査だけの目的では呼ばない。
3. 対応表を消費者ごとに照合し、検証済みの実効設定を生成する。元の処理 ID、版、処理辺、非対象の設定は維持する。元の文書は更新しない。構造検査済みであってもパッケージや provider を確認できなければ実行可能とみなさない。
4. 元の宣言 ID と参照、接続先 ID と枠、検証済み消費者、適用方針、実効設定を同じ不変な審査単位で #382 へ渡す。原図と実効設定を別々に再読込しない。配線変更後は古い審査結果で実行せず、実行・入力経路・資源読取を再照合する。元配線を捨てた v1 のみを新経路の審査に使わない。

### 既定辞書の差替えに注意

[現行 Host の prepare](../src/isolated_worker/package/execution_host.rs) は公式経路で ranked_dictionary があると、設定省略時と明示的な `{"path":"dictionary.tsv"}` の双方を置き換える。配線から同じ設定を生成してそのまま渡すと、指定した辞書と審査・検索する辞書がずれる可能性がある。

旧設定の動作は維持する。配線の指定は文字通りの参照とし、実効設定が変わる経路では準備を拒否する。許可判定後の差替えや別の実行クラスへの暗黙の切替は行わない。[固定公式経路](../src/isolated_worker/package/official/fixed_pipeline.rs) が許す構成と一般の Graph で表せる構成も異なる。F01 の分岐成功は固定経路の採用条件を満たす証拠ではない。

### Windows 外部 Host での有効化（#382）

prepare と prepareOfficialIme は v2 の原図を受け付ける。審査結果の dictionaryInputs で宣言と消費者を対応付け、配線した各入力について実行・入力経路・資源読取の許可を別々に照合する。旧設定の許可を配線に流用しない。公式経路の構成制約は維持する。

全許可が揃った後にブローカーで辞書を捕捉する。同じ指定の消費者は同じ不変の版を使う。範囲読取に対応する Worker と検証済みの公式モジュールが必要で、索引を準備できなければ有効化を拒否する。全件を毎回渡す方式には切り替えない。準備の失敗や取消では、有効な旧計画を維持する。許可撤回や保護移行による失効を優先する。

Windows で外部 Host、Node Manager、Wasm Worker をビルドし、リポジトリ直下から次の順で実行する。各引数は実ファイルまたはディレクトリのパス。末尾に --s1 を追加すると Worker を保持する場合も検査できる。

```text
node scripts/check-resource-graph.mjs HOST MANAGER WORKER WASMTIME_DLL OFFICIAL_DIRECTORY
```

## 3　往復と旧形式への展開

- 旧版の読込・保存は v1 のまま。設定の有無、候補順、未知項目の拒否、既存の正式 fixture を変えない。新形式へは明示的に複製し、変換可能な検索だけに入力枠を作る。設定の省略を勝手にファイル名に変換しない。
- v2 同士の往復は配列順、ID、ファイル指定、入力枠、共有関係、旧方式を残した検索の設定を保持する。原図と実効設定を二重保存しない。現在の [Editor の parseGraph](../editor/src/model.ts) や [TSF プロファイル](../crates/tsf/src/profile.rs) の入口は v2 対応が済むまで拒否を維持する。
- v1 書出しは元ファイルを残し、すべての枠を各検索の完全な旧設定に展開して別名で保存する。version を 1 とし、資源の三配列は持ち込まない。同じ環境で再読込して処理辺と各消費者の実効設定・辞書選択が一致する場合だけ許す。許可は持ち運ばない。
- v1 に残るのは検索の意味であり、共有の編集関係は戻らない。共有が解けることを事前に示す。未使用の宣言、既定辞書の差替え、未解決の対応表などで損失のない展開を証明できなければ書出しを拒否する。保存先の環境が違えば再審査が必要になる。

## 4　共通 fixture

本体と後続の Editor が使える[共通データ](../tests/contracts/dictionary_resource_graph.json)と[Windows Host 試験](../src/isolated_worker/package/resource_graph/tests.rs)を用意した。共通データの rejections は毎回 F01 を複製し、replace にあるトップレベル項目を丸ごと置き換え、omit があれば該当項目を取り除く。現行の正式 fixture や CI を変更しない。F01 を基準に各行を独立に適用する。想定 provider は /path、対応する公式定義を使用し、特記しない限り既定辞書の差替えなし。結果の「受理」は構造・設定の合格までを表す。

| ID | 入力または F01 からの変更 | 期待する結果 |
| --- | --- | --- |
| F01 | 上記のまま | 受理。宣言1、束縛2、処理ノード4、処理辺3。a と b の設定が一致。辞書宣言の実行対象数0 |
| F02 | b の枠と資源線を除き b に旧設定 path=other.tsv を指定 | 受理。a のみ配線、b は旧設定を保持 |
| F03 | F02 の b の config を省略 | 受理。b は元の既定値規則を使用 |
| F04 | [設定あり v1](../examples/graphs/dictionary-exact.json) と [省略 v1](../examples/graphs/official-dictionary.json) を別々に往復 | どちらも v1 のまま。前者の明示指定、後者の省略を保持 |
| F05 | F01 を v2 で再読込し、別途 v1 に展開 | v2 は共有を保持。v1 は a、b に同じ path。処理 ID、辺、出力の指定は不変 |
| F06 | a の資源線だけを削除 | missing-resource。既定辞書へ復帰しない |
| F07 | a への同一辺を追加、または別宣言からも a に接続 | duplicate-resource。後勝ちにしない |
| F08 | a に config を追加。指定が同値の場合も試す | resource-config-conflict |
| F09 | g.out を処理辺から kana.in へ接続、または kana.out を資源線の始点にする | resource-port-kind。処理値と参照の混線を拒否 |
| F10 | a の辞書枠を kana に移して辺の終点も変更 | unsupported-consumer |
| F11 | a と同じ kind の未確認パッケージ、能力違い、別 binding、別 pointer を各々指定 | unsupported-binding。任意位置の書換えなし |
| F12 | 宣言 ID を a と重複させる、端点を未定義 ID にする、入力枠を重複させる | 順に duplicate-id、unknown-node、duplicate-slot |
| F13 | a.out から kana.in への辺を追加、または g から g への資源辺を追加 | cycle。処理辺と資源辺を除去する前に検出 |
| F14 | 参照に ../x、絶対パス、空文字、予約名、4097バイトを個別指定 | invalid-reference。存在確認なし |
| F15 | version を1にしたまま新項目を残す、未知版、必須配列欠落、重複キー、null | 版または構文の拒否。暗黙の変換なし |
| F16 | 参照を dictionary.tsv にして別の ranked_dictionary を要求する公式環境で照合 | 実効参照が異なる場合は resource-substitution。v1 展開も拒否 |
| F17 | 未使用の宣言を一つ追加 | 編集保存可。余分な読取・許可要求なし。旧版への無断破棄は禁止 |
| F18 | a の枠だけを削除し、資源線を残す | unknown-slot。線から枠を暗黙に作成しない |

**診断の順序**　構文と上限、ID の一意性、端点 ID、循環、枠の一意性、辺種別・枠・本数、設定競合、参照、消費者対応と実効設定、処理ポートの順に検査する。既存 v1 のエラーは維持する。新しい診断には理由と対象 ID・入力枠・該当辺の位置だけを含め、辞書本文や絶対パス、入力内容を含めない。

**検証の分担**

- #381 では実際の同梱パッケージと辞書ファイルのない provider を使い、同期検査中に同じスレッドでブローカーの辞書読取と Worker 起動に進まないことを計数する。存在確認用のファイル操作は解決処理に含まない。有効化経路での検証は #382 で行う。
- #382 では F01 の相対参照に [既存 TSV](../examples/nodes/dictionary_exact/dictionary.tsv) を割り当て、同じ出力要求・入力・許可条件で元の v1 と比較する。「ほんじつ」「こうすい」、未知語、空入力について候補の順序、スコア、表記を比較する。一方の許可不足、捕捉中の差替え、失効、保護移行、準備失敗で部分公開しない。ファンアウトを許さない経路では拒否も検査する。
- #383 ではドラッグ、接続ダイアログ、JSON 読込から同じ fixture を検査する。F06 で未接続を示し、F05 の共有解除と F16 の拒否を区別する。画面の事前検査だけでは許可済みにしない。
