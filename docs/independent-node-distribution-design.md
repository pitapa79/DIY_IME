# ノードの独立ビルド・独立配布の設計

対象は [親 Goal #288](https://github.com/pitapa79/DIY_IME/issues/288) の [設計調査 #289](https://github.com/pitapa79/DIY_IME/issues/289)。本体 main `12ba63a1c87ea893410676db9ec0127728152cfc` を基準にした。以下の成果物契約と移行案は試作・比較のための設計であり、製品仕様の承認や性能の測定結果を含まない。

## 現行の依存

| 境界 | 固定しているものと独立化の影響 |
| --- | --- |
| 公式データ | [pin](../distribution/official/pin.json) は旧 Node リポジトリの固定ソース、単一モジュール、索引、receipt の SHA-256 を本体へコンパイル時に取り込む。[公式索引](../distribution/official/official-index.json) は単一の `module` と48件の kind、版、パッケージID、完全フレームのサイズ・SHA-256 を保持する。基準の Wasm は 1,024,375 bytes、48フレームの合計は 49,207,129 bytes。後者は再構成したフレームの論理容量で、ZIPの実容量とは別に測る。 |
| 公式ローダー | [official.rs](../src/isolated_worker/package/official.rs) の `Bundle::capture_selected` は固定ファイル名、48件、ソース、単一モジュール、元のマニフェストバイト列と完全フレームを照合する。選択読込も全件の索引・サイズと共通モジュールを検査する。複数モジュール化ではこのローダーと、固定公式経路が参照する証拠の両方を扱う。 |
| bootstrap・導入 | [manager.rs](../src/isolated_worker/package/manager.rs) の固定ルートからのみ公式 bootstrap に入る。1回最大16件の New を導入し、衝突は保持・報告する。[catalog.rs](../src/isolated_worker/package/catalog.rs) は内容ハッシュのオブジェクトと1 kindにつき1有効エントリを管理し、バッチのレビュー・staleness・確認・原子的な公開を担う。[format.rs](../src/isolated_worker/package/format.rs) の導入証明は実隔離で定義と既定設定を確かめ、許可を発行しない。任意8件は [固定成果物の検査と同じ導入手順](optional-node-integration.md) を利用できる。任意8件も #288 でノード別パッケージに移行した。 |
| マニフェストと同意 | [format.rs](../src/isolated_worker/package/format.rs) の `authorization_digest` は package ID、モジュールSHA-256、NodeDefinition、整列した能力宣言を結び付ける。完全フレームのSHA-256は別に保存する。[WasmNode](../src/isolated_worker/adapter/mod.rs) は実行環境・定義・該当する資源/通信ポリシーを実装同一性に結び付ける。[PermissionPlan](../src/isolated_worker/package/permissions/plan.rs) は実行、構成を含む資源/通信、回路と構成を含む入力フローなどの許可を求める。 |
| Editor・TSF | Editor の [導入](../editor/server/node-packages.ts) と [実行](../editor/server/external-execution.ts) は別経路。[TSFのプロファイル](../crates/tsf/src/profile.rs) と [Host接続](../crates/tsf/src/host.rs) は保存グラフと保存許可を使う。[execution_host.rs](../src/isolated_worker/package/execution_host.rs) は必要な kind の導入済みオブジェクトと実行証明を取り直し、利用するパッケージが現在のカタログと一致することを検査する。UIとTSFで同じ許可要件を維持する。 |
| S0・S1・固定公式辞書 | 通常の [S1資格](../src/isolated_worker/adapter/s1.rs) は実行証明、実際の Worker/DLL/Wasm、設定、上限、能力・資源の有無に依存する。能力を持つノードは通常のS1対象外。別の [固定公式経路](../src/isolated_worker/package/official/fixed_pipeline.rs) は4段の完全一致を要求し、大規模辞書の producer/consumer をプロファイル別のペアと固定ハッシュで照合する。まず現行経路を基準・回帰ケースとして維持する。独立Wasmにその資格を引き継がせるには、新しい実体で固定経路の同等性を証明する必要がある。 |
| コンパイル成果 | [adapter/mod.rs](../src/isolated_worker/adapter/mod.rs) の `official_cache_identity` と [永続キャッシュ](security/compiled-code-cache.md) は固定公式実体を対象にする。永続キャッシュは選択式で初期設定オフ。現行の Worker/DLL/Wasm とポリシーに結び付いた検証、上限、HMAC/DPAPI と隔離内実行を維持する。一般入力・任意アップロードを永続キャッシュの信頼対象に加える判断は別途審査する。 |
| Windows配布・CI | [builder](../scripts/build-windows-distribution.ps1) は公式ディレクトリを同梱し、固定ランタイムと各ファイルの完全ハッシュを receipt に記録する。[security-regression](../.github/workflows/security-regression.yml) は固定データで実Wasm/WindowsバンドルとTSF保存プロファイルを検査し、配布物を保存する。[任意配布の検証](../scripts/verify-optional-node-packages.mjs) は同梱と同じ固定索引・receipt と、通知・各ノードのモジュール・フレームを照合する。後続CIも本体ビルド中にNodeソースを再ビルドせず、承認済みの完全ハッシュを検証する。 |

## 試作で受け渡す成果物

- Node側は同一ソース・同一SDKスナップショットから、共通、機能別、ノード別の3構成を生成する。候補は基本操作の `demo.identity` / `text.stringify`、日本語変換の `text.romaji-to-hiragana` / `experimental.hiragana-katakana`、依存を持つ任意配布の `experimental.text-regex-replace` または `experimental.text-kana-width`。公式辞書を含む比較では `text.dictionary-exact` と `text.select-candidates` も加え、全構成で比較する kind 集合を揃える。既存48件・任意8件の固定成果物は別途、製品基準として保存する。
- 各構成の索引には package ID、kind、node version、ゲストABI、パッケージの発行版、完全DIY2NODEフレームとWasmのSHA-256・サイズ、receiptと許諾通知のSHA-256を含める。receipt はリポジトリと完全コミット、SDK/lockのハッシュ、ビルド対象・toolchain・feature・フラグ、成果物ハッシュ、CI run/成果物の所在を記録する。再生成と差分検査には、生成済みの元のマニフェストとWasmのバイトを使う。版の比較と旧版確認は現行のカタログ規則を用いる。
- 本体側は試験用データルートへ固定アーカイブを取り込み、全ファイルを検証して通常の導入・実行準備を使う。索引に載る製品採用状況と選択リストを別にする案を検証する。採用済み索引は immutable な完全フレームを参照し、標準同梱リストは承認済みの package ID/kind/version・完全ハッシュのみを参照する。未知・重複・不一致は拒否する。選択だけの変更で Node CI や成果物の再発行を呼び出さない。必要なら配布時の同一バイト重複排除を比較し、復元後の完全フレーム照合を必須にする。
- ノード別を最初の候補とする。共通/機能別の既存モジュールを再生成するとそのモジュールを参照する全パッケージに波及する。機能別/混合方式でこの要件を満たすには、既発行パックを不変のまま保持し、変更対象だけ新しいモジュールに置き換える。古いパックと新しいモジュールの併存容量とコンパイル負荷も測る。採否は #290 の比較で決定する。

## 同一性と移行の判定

- 同梱・任意区分だけを変え、既存パッケージ、実行環境・ポリシー、設定、資源、入力フローを保存すれば、現行の許可主体も一致する。選択外になった既存インストールを削除する動作は別の製品判断とする。更新による経路依存の入力フロー許可の変化は、対象コードと無関係なパッケージの実装同一性の変化と区別して検査する。
- モジュール変更は、同じ package ID/kind/node versionでも実装変更として扱う。旧共通Wasmから別バイトへ移る初回は現行レビュー・必要な再同意を要求する。旧グラフの kind/version/ports/schema/default、Data/NoOutput/Errorの意味を維持する。起動時のBootstrapは不足分の導入に使い、同じkindの他の実体を自動で置換しない。
- 旧版と新版の成果物は配布物/アーカイブや比較用別データルートで併存できる。一つのカタログでは同じkindを同時選択できない。試験では更新を承認・拒否した両方の状態、保存した設定への再接続、明示的な旧版再導入、失効後の再起動と遅延結果の拒否を検証する。ロールバック用に元の固定成果物とグラフを記録し、ダウングレードの確認、現在の許可検査と失効を通す。権限ファイルの復元による失効取り消しや許可のコピーを移行に使わない。
- 製品の配布形態、移行時の既定の選択、旧版の製品提供範囲、安全保証・公開契約の変更は所定の承認に付す。比較は従来の論理権限、ABI、保護中の非配送、取消と実終了、明示許可、Native復帰を設けない境界を維持する。

## 比較計画と判定方法

1. 同じWindowsマシン上で、同一の本体SHA・Worker・Wasmtime・制限・辞書・入力・設定・許可手順を固定する。試験アーカイブのSHA-256、ホスト環境、ソース、全ケースの設定を結果に添える。共通版と独立版の差を見るときは固定公式最適化の選択を揃え、通せない構成があれば共通の汎用S0を主比較にする。製品の固定公式経路と大規模辞書は別の回帰基準として記録する。S1は同じ明示設定と同じ資格条件で、資格数・拒否理由・復帰を併記する。
2. `runtime-romaji.json` の少数kind、`official-dictionary.json` の直列、任意8件のカナ幅構成を使う。試作の共通kind集合で、条件分岐の両経路を実行するグラフ、多数kindの構成、同じkindを複数使う対照を追加する。未使用ノードの追加、1 kind更新、同一ソース再生成、同梱区分だけの変更を別ケースにする。後二者と無関係なパッケージのフレーム、権限ID、保存許可適用結果を機械比較する。
3. 新規データルートでの導入、導入済みの新規Host、同一Hostでの再準備、初回入力、定常入力を測る。永続キャッシュはオフの比較を先に実施し、既存の対象範囲内でのみコールド・ヒット・破損時再生成を別に測る。同じランナーで順序を入れ替え、[アプリ計測](../scripts/benchmark-windows-application.mjs) と [S1計測](../scripts/measure-s1-host.mjs) を利用する。P50/P95/P99と各試行の成否・取消・タイムアウト・supersedeの分母、CPU時間、Host/配下Workerのピークメモリ、distinct compile数/時間、ZIP/展開/導入済み容量、生成/CI時間を保存する。P99の判定には構成・条件ごとに少なくとも100の有効試行と取得順を記録し、少数の煙試験は別に記録する。
4. 実Hostで未許可の実行/資源、改ざん・不一致・旧版、定義/既定設定、取消・保護入力・旧結果破棄・Worker実終了を照合する。既存の [bootstrap](../scripts/check-official-bootstrap.mjs)、[Windows配布](../scripts/check-windows-distribution.mjs)、[S1実Host](../scripts/check-s1-host.mjs)、任意8件の検査を使う。EditorとTSFの保存許可、一般Windowsアプリの実文書（段階C #266相当）の結果を記録し、非対話テストと実機の範囲を区別する。
5. 案件の選定ではまず、無関係な実体/許可が変わらないことと、互換性・安全検査の合格を必須とする。残った方式は実測の準備・応答、CPU/RAM、容量、保守/CI負荷を製品の現行基準と比較する。大規模辞書を含む製品回帰に不確実性があれば、その経路は段階移行の対象として残し、製品採用の根拠から除く。

引継ぎ順は [Node #135](https://github.com/pitapa79/DIY_IME_node/issues/135) → [本体 #290](https://github.com/pitapa79/DIY_IME/issues/290) → [Node #136](https://github.com/pitapa79/DIY_IME_node/issues/136) → [本体 #291](https://github.com/pitapa79/DIY_IME/issues/291)。[本体 #292](https://github.com/pitapa79/DIY_IME/issues/292) は、その後の同梱対象の判断資料と承認を記録する。
