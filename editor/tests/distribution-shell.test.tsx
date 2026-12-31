// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DistributionShell } from '../src/DistributionShell';
import { DRAFT_STORAGE } from '../src/draftStorage';
import { saveJson } from '../src/saveJson';
vi.mock('../src/saveJson', () => ({ saveJson: vi.fn(async () => true) }));
const graph = { version: 1, nodes: [], edges: [] };
const answer = (status: number) => vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status })));
beforeEach(() => { localStorage.clear();vi.mocked(saveJson).mockClear(); });
afterEach(() => { cleanup();vi.unstubAllGlobals(); });
describe('a page without the key of this launch (#524)', () => {
  it('explains the dedicated window and still saves the draft left in this browser', async () => {
    localStorage.setItem(DRAFT_STORAGE, JSON.stringify({ graph, positions: {}, name: 'old' }));
    answer(403);
    // The Editor replaces the stored draft while it is mounted; the earlier one must be kept.
    const Editor = () => { localStorage.setItem(DRAFT_STORAGE, '{"graph":{"replaced":true}}');return <p>editor</p>; };
    render(<DistributionShell><Editor /></DistributionShell>);
    fireEvent.click(await screen.findByRole('button', { name: '下書きを JSON で保存' }));
    expect(saveJson).toHaveBeenCalledWith('old.json', JSON.stringify(graph, null, 2) + '\n');
    expect(screen.getByText(/専用ウィンドウで使って/)).toBeTruthy();
    expect(screen.queryByText('editor')).toBeNull();
  });
  it('offers no download without a draft', async () => {
    answer(403);render(<DistributionShell><p>editor</p></DistributionShell>);
    await screen.findByText(/専用ウィンドウで使って/);
    expect(screen.queryByRole('button')).toBeNull();
  });
  it('keeps the Editor when the window is authorized', async () => {
    answer(200);render(<DistributionShell><p>editor</p></DistributionShell>);
    await vi.waitFor(() => expect(fetch).toHaveBeenCalled());
    expect(screen.getByText('editor')).toBeTruthy();
  });
});
