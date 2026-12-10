(async () => {
  const button = label => [...document.querySelectorAll('button')]
    .find(button => button.textContent.trim() === label && !button.disabled);
  const waitFor = async (read, message) => {
    const expires = Date.now() + 8_000;
    while (Date.now() < expires) {
      const value = read();
      if (value) return value;
      await new Promise(resolve => setTimeout(resolve, 40));
    }
    throw new Error(message);
  };

  const original = {
    version: 1,
    nodes: [{ id: 'probe-original', kind: 'demo.identity', version: 1 }],
    edges: [],
  };
  const picker = await waitFor(
    () => document.querySelector('.file-actions input[type=file][accept*=".json"]'),
    'Editor file input unavailable');
  const documentName = () => document.querySelector('.document-name input')?.value;
  await waitFor(() => documentName() === 'official-dictionary.json',
    'Initial sample did not finish loading');
  const files = new DataTransfer();
  files.items.add(new File([JSON.stringify(original)], 'probe-graph.json', { type: 'application/json' }));
  picker.files = files.files;
  if (picker.files[0]?.name !== 'probe-graph.json') throw new Error('Synthetic selection was not set');
  picker.dispatchEvent(new Event('change', { bubbles: true }));
  if (picker.files.length !== 0) throw new Error('Editor did not consume the synthetic selection');
  await waitFor(() => documentName() === 'probe-graph.json',
    'Editor did not open the imported document').catch(error => {
    const details = document.querySelector('.toast[role=status], [role=alert]')?.textContent;
    throw Error(details ? error.message + ' (' + details.trim() + ')' : error.message);
  });

  (await waitFor(() => button('グラフ JSON'), 'Graph JSON tab unavailable')).click();
  const text = await waitFor(() => document.querySelector('textarea[aria-label="グラフ JSON"]'),
    'Graph JSON editor unavailable');
  const graph = JSON.parse(text.value);
  if (graph.nodes[0]?.id !== 'probe-original') throw new Error('Imported node missing');
  graph.nodes[0].id = 'probe-edited';
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(text, JSON.stringify(graph));
  text.dispatchEvent(new Event('input', { bubbles: true }));
  (await waitFor(() => button('JSON を適用'), 'Apply button did not enable after editing')).click();
  (await waitFor(() => button('保存'), 'Save button did not enable after applying')).click();
})().catch(error => { document.title = 'graph-fixture-error:' + error.message; });
