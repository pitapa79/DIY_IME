import {readFileSync} from 'node:fs';
import {expect,it,vi} from 'vitest';
import {addRoleSet,addSet,missingSlot,resolveRoleSets,resolveSets} from '../src/dictionarySets';
import {connectionError,parseGraph,removeNode,type Graph} from '../src/model';
import {addFile,addSetSearch,displayDefinition,expand,dictionaryBindings,latticeBindings,missing,useSlot} from '../src/resources';
import {createExternalApi} from '../src/externalApi';

it('uses one logical search across different arities and rejects collisions and mixed inputs',()=>{
  const auto = parseGraph(readFileSync('../tests/contracts/dictionary_set_auto.json','utf8'));
  const g = addSetSearch(removeNode(auto,'merge'),'merge');
  const text={id:'in',dataType:{id:'text-packet',version:1},language:'ja',root:'text' as const};
  const base={version:1,inputs:[],outputs:[],configSchema:{},defaultConfig:{}};
  const defs=[
    {...base,kind:'text.dictionary-exact',inputs:[{port:text,required:true}]},
    {...base,kind:'experimental.dictionary-exact-merge'},
    {...base,kind:'text.romaji-to-hiragana',outputs:[{...text,id:'out'}]},
  ];
  expect(displayDefinition(g,defs,g.nodes[2])?.inputs.map(i=>i.port.id)).toEqual(['in','dictionary']);
  expect(connectionError(g,defs,auto.edges[1])).toBeNull();
  expect(connectionError(g,defs,{...auto.edges[1],to:{node:'merge',port:'a'}})).not.toBeNull();
  g.edges=auto.edges;
  g.resourceEdges=auto.resourceEdges;
  for (const [selected,files] of [['slot3',['G']],['slot1',['G','S']],['slot2',['G','M','E','S']]] as const) {
    g.resourceSets![0].selected=selected;
    expect([...dictionaryBindings(parse(g))]).toEqual(files.map((file,i)=>['merge__exact_'+'abcd'[i],file]));
    expect(missing(g)).toBeUndefined();
  }
  const conflict = structuredClone(g);
  conflict.nodes.push({id:'merge__exact_a',kind:'input.text',version:1});
  expect(()=>parse(conflict)).toThrow();
  const mixed = structuredClone(g);
  mixed.edges.push({from:{node:'kana',port:'out'},to:{node:'merge',port:'a'}});
  expect(()=>parse(mixed)).toThrow();
  g.resourceSets!.find(s=>s.id==='work')!.slots.push('slot4');
  g.resources!.push({id:'F',kind:'dictionary.file',version:1,reference:'F.tsv'});
  g.resourceEdges!.push({from:{node:'F',port:'out'},to:{node:'work',port:'slot4'}});
  expect(()=>parse(g)).toThrow(/4個/);
});

it('binds every branch to the set order and rejects incomplete groups',()=>{
  const g = parseGraph(readFileSync('../tests/contracts/dictionary_set_search.json','utf8'));
  expect(missing(g)).toBeUndefined();
  expect([...dictionaryBindings(g)]).toEqual([['a','G'],['b','S']]);
  g.edges.reverse();
  g.resourceSets![0].slots.reverse();
  expect([...dictionaryBindings(parse(g))]).toEqual([['a','S'],['b','G']]);
  const invalid = structuredClone(g);
  invalid.edges.find(e => e.to.node==='a')!.from.node='input';
  expect(()=>parse(invalid)).toThrow();
  g.edges.shift();
  expect(missing(g)).toBeDefined();
  expect(()=>parse(g)).toThrow();
});

const sample = () => parseGraph(readFileSync('../tests/contracts/dictionary_sets.json','utf8'));
const parse = (g: Graph) => parseGraph(JSON.stringify(g));

it('fixes declaration order independently of edge order and choice changes',()=>{
  const g = sample(), before = resolveSets(g);
  expect(before.get('game')).toEqual(['G','S']);
  expect(before.get('choice')).toEqual(['G','M','E']);
  g.resourceEdges!.reverse();
  expect(resolveSets(parse(g))).toEqual(before);
  g.resourceSets![0].selected='slot1';
  g.resourceSets![1].slots.reverse();
  expect(resolveSets(parse(g)).get('choice')).toEqual(['S','G']);
  expect(before.get('choice')).toEqual(['G','M','E']);
  expect(() => expand(g)).toThrow(/旧形式/);
});

it('refuses a set on a file-only search, cycle, invalid type, duplicate member and missing or extra slot',()=>{
  const g = sample();
  const edge = {from:{node:'choice',port:'out'},to:{node:'a',port:'dictionary'}};
  expect(connectionError(g,[],edge)).toMatch(/対応していません/);
  const draft = removeNode(g,'M');
  expect(missingSlot(draft)?.node).toBe('extra');
  expect(() => parse(draft)).toThrow(/未接続/);
  expect(parseGraph(JSON.stringify(draft),true)).toEqual(draft);
  const connect = (node: string) => connectionError(draft,[],{from:{node,port:'out'},to:{node:'extra',port:'slot1'}});
  expect(connect('G')).toMatch(/重複/);
  expect(connect('work')).toMatch(/循環/);
  expect(connect('choice')).toMatch(/集合/);
  expect(connect('S')).toBeNull();
  g.resourceSets![1].slots.push('slot2');
  expect(() => parse(g)).toThrow();
});

it('keeps v1/v2 shapes distinct, validates unused alternatives and bounds expansion',()=>{
  const g = sample();
  expect(() => parse({...g,version:2})).toThrow();
  expect(() => parse({...g,resourceSets:undefined})).toThrow();
  const invalid = sample();
  invalid.resourceSets![0].selected='slot1';
  invalid.resources![2].reference='G.tsv';
  expect(() => parse(invalid)).toThrow(/重複/);
  const over = addFile(g,'T','T.tsv');
  over.resourceSets![2].slots.push('slot3','slot4');
  for (const [node,port] of [['T','slot3'],['S','slot4']]) over.resourceEdges!.push({from:{node,port:'out'},to:{node:'work',port}});
  expect(() => parse(over)).toThrow(/4個/);
  const v2 = addFile({version:1,nodes:[],edges:[]},'g','g.tsv');
  expect(parse(removeNode(addSet(v2,'s',false),'s'))).toEqual(v2);
});

it('gives one lattice search every file of a role set in order',()=>{
  const lattice = () => parseGraph(readFileSync('../tests/contracts/dictionary_set_lattice.json','utf8'));
  const g = lattice();
  expect([...latticeBindings(g)]).toEqual([['convert',['words','connection','pos','game']]]);
  expect(dictionaryBindings(g).size).toBe(0);
  expect(resolveRoleSets(g).roles.get('all')).toEqual(['words','connection','posNames','list']);
  expect(missing(g)).toBeUndefined();
  for (const change of [
    (g: Graph) => { delete g.resourceSets![0].roles!.slot1; },
    (g: Graph) => { g.resourceSets![0].roles!.slot2='words'; },
    (g: Graph) => { delete g.resourceSets![1].roles; },
    (g: Graph) => { g.resourceSets![1].roles!.slot1='words'; },
    (g: Graph) => { (g.resourceSets![0].roles as Record<string,string>).slot1='other'; },
    (g: Graph) => { g.nodes[2].kind='experimental.dictionary-exact-merge'; },
  ]) {
    const invalid = lattice();
    change(invalid);
    expect(() => parse(invalid)).toThrow();
  }
  for (let i=4;i<=16;i++) {
    const slot='slot'+i, id='w'+i;
    g.resources!.push({id,kind:'dictionary.file',version:1,reference:id+'.txt'});
    g.resourceSets![0].slots.push(slot);
    g.resourceSets![0].roles![slot]='words';
    g.resourceEdges!.push({from:{node:id,port:'out'},to:{node:'mozc',port:slot}});
  }
  expect(() => parse(g)).toThrow(/16個/);
  expect(latticeBindings(parse(removeSlot(g))).get('convert')).toHaveLength(16);
  const drawn = useSlot(addRoleSet({version:1,nodes:[{id:'c',kind:'text.dictionary-lattice',version:1,config:{sources:[]}}],edges:[]},'s'),'c');
  expect(drawn.nodes[0].config).toBeUndefined();
  expect(missingSlot(drawn)).toEqual({node:'s',port:'slot1'});
  expect(connectionError(drawn,[],{from:{node:'s',port:'out'},to:{node:'c',port:'dictionary'}})).toBeNull();
});
function removeSlot(g: Graph) {
  const next = structuredClone(g), set = next.resourceSets![0];
  const slot = set.slots.pop()!;
  delete set.roles![slot];
  next.resourceEdges = next.resourceEdges!.filter(e => e.to.node!==set.id || e.to.port!==slot);
  next.resources!.pop();
  return next;
}

it('accepts one permission per lattice file only in the set order',async()=>{
  const graph = parseGraph(readFileSync('../tests/contracts/dictionary_set_lattice.json','utf8'));
  const prepare = (files: string[]) => createExternalApi(vi.fn(async()=>new Response(JSON.stringify({ok:true,data:{
    reviewId:'c'.repeat(32),sessionEpoch:'b'.repeat(32),requests:[],missing:[],
    dictionaryInputs:files.map(declaration=>({declaration,consumer:{node:'convert',port:'dictionary'}})),
    dictionarySets:Object.fromEntries(resolveSets(graph)),
  }})))).prepare('a'.repeat(32),graph);
  await expect(prepare(['words','connection','pos','game'])).resolves.toBeDefined();
  for (const files of [['words','connection','pos'],['connection','words','pos','game'],['words','connection','pos','game','game']])
    await expect(prepare(files)).rejects.toMatchObject({code:'external-response'});
});

it('does not accept a reordered Host response',async()=>{
  const graph = sample();
  const orders = Object.fromEntries(resolveSets(graph));
  const client = createExternalApi(vi.fn(async()=>new Response(JSON.stringify({ok:true,data:{
    reviewId:'c'.repeat(32),sessionEpoch:'b'.repeat(32),requests:[],missing:[],dictionaryInputs:[],
    dictionarySets:{...orders,choice:['M','G','E']},
  }}))));
  await expect(client.prepare('a'.repeat(32),graph)).rejects.toMatchObject({code:'external-response'});
});
