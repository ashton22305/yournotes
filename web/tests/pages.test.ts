import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import Notebooks from '../src/components/Notebooks.svelte';
import Viewer from '../src/components/Viewer.svelte';
import { dialogs, page, refusal, server } from './server';
import { gone, press, shown, type } from './ui';

const LIST = 'GET /api/notebooks';
const bio = { id: 'n', name: 'Biology', created: '2026-01-02T00:00:00Z' };

describe('the list of notebooks', () => {
  it('lists, renames and deletes them', async () => {
    const s = server({ [LIST]: [bio], 'PATCH /api/notebooks/n': bio, 'DELETE /api/notebooks/n': undefined });
    dialogs({ prompt: 'Cells', confirm: true });
    render(Notebooks);
    await press('Rename');
    await press('Delete');
    await vi.waitFor(() => expect(s.sent('DELETE /api/notebooks/n')).toHaveLength(1));
    expect(s.sent('PATCH /api/notebooks/n')).toEqual([{ name: 'Cells' }]);
  });

  it('does nothing when the person thinks better of it', async () => {
    const s = server({ [LIST]: [bio] });
    dialogs({ prompt: null, confirm: false });
    render(Notebooks);
    await press('Rename');
    await press('Delete');
    expect(s.sent('PATCH /api/notebooks/n')).toHaveLength(0);
    expect(s.sent('DELETE /api/notebooks/n')).toHaveLength(0);
  });

  it('makes one and opens it, or says why not', async () => {
    const assign = page('/');
    const s = server({ [LIST]: [], 'POST /api/notebooks': { id: 'new' } });
    render(Notebooks);
    await shown('No notebooks yet.');
    await type('Name', 'Physics');
    await press('New notebook');
    await press('New notebook');
    await vi.waitFor(() => expect(assign).toHaveBeenCalledWith('/notebook?id=new'));
    expect(s.sent('POST /api/notebooks')).toHaveLength(1);
    s.routes['POST /api/notebooks'] = refusal('Too many.');
    window.dispatchEvent(new Event('pageshow'));
    await press('New notebook');
    await shown('Too many.');
  });
});

describe('the viewer', () => {
  const units = [
    { location: { heading: 'Cells', paragraph: 1 }, text: 'first' },
    { location: { slide: 2 }, text: 'second' },
  ];
  const WORD = 'application/msword';

  it('shows a file as text, with the cited place marked', async () => {
    const reveal = vi.fn();
    Element.prototype.scrollIntoView = reveal;
    page(`/viewer?file=f&at=${encodeURIComponent('{"slide":2}')}`);
    server({ 'GET /api/sources/f/text': { title: 'Week 1', units }, 'GET /api/sources/f': { type: WORD } });
    render(Viewer);
    await shown('Cited here: slide 2');
    expect(screen.getByRole('link', { name: 'Download' }).getAttribute('href')).toBe('/api/sources/f/original');
    await shown(/reading order may differ/);
    await shown('Cells');
    expect(reveal).toHaveBeenCalled();
  });

  it('says where a saved copy of a link came from', async () => {
    const link = { id: 'l', url: 'https://x.example/a', newer: true };
    const file = { type: 'text/html', link, created: '2026-12-01T10:00:00Z' };
    page('/viewer?file=f');
    const s = server({ 'GET /api/sources/f/text': { title: 'x', units: [] }, 'GET /api/sources/f': file });
    render(Viewer);
    await shown('A newer copy of this link exists.');
    await shown(/^Saved from a link /);
    await shown('Images on web pages are not read.');
    expect(screen.getByRole('link', { name: 'Original page' }).getAttribute('href')).toBe(link.url);
    s.routes['GET /api/sources/f'] = { ...file, type: 'application/pdf', link: { ...link, newer: false } };
    render(Viewer);
    await shown('This is the latest copy.');
  });

  it('shows the version of a note that was cited', async () => {
    page('/viewer?note=n&version=v');
    const version = { title: 'Mine', units: [units[1]], created: '2026-01-02T00:00:00Z', newer: true };
    const s = server({ 'GET /api/notes/n/versions/v': version });
    render(Viewer);
    await shown('A newer version of this note exists.');
    expect(gone('Download')).toBe(true);
    s.routes['GET /api/notes/n/versions/v'] = { ...version, newer: false };
    render(Viewer);
    await shown('This is the current version.');
  });

  it('says when there is nothing to show', async () => {
    page('/viewer');
    server({ 'GET /api/sources//text': refusal('Not found.', 404), 'GET /api/sources/': refusal('Not found.', 404) });
    render(Viewer);
    await shown('Not found.');
  });
});
