# 個人辞書の実装（#418）

[#418](https://github.com/pitapa79/DIY_IME/issues/418) の実装記録（2026-12-18 JST）。仕様は [個人辞書の具体案](https://github.com/pitapa79/DIY_IME/pull/482)（`docs/personal-dictionary-proposal.md`、§6 の6点は 2026-12-18 に推奨どおり承認済み）に従う。その具体案はまだ main に入っていないため、実装の記録はこのファイルに分けて置く。具体案が main に入ったあとで、こちらへの参照を足す。

## 保存

- 学習と同じ `learning.sqlite`（`<データの場所>\learning\learning.sqlite`）に、表 `personal(dictionary, reading, surface, created, updated)` を足した。主キーは「辞書・読み・表記」。同じ語を登録し直すと更新日時だけが変わる。
- ファイルの版（`user_version`）を 1 から 2 に上げた。版 1 のファイルは開くときに表を足して版 2 にする（学習の中身はそのまま）。版 3 以上のファイルは今までどおり触らずに、学習も個人辞書も止める。
  - 注意：版 2 になったファイルは、#418 より前の DIY IME では「新しい版」として扱われ、学習が止まる（ファイルは壊さない）。古い版に戻すことは想定していない。
- 上限は辞書ごとに 50,000 語。上限を超える登録は全体を断り（何も足さない）、自動では消さない。
- ディスクの読み書きは、学習と同じ保存用のスレッドだけで行う。変換中の照会はメモリーの写しだけを読み、ディスクを待たない。エディタで編集すると、その保存スレッドが写しを読み直すので、**次の変換から**使われる。IME の Host とエディタの Host は別のプロセスなので、IME 側は照会のたびにファイルの変化を調べ（学習と同じ仕組み）、変わっていれば写しを読み直す。
- ファイルが壊れていたり開けなかったりしたときは、学習と同じく個人辞書も止め、通常の辞書だけで変換する。

## 登録できる語

| 項目 | 規則 |
| --- | --- |
| 読み | 1〜64 文字。ひらがな（濁点・ゝゞを含む）、長音「ー」、「・、。「」〜」、半角・全角の英数字と記号。漢字・カタカナ・空白・制御文字は不可 |
| 表記 | 1〜256（UTF-16 の単位）。前後の空白・制御文字は不可 |
| 辞書の名前 | 学習先と同じ（1〜64 文字、前後の空白・制御文字なし）。既定は「個人」 |

読みは、ローマ字かな変換が出す文字に合わせた。エディタは送る前に前後の空白を除き、Host は除いていないものを断る。

## グラフのノード：`personal.lookup@1`「個人辞書」

- 入力 `reading`（Text）、出力 `out`（Choice、`ja`）。登録した表記を登録の古い順に出す。score は付けない（並び順は後段で決める）。1回に出すのは 256 語まで。
- 設定 `{"dictionary": "<名前>"}`。既定は `{"dictionary": "個人"}`。
- 保存先がない・読み込み中・止まっているときは空の Choice を返し、変換は止めない（最初の1回は読み込み中のことがある）。
- システムノードは 12 種類から 13 種類になった（`SYSTEM_NODE_KINDS`、定義の契約は `tests/contracts/system_personal.json`）。
- 学習先（`learn.store`）の上流に個人辞書を置くことは断る（個人辞書の中身を学習へ流さないため。打鍵の入力・学習の照会と同じ扱い）。

## 許可：`personalRead`

- 辞書の名前ごとの許可。中身は `{"format":1,"scope":"personalRead","dictionary":"<名前>"}`、パッケージは `host-system`、承認要求には `personal: {dictionary}` が付く。
- 学習の照会と同じく必須の許可。取り消すと（保護を入れても）その構成のセッションは閉じる。
- 個人辞書の出力を処理ノード（候補統合など）へ渡す流れは、ほかのシステムノードと同じく inputFlow の許可を別に求める。
- エディタの許可一覧では「個人辞書に登録した語を候補に出す（このPCの中だけ）」の組に「個人辞書「名前」を読む」と出る。

## エディタからの操作（Host の操作）

エディタの接続からだけ使う（打鍵の経路・グラフからは書けない）。手動の保護中も使える（自分のデータの管理で、変換で読むには上の許可が要るため。学習の消去と同じ）。

| 操作 | 中身 |
| --- | --- |
| `personalList {dictionary, query?, offset?, limit}` | 新しく更新した順の1ページ（1〜1000 件）。`query` は読みか表記に含まれる文字をそのまま探す（ワイルドカードなし）。答えは `{total, entries:[{reading,surface,created,updated}], limit:50000}` |
| `personalAdd {dictionary, words, dryRun?}` | 1回に 1〜1000 語。すべて足すか、何も足さない。`dryRun` は数えるだけ。答えは `{added, existing, dryRun}` |
| `personalUpdate {dictionary, from, to}` | 1語を別の語に置き換える（1つの取引）。`to` が既にあれば `personal-exists`、`from` がなければ `personal-missing` |
| `personalDelete {dictionary, words}` | 1回に 1〜1000 語。答えは `{deleted}`（実際に消えた数） |

誤りは `personal-invalid`・`personal-full`・`personal-busy`・`personal-unavailable` など。保存スレッドを最大 10 秒待つ。

## エディタの画面

- 画面上部の「個人辞書」：辞書の名前、登録（読み・表記）、検索、一覧（100 件ずつ、前へ・次へ）、編集、削除（確認してから）、TSV の書き出し・読み込み。
- 書き出し：1行に「読み<TAB>表記」、改行は CRLF、UTF-8。日時は書かない。
- 読み込み：追加だけ（既存の語は消さない）。先に数えるだけの登録（`dryRun`）で「新しく足す数・もう登録されている数・ファイル内の重複・読めない行（行番号）」を見せ、「追加する」を押したときだけ足す。上限を超えるときは読み込まない。
  - 1回に送れるのは 1000 語なので、大きなファイルは 1000 語ずつ送る。途中で失敗すると、それまでの分は残る（もう一度読み込めば、残った分は「もう登録されている語」として数えられる）。
- 「IMEで使う」の「個人辞書」：「候補に個人辞書の語を出す」と辞書の名前を選び、「個人辞書をグラフに反映」でグラフを書き換える。
  - 書き換え方：読み → 個人辞書、[個人辞書, 辞書の候補] → 候補統合（`experimental.choice-merge`、個人辞書が先）→ 重複候補削除（`experimental.choice-deduplicate`、導入されていれば）→ もとの後段すべて（候補一覧・候補選択）。
  - 学習の並べ替えがあるときは、その前に入れる（学習は個人辞書の語も数える）。
  - 候補統合ノードが導入されていなければ、構成には入れられない（理由を表示する）。外すと元のつなぎ方に戻る。登録した語は消えない。

## 試験

- 保存：登録・検索・編集・削除・ページ・上限・不正な語・版 1 からの移行・壊れたファイル・別の Host の編集が届くこと（`src/isolated_worker/package/learning/tests.rs`）。
- ノード・設定：`crates/runtime/src/personal.rs`、`src/builtins/personal.rs`、システムノードの数（`src/builtins.rs`、`tests/system_only.rs`、各検査スクリプト）。
- 実際の Host（手動、`--ignored`）：`a_word_registered_in_the_editor_appears_from_the_next_conversion`（`crates/ime-host/src/external.rs`）。エディタの Host で許可と登録をし、IME の Host の次の変換で出て、削除すると出なくなることを確かめる。
- エディタ：`tests/personal-dictionary.test.ts`（規則・TSV・グラフの書き換え）、`tests/personal-dictionary-ui.test.tsx`（画面）、`tests/external-api.test.ts`、`tests/permission-groups.test.ts`、`tests/ime-profile-ui.test.tsx`。

## 残り

- 実機（導入した IME）で「登録した語が次の変換で出る」「削除が反映」「学習オフと独立」を確かめる（具体案 §7）。
- 重み・抑制（#419）、変換中の登録窓（#420）は別の段で作る。
