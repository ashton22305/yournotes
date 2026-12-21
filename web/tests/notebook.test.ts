import { fireEvent, render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import Notebook from '../src/components/Notebook.svelte';
import { dialogs, json, page, refusal, server } from './server';
import { gone, press, shown, type } from './ui';

const file = (id: string, over = {}) => ({
  id,
  title: `${id}.pdf`,
  label: null,
  type: 'application/pdf',
  status: 'ready',
  progress: { parsed: true, chunks_total: 0, chunks_embedded: 0 },
  error: null,
  link: null,
  ...over,
});
const cited = {
  number: 1,
  file: 'a',
  note: null,
  title: 'a.pdf',
  location: { page: 2 },
};
const answer = {
  id: 'm2',
  role: 'assistant',
  text: null,
  outcome: 'partial',
  incomplete: true,
  claims: [{ id: 'c', text: 'Cells divide.', kind: 'derived', steps: ['step one'], citations: [1, 2] }],
  citations: [cited, { ...cited, number: 2, file: null, title: 'old.pdf' }],
};
const asked = { id: 'm1', role: 'user', text: 'What do cells do?', claims: [], citations: [] };
const event = (name: string, data: unknown) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`;
const result = () =>
  new Response(event('progress', { stage: 'checking', count: 2 }) + event('result', { messages: [asked, answer] }));

/** Until the conversations are in, a question cannot be asked. */
const askable = () =>
  vi.waitFor(() => expect(screen.getByRole('button', { name: 'Ask' }).hasAttribute('disabled')).toBe(false));

const SOURCES = 'GET /api/notebooks/n/sources';
const ASK = 'POST /api/conversations/c/messages';

function open(over: Record<string, unknown> = {}) {
  page('/notebook?id=n');
  const s = server({
    'GET /api/settings': { file_poll_seconds: 0.01 },
    'GET /api/notebooks/n': { id: 'n', name: 'Biology' },
    [SOURCES]: [file('a'), file('b', { status: 'failed', error: 'Damaged.' })],
    'GET /api/notebooks/n/notes': [],
    'GET /api/notebooks/n/conversations': [{ id: 'c', title: null }],
    'GET /api/endpoints': { models: [], shared: { name: 's', model: 's' }, choice: 'shared' },
    'GET /api/conversations/c/messages': [],
    [ASK]: result,
    ...over,
  });
  render(Notebook);
  return s;
}

describe('a notebook: files', () => {
  it('renames, labels and deletes them', async () => {
    const s = open({ 'PATCH /api/sources/a': {}, 'DELETE /api/sources/a': undefined });
    dialogs({ prompt: 'week 1', confirm: true });
    await shown('Damaged.');
    await press('Rename');
    await press('Label');
    await press('Delete', 0);
    await vi.waitFor(() => expect(s.sent('DELETE /api/sources/a')).toHaveLength(1));
    expect(s.sent('PATCH /api/sources/a')).toEqual([{ title: 'week 1' }, { label: 'week 1' }]);
  });

  it('follows one that is being read, and says what Word files lose', async () => {
    const reading = file('w', {
      status: 'processing',
      type: 'application/msword',
      label: 'week 2',
      progress: { chunks_total: 4, chunks_embedded: 1 },
    });
    const s = open({ [SOURCES]: [reading] });
    await shown(/1\s+of 4/);
    await shown(/reading order may differ/);
    await shown('week 2');
    s.routes[SOURCES] = [file('w')];
    await shown('Ready');
  });

  it('uploads each one chosen, and says which was refused', async () => {
    const refused = 'POST /api/notebooks/n/sources?filename=x.zip';
    const s = open({
      [SOURCES]: [],
      'POST /api/notebooks/n/sources?filename=y.txt': {},
      [refused]: refusal('Not that kind.', 422),
    });
    await shown('No files yet.');
    await shown('Add a file or a note and wait for it to be ready.');
    const chosen = [new File(['1'], 'x.zip'), new File(['2'], 'y.txt')];
    await fireEvent.change(screen.getByLabelText('Add file'), { target: { files: chosen } });
    await shown('x.zip: Not that kind.');
    await vi.waitFor(() => expect(s.sent('POST /api/notebooks/n/sources?filename=y.txt')).toHaveLength(1));
  });

  it('says when a change to a file fails', async () => {
    open({ 'DELETE /api/sources/a': refusal('Busy.') });
    dialogs({ confirm: true });
    await press('Delete', 0);
    await shown('Busy.');
  });
});

describe('a notebook: links', () => {
  const ADD = 'POST /api/notebooks/n/links';
  const REFRESH = 'POST /api/links/l/refresh';
  const linked = (over = {}) => file('w', { title: 'x.example/a', type: 'text/html', link: kept(), ...over });
  const kept = (over = {}) => ({ id: 'l', url: 'https://x.example/a', error: null, searchable: false, ...over });
  const address = () => screen.getByLabelText('Link to a page or file');
  const refreshing = () => screen.getByRole('button', { name: 'Refresh' });

  it('adds one, and says why when it is refused', async () => {
    const s = open({ [SOURCES]: [], [ADD]: refusal('Not allowed.', 403) });
    await shown('No files yet.');
    await type('Link to a page or file', 'https://x.example/a');
    await press('Add link');
    await shown('Not allowed.');
    s.routes[ADD] = linked();
    s.routes[SOURCES] = [linked()];
    await press('Add link');
    await shown('x.example/a');
    expect(s.sent(ADD)).toEqual([{ url: 'https://x.example/a' }, { url: 'https://x.example/a' }]);
    expect((address() as HTMLInputElement).value).toBe('');
    expect(gone('Not allowed.')).toBe(true);
    expect(screen.getByRole('link', { name: 'x.example/a' }).getAttribute('href')).toBe('/viewer?file=w');
    expect(screen.getByRole('link', { name: 'Original page' }).getAttribute('href')).toBe('https://x.example/a');
  });

  it('fetches it again when asked, and says when nothing changed or it fails', async () => {
    const s = open({ [SOURCES]: [linked()], [REFRESH]: linked() });
    await press('Refresh');
    await shown('No change since it was saved.');
    s.routes[REFRESH] = refusal('Gone.', 422);
    await press('Refresh');
    await shown('Gone.');
    s.routes[REFRESH] = { ...linked(), id: 'x' };
    s.routes[SOURCES] = [linked({ status: 'queued' })];
    await press('Refresh');
    await vi.waitFor(() => expect(refreshing().hasAttribute('disabled')).toBe(true));
    expect(gone('No change since it was saved.')).toBe(true);
  });

  it('opens a linked file of another kind as it is, and can retry a failed one', async () => {
    open({ [SOURCES]: [linked({ type: 'application/pdf', status: 'failed', error: 'Damaged.' })] });
    await shown('Damaged.');
    expect(screen.getByRole('link', { name: 'x.example/a' }).getAttribute('href')).toBe('/api/sources/w/original');
    expect(refreshing().hasAttribute('disabled')).toBe(false);
  });
});

describe('a notebook: a link with an older copy', () => {
  const kept = { id: 'l', url: 'https://x.example/a', newer: false };

  it('says why the last refresh failed beside the copy that is kept', async () => {
    const link = { ...kept, error: 'No text was found.', searchable: true };
    open({ 'GET /api/notebooks/n/sources': [file('w', { title: 'x.example/a', link })] });
    await shown('The last refresh failed: No text was found.');
  });

  it('can be asked about while a newer copy is read', async () => {
    const link = { ...kept, error: null, searchable: true };
    open({ 'GET /api/notebooks/n/sources': [file('w', { title: 'x.example/a', status: 'queued', link })] });
    await askable();
    expect(gone('The last refresh failed')).toBe(true);
  });
});

describe('a notebook: questions', () => {
  it('waits for the conversations before a question can be asked', async () => {
    let finish: (reply: Response) => void = () => {};
    const s = open({ 'GET /api/notebooks/n/conversations': () => new Promise<Response>((done) => (finish = done)) });
    await shown('a.pdf');
    await type('Question', 'Too soon?');
    await press('Ask');
    await fireEvent.keyDown(screen.getByLabelText('Question'), { key: 'Enter' });
    expect(s.sent('POST /api/notebooks/n/conversations')).toHaveLength(0);
    finish(json([{ id: 'c', title: null }]));
    await vi.waitFor(() => expect(screen.getByRole('button', { name: 'Ask' }).hasAttribute('disabled')).toBe(false));
  });

  it('shows the answer with its citations', async () => {
    open();
    await askable();
    await type('Question', 'What do cells do?');
    await press('Ask');
    await shown('Cells divide.');
    expect(screen.getByRole('link', { name: 'a.pdf, page 2' }).getAttribute('href')).toBe(
      '/api/sources/a/original#page=2',
    );
    await shown('old.pdf, page 2');
    await shown('Your material only covers part of this.');
    await shown("Some of the answer couldn't be verified and was left out.");
    await shown('step one');
  });

  it('starts a conversation with the first question, on Enter', async () => {
    const s = open({
      'GET /api/notebooks/n/conversations': [],
      'POST /api/notebooks/n/conversations': { id: 'c', title: null },
      [ASK]: () => new Response(event('result', { messages: [{ ...answer, outcome: 'not_in_material' }] })),
    });
    await askable();
    await type('Question', 'Anything?');
    await fireEvent.keyDown(screen.getByLabelText('Question'), { key: 'a' });
    await fireEvent.keyDown(screen.getByLabelText('Question'), { key: 'Enter', shiftKey: true });
    await fireEvent.keyDown(screen.getByLabelText('Question'), { key: 'Enter' });
    await shown("Your material doesn't cover this.");
    expect(s.sent('POST /api/notebooks/n/conversations')).toHaveLength(1);
  });

  it('keeps the question and offers to ask again after a failure', async () => {
    const s = open({ [ASK]: () => json({ code: 'unavailable', message: 'The model is down.', retryable: true }, 503) });
    await askable();
    await type('Question', 'Why?');
    await press('Ask');
    await shown('The model is down.');
    s.routes[ASK] = result;
    await press('Ask again');
    await shown('Cells divide.');
  });

  it('switches between conversations and deletes one', async () => {
    const s = open({ 'GET /api/conversations/c/messages': [asked], 'DELETE /api/conversations/c': refusal('No.') });
    dialogs({ confirm: true });
    await shown('What do cells do?');
    await press('Delete', 2);
    await shown('No.');
    s.routes['DELETE /api/conversations/c'] = undefined;
    await press('Delete', 2);
    await vi.waitFor(() => expect(gone('What do cells do?')).toBe(true));
    await fireEvent.change(screen.getByLabelText('Conversation', { selector: 'select' }), { target: { value: '' } });
  });

  it('sends people with no model to Settings, and says when the notebook is not theirs', async () => {
    const s = open({ 'GET /api/endpoints': { models: [], shared: null, choice: 'shared' } });
    await shown('Choose a model in Settings');
    s.routes['GET /api/notebooks/n'] = refusal('Not found.', 404);
    render(Notebook);
    await shown('Not found.');
  });
});

describe('a notebook: notes', () => {
  const note = { id: '1', title: 'Week 1', status: 'failed', error: 'Empty.' };

  it('writes a note with a preview, saves it, and returns to the conversation', async () => {
    const s = open({ 'POST /api/notebooks/n/notes': { id: '1' } });
    await press('New note');
    await type('Title', 'Week 1');
    await type('Text', '# Cells\ntext\n\n- a\n\n1. b');
    await shown('Unsaved changes');
    await shown('Cells');
    await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await shown('Saved');
    await press('Close');
    await press('Files and notes');
    await press('Conversation');
    expect(s.sent('POST /api/notebooks/n/notes')).toHaveLength(1);
  });

  it('opens one, warns before the page is left, and deletes it', async () => {
    const s = open({
      'GET /api/notebooks/n/notes': [note],
      'GET /api/notes/1': { ...note, body: 'b' },
      'DELETE /api/notes/1': undefined,
    });
    await shown('Empty.');
    await press('Edit');
    await shown('Saved');
    const leave = () => window.dispatchEvent(new Event('beforeunload', { cancelable: true }));
    expect(leave()).toBe(true);
    await type('Title', 'changed');
    expect(leave()).toBe(false);
    dialogs({ confirm: true });
    await press('Delete', 2);
    await vi.waitFor(() => expect(s.sent('DELETE /api/notes/1')).toHaveLength(1));
  });
});
