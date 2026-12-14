import {readFileSync} from 'node:fs';
import {it,expect} from 'vitest';
import {parseGraph,connectionError,removeNode,initialDocument,type Definition,type Graph} from '../src/model';
import {addFile,expand,useSlot,validReference} from '../src/resources';

const fixture = JSON.parse(readFileSync('../tests/contracts/dictionary_resource_graph.json','utf8'));
const parse = (value: unknown) => parseGraph(JSON.stringify(value));
const g = parse(fixture.F01);

it('round trips F01, migrates separately and preserves the source', () => {
  const old = expand(g), before = JSON.stringify(old);
  const one = useSlot(old,'a','g'), two = useSlot(one,'b','g2');
  expect(parse(one)).toEqual(one);
  expect(two.resources?.length).toBe(2);
  expect(expand(two)).toEqual(old);
  expect(JSON.stringify(old)).toBe(before);
  const {positions} = initialDocument(g);
  expect(positions.g.y - positions.input.y).toBeGreaterThanOrEqual(300);
  expect(parse(g)).toEqual(fixture.F01);
  expect(() => expand(addFile(g,'unused','other.tsv'))).toThrow(/未使用/);
  expect(() => useSlot({...old,nodes:old.nodes.map(n => n.id === 'a' ? {...n,config:{path:'x',extra:true}} : n)},'a','z')).toThrow();
});

it('keeps a disconnected slot in a local draft and validates both connection gestures', () => {
  const draft = removeNode(g,'g');
  expect(() => parse(draft)).toThrow(/未接続/);
  expect(parseGraph(JSON.stringify(draft),true)).toEqual(draft);
  const edge = g.resourceEdges![0], defs: Definition[] = [{kind:'text.dictionary-exact',version:1,inputs:[],outputs:[],configSchema:{},defaultConfig:{}}];
  const open = addFile(draft,'g','words.tsv');
  expect(connectionError(open,defs,edge)).toBeNull();
  expect(connectionError(open,[],edge)).toBeTruthy();
  expect(connectionError(g,defs,edge)).toBeTruthy();
  expect(connectionError(open,defs,{...edge,from:{node:'kana',port:'out'}})).toBeTruthy();
  expect(removeNode(g,'a').resourceEdges).toEqual([g.resourceEdges![1]]);
});

it('rejects ambiguous documents and invalid references without accessing files', () => {
  for (const path of ['','../x','/x','C:/x','a//b','COM¹.tsv','LPT9','NUL.txt','x.','x ','あ'.repeat(1366)]) expect(validReference(path)).toBe(false);
  expect(() => parseGraph(JSON.stringify(g).replace('"version":2','"version":2,"version":2'))).toThrow();
  for (const item of fixture.rejections) {
    // Port existence, required inputs and package capabilities need the Host catalog.
    if (['P01','P02','P06'].includes(item.id)) continue;
    const bad = {...g,...item.replace} as Graph & Record<string,unknown>;
    if (item.omit) delete bad[item.omit];
    expect(() => parse(bad),item.id).toThrow();
  }
});
