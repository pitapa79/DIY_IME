import type { Approval } from './externalApi';
import { label, type Graph } from './model';

/**
 * 利用者が判断できる単位に許可をまとめる（#352 案A）。
 * 保存・確認する単位（Approval の id）は変えず、見せ方だけをまとめる。
 */
export interface PermissionGroup {
  key: 'run' | 'read' | 'learning' | 'personal' | 'inference' | 'network';
  title: string;
  /** ネット接続と推論は目立たせる。 */
  notable: boolean;
  items: string[];
  ids: string[];
}

const unique = (values: string[]) => [...new Set(values)];

export function groupPermissions(requests: Approval[], graph: Graph): PermissionGroup[] {
  const nodeName = (id: string) => {
    const node = graph.nodes.find(candidate => candidate.id === id);
    return node ? label(node.kind) + (graph.version >= 2 ? ` (${id})` : '') : id;
  };
  const names = (request: Approval) => request.nodes.map(nodeName);
  const groups: PermissionGroup[] = [];
  const add = (key: PermissionGroup['key'], title: string, notable: boolean, picked: Approval[], items: string[]) => {
    if (picked.length) groups.push({ key, title, notable, items: unique(items), ids: picked.map(request => request.id) });
  };
  const run = requests.filter(request => request.kind === 'execute' || request.kind === 'inputFlow');
  add('run', '打った文字をノードに渡して動かす', false, run, run.flatMap(names));
  const read = requests.filter(request => request.kind === 'resourceRead');
  add('read', '辞書などのファイルを読む', false, read, read.map(request => `${request.resource!.reference}（${names(request).join('、')}）`));
  const learning = requests.filter(request => request.kind === 'learningRead' || request.kind === 'learningWrite');
  add('learning', '確定した語を覚える・覚えた順に並べる（このPCの中だけ）', false, learning, learning.map(request =>
    `${request.kind === 'learningRead' ? '覚えた回数を読む' : '確定した語を覚える'}：学習先「${request.learning!.target}」（${names(request).join('、')}）`));
  const personal = requests.filter(request => request.kind === 'personalRead');
  add('personal', '個人辞書に登録した語を候補に出す（このPCの中だけ）', false, personal, personal.map(request =>
    `個人辞書「${request.personal!.dictionary}」を読む（${names(request).join('、')}）`));
  const inference = requests.filter(request => request.kind === 'inferenceUse');
  add('inference', 'このPCの中でLLMを使う（文章はPCの外へ送りません）', true, inference,
    inference.map(request => `モデル ${request.inference!.modelName}（${names(request).join('、')}）`));
  const network = requests.filter(request => request.kind === 'networkUse' || request.kind === 'secretUse');
  add('network', 'インターネットに接続する', true, network, network.map(request => {
    const use = request.network!;
    const secret = request.kind === 'secretUse' ? `、保存した秘密「${use.secret!.id}」を使う` : '';
    return `${use.destination}（${names(request).join('、')}${secret}）`;
  }));
  return groups;
}
