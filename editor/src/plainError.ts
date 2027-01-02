/**
 * 実行Hostなどが英語で返す説明を、利用者がとれる行動の言葉に置き換える（#352 案E）。
 * 知らない説明はそのまま見せる。元の文は調べるときのために括弧で残す。
 */
const RULES: [RegExp, string][] = [
  [/required inference provider is not configured|inference model is not registered|model is not registered/,
    'LLM変換に使うモデルが選ばれていません。「ノードの導入」の「推論モデル」でモデルを登録して、「LLM変換に使う」を押してください。'],
  [/inference model does not match its registered hash/,
    '登録したモデルのファイルが変わっています。「ノードの導入」の「推論モデル」で登録し直してください。'],
  [/inference worker (did not start|unavailable|failed)|inference worker is not a cache asset/,
    'LLM変換を始められませんでした。アプリを入れ直すか、Visual C++ 再頒布可能パッケージを入れてから、もう一度試してください。'],
  [/inference (budget exceeded|call exceeds limits|request deadline elapsed)/,
    'LLM変換が時間内に終わりませんでした。短い文で試すか、もう一度試してください。'],
  [/the withdrawal could not be saved/,
    '許可の取り消しを保存できませんでした。今は止めていますが、再起動すると許可が戻ることがあります。ディスクの空きを確かめてから、もう一度撤回を押してください。'],
  [/model is already registered/, 'このモデルはもう登録されています。'],
  [/model upload is empty/, '選んだモデルのファイルが空です。'],
];

export function plainError(message: string): string {
  for (const [pattern, text] of RULES) if (pattern.test(message)) return `${text}（詳細: ${message}）`;
  return message;
}
