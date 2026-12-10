(async () => {
  const button = (label, root = document) => [...root.querySelectorAll('button')]
    .find(candidate => candidate.textContent.trim() === label);
  const waitFor = async (read, step) => {
    const deadline = Date.now() + 30_000;
    while (Date.now() < deadline) {
      const value = read();
      if (value) return value;
      await new Promise(resolve => setTimeout(resolve, 50));
    }
    const detail = [...document.querySelectorAll('[role=alert]')]
      .map(alert => alert.textContent.trim()).filter(Boolean).join(' / ');
    throw new Error(detail ? step + ' (' + detail + ')' : step);
  };
  const click = async (label, root) => {
    const control = await waitFor(() => {
      const candidate = button(label, root);
      return candidate && !candidate.disabled && candidate;
    }, 'button unavailable: ' + label);
    control.click();
  };
  const setText = (field, value) => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  };

  await waitFor(() => document.querySelector('.document-name input')?.value === 'official-dictionary.json',
    'initial graph unavailable');
  const panel = await waitFor(() => document.querySelector('.external-execution'), 'execution panel unavailable');
  await click('実行Hostに接続', panel);
  const input = await waitFor(() => document.querySelector('textarea[aria-label="input 入力テキスト"]'),
    'official graph input unavailable after connecting');
  setText(input, 'kousui');
  await click('グラフを確認', panel);
  const review = await waitFor(() => panel.querySelector('section[aria-label="実行の承認"]'), 'consent review unavailable');
  const activate = button('このグラフへ切替', review);
  const missing = [...review.querySelectorAll('input[type=checkbox]:enabled')];
  if (!activate?.disabled || missing.length === 0 || missing.some(input => input.checked)) {
    throw new Error('fresh consent did not block activation');
  }
  missing.forEach(input => input.click());
  await click('選択した操作の許可を保存', review);
  await click('このグラフへ切替', review);
  const outputOptions = await waitFor(() => {
    const labels = [...panel.querySelectorAll('.v3-options details label')];
    return labels.some(label => label.textContent.trim() === 'result.out') && labels;
  }, 'dictionary output unavailable');
  for (const option of outputOptions) {
    const checkbox = option.querySelector('input[type=checkbox]');
    if (checkbox.checked !== (option.textContent.trim() === 'result.out')) checkbox.click();
  }
  await click('承認済みグラフを実行', panel);
  await waitFor(() => panel.querySelector('[data-testid="v3-output-value"]')?.textContent === '降水',
    'expected dictionary output did not appear');
  document.title = 'editor-ui:converted';

  await click('グラフ JSON');
  const raw = await waitFor(() => document.querySelector('textarea[aria-label="グラフ JSON"]'), 'graph JSON unavailable');
  const graph = JSON.parse(raw.value);
  graph.nodes = graph.nodes.filter(node => node.id === 'input' || node.id === 'hiragana');
  graph.edges = graph.edges.filter(edge => edge.from.node === 'input' && edge.to.node === 'hiragana');
  graph.nodes.push({ id: 'ime-output', kind: 'ime.output', version: 1 });
  graph.edges.push({ from: { node: 'hiragana', port: 'out' }, to: { node: 'ime-output', port: 'text' } });
  setText(raw, JSON.stringify(graph));
  await click('JSON を適用');
  await click('IME構成');
  const dialog = await waitFor(() => document.querySelector('.ime-profile-dialog'), 'IME profile dialog unavailable');
  for (const [label, command] of [['Space', ''], ['Enter', ''], ['↑', 'convert'], ['↓', 'commit']]) {
    const binding = await waitFor(() => {
      const field = dialog.querySelector(`select[aria-label="未確定入力中の ${label}"]`);
      return field && !field.matches(':disabled') && field;
    }, 'key binding unavailable: ' + label);
    binding.value = command;
    binding.dispatchEvent(new Event('change', { bubbles: true }));
  }
  await click('IME用に保存', dialog);
  await waitFor(() => dialog.querySelector('[role=status]')?.textContent === 'IME構成を保存しました。',
    'IME profile was not saved');
  document.title = 'editor-ui:profile-saved';
})().catch(error => { document.title = 'editor-ui:error:' + error.message; });
