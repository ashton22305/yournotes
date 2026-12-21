import { describe, expect, it } from 'vitest';
import { Notes } from '../src/lib/notes.svelte';
import { dialogs, json, refusal, server } from './server';

const LIST = 'GET /api/notebooks/n/notes';
const ADD = 'POST /api/notebooks/n/notes';
const one = { id: '1', title: 'Week 1', status: 'ready', error: null };

function routes(over: Record<string, unknown> = {}) {
  return server({
    [LIST]: [one],
    [ADD]: { id: '1' },
    'GET /api/notes/1': { ...one, body: 'text' },
    'PATCH /api/notes/1': { id: '1' },
    'DELETE /api/notes/1': undefined,
    ...over,
  });
}

describe('notes', () => {
  it('creates, saves and reopens a note', async () => {
    const s = routes();
    const notes = new Notes('n');
    notes.create();
    Object.assign(notes.draft ?? {}, { title: 'Week 1', body: 'text' });
    expect(notes.dirty).toBe(true);
    await notes.save();
    expect([notes.dirty, notes.draft?.id, notes.ready]).toEqual([false, '1', true]);
    Object.assign(notes.draft ?? {}, { body: 'more' });
    await notes.save();
    expect(s.sent('PATCH /api/notes/1')).toEqual([{ title: 'Week 1', body: 'more' }]);
    notes.close();
    await notes.open('1');
    expect(notes.draft).toMatchObject({ id: '1', body: 'text' });
  });

  it('asks before throwing away unsaved changes', async () => {
    routes();
    dialogs({ confirm: false });
    const notes = new Notes('n');
    notes.create();
    Object.assign(notes.draft ?? {}, { title: 'unsaved' });
    notes.close();
    notes.create();
    await notes.open('1');
    expect(notes.draft?.title).toBe('unsaved');
    dialogs({ confirm: true });
    notes.close();
    expect(notes.draft).toBeNull();
  });

  it('keeps what was typed while a save was on its way', async () => {
    let finish: (reply: Response) => void = () => {};
    routes({ [ADD]: () => new Promise<Response>((done) => (finish = done)) });
    const notes = new Notes('n');
    notes.create();
    Object.assign(notes.draft ?? {}, { title: 'a', body: 'first' });
    const saving = notes.save();
    await notes.save();
    Object.assign(notes.draft ?? {}, { body: 'typed since' });
    finish(json({ id: '1' }));
    await saving;
    expect([notes.dirty, notes.draft?.body, notes.saving]).toEqual([true, 'typed since', false]);
  });

  it('opens what was asked for last, without losing typing done while it loaded', async () => {
    const waiting: ((reply: Response) => void)[] = [];
    const later = () => new Promise<Response>((done) => waiting.push(done));
    routes({ 'GET /api/notes/2': later, 'GET /api/notes/3': later });
    const notes = new Notes('n');
    const opens = [notes.open('2'), notes.open('3')];
    waiting[1](json({ ...one, id: '3', body: 'three' }));
    await opens[1];
    waiting[0](json({ ...one, id: '2', body: 'two' }));
    await opens[0];
    expect(notes.draft?.id).toBe('3');
    const slow = notes.open('2');
    Object.assign(notes.draft ?? {}, { body: 'typed since' });
    dialogs({ confirm: false });
    waiting[2](json({ ...one, id: '2', body: 'two' }));
    await slow;
    expect(notes.draft).toMatchObject({ id: '3', body: 'typed since' });
  });

  it('says nothing about an overtaken note that failed', async () => {
    let finish: (reply: Response) => void = () => {};
    routes({ 'GET /api/notes/2': () => new Promise<Response>((done) => (finish = done)) });
    const notes = new Notes('n');
    const slow = notes.open('2');
    await notes.open('1');
    finish(json({ code: 'not_found', message: 'Gone.' }, 404));
    await slow;
    expect([notes.listError, notes.draft?.id]).toEqual(['', '1']);
  });

  it('does not let a slow list bring back what was deleted', async () => {
    const waiting: ((reply: Response) => void)[] = [];
    routes({ [LIST]: () => new Promise<Response>((done) => waiting.push(done)) });
    const notes = new Notes('n');
    const polls = [notes.load(), notes.load()];
    waiting[1](json([]));
    await polls[1];
    waiting[0](json([one]));
    await polls[0];
    expect(notes.list).toEqual([]);
  });

  it('reports what went wrong where it happened', async () => {
    routes({ [ADD]: refusal('Too long.'), 'GET /api/notes/1': refusal('Gone.') });
    const notes = new Notes('n');
    await notes.save();
    notes.create();
    Object.assign(notes.draft ?? {}, { title: 'a' });
    await notes.save();
    expect(notes.saveError).toBe('Too long.');
    dialogs({ confirm: true });
    await notes.open('1');
    expect(notes.listError).toBe('Gone.');
  });

  it('deletes a note after asking, and closes it if it was open', async () => {
    const s = routes();
    const notes = new Notes('n');
    await notes.open('1');
    dialogs({ confirm: false });
    await notes.remove({ id: '1', title: 'Week 1', status: 'ready', error: null });
    dialogs({ confirm: true });
    await notes.remove({ id: '1', title: 'Week 1', status: 'ready', error: null });
    expect([notes.draft, s.sent('DELETE /api/notes/1').length]).toEqual([null, 1]);
  });
});
