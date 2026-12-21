import { fireEvent, render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import Notebook from '../src/components/Notebook.svelte';
import { Quizzes, type Quiz } from '../src/lib/quizzes.svelte';
import { dialogs, held, page, refusal, server } from './server';
import { gone, press, shown, type } from './ui';

const file = (id: string, status = 'ready') => ({
  id,
  title: `${id}.pdf`,
  label: null,
  type: 'application/pdf',
  status,
  progress: { parsed: true, chunks_total: 0, chunks_embedded: 0 },
  error: null,
});
const quiz = (id: string, over = {}) => ({
  id,
  title: `On ${id}`,
  requested: 2,
  questions: 2,
  status: 'ready',
  error: null,
  created: '2026-01-01T10:00:00Z',
  ...over,
});
const question = (id: string, number: number, over = {}) => ({
  id,
  number,
  text: `What is ${id}?`,
  options: ['first', 'second'],
  mark: null,
  answer: null,
  ...over,
});
const cited = { number: 1, file: 'a', note: null, title: 'a.pdf', location: { page: 2 } };
const answer = (choice: number, correct: number) => ({ choice, correct, citations: [cited] });
const attempt = { id: 't', quiz: 'q', title: 'On q', questions: [question('x', 1), question('y', 2)] };
const sitting = { id: 't', answered: 2, correct: 1, created: '2026-01-02T10:00:00Z' };

const LIST = 'GET /api/notebooks/n/quizzes';
const MAKE = 'POST /api/notebooks/n/quizzes';
const ANSWERS = 'POST /api/attempts/t/answers';

function open(over: Record<string, unknown> = {}) {
  page('/notebook?id=n');
  const s = server({
    'GET /api/settings': { file_poll_seconds: 0.01, quiz_questions: { default: 5, max: 20 } },
    'GET /api/notebooks/n': { id: 'n', name: 'Biology' },
    'GET /api/notebooks/n/sources': [file('a'), file('b'), file('c', 'failed')],
    'GET /api/notebooks/n/notes': [{ id: 'm', title: 'Week 1', status: 'ready', error: null }],
    'GET /api/notes/m': { id: 'm', title: 'Week 1', status: 'ready', error: null, body: 'text' },
    'GET /api/notebooks/n/conversations': [],
    'GET /api/endpoints': { models: [], shared: { name: 's', model: 's' }, choice: 'shared' },
    [LIST]: [quiz('q')],
    'GET /api/quizzes/q': { ...quiz('q'), attempts: [sitting] },
    'POST /api/quizzes/q/attempts': attempt,
    'GET /api/attempts/t': { ...attempt, questions: [question('x', 1, { mark: 'changed', answer: answer(1, 0) })] },
    ...over,
  });
  render(Notebook);
  return s;
}

const ticks = () => screen.getAllByRole('checkbox').map((c) => (c as HTMLInputElement).checked);

describe('making a quiz', () => {
  it('starts with every ready file and note ticked, and sends those left ticked', async () => {
    const s = open({ [MAKE]: quiz('q') });
    await press('New quiz');
    expect(ticks()).toEqual([true, true, true]);
    await fireEvent.click(screen.getByLabelText('b.pdf'));
    await type('Questions', '2');
    await press('Make quiz');
    await shown('Past attempts');
    expect(s.sent(MAKE)).toEqual([{ count: 2, files: ['a'], notes: ['m'] }]);
  });

  it('asks for the usual number, and for something to be ticked', async () => {
    const s = open({ [MAKE]: refusal('Choose a model in Settings before making a quiz.') });
    await press('New quiz');
    const make = screen.getByRole('button', { name: 'Make quiz' });
    for (const name of ['a.pdf', 'b.pdf', 'Week 1']) await fireEvent.click(screen.getByLabelText(name));
    expect(make.hasAttribute('disabled')).toBe(true);
    await fireEvent.click(screen.getByLabelText('a.pdf'));
    await press('Make quiz');
    await shown('Choose a model in Settings before making a quiz.');
    expect(s.sent(MAKE)).toEqual([{ count: 5, files: ['a'], notes: [] }]);
  });

  it('follows one that is being made until it is ready, or says why it failed', async () => {
    const s = open({
      [LIST]: [quiz('q', { status: 'processing', questions: 0 }), quiz('f', { status: 'failed', error: 'No text.' })],
    });
    await shown('No text.');
    await press('Open');
    await shown('Making 2 questions. You can leave this and come back.');
    s.routes[LIST] = [quiz('q', { questions: 1 })];
    await shown('Only 1 of 2 questions could be checked against your material.');
    await shown('1 question');
  });

  it('shows why a failed quiz failed when it is opened', async () => {
    open({
      [LIST]: [quiz('q', { status: 'failed', error: 'No text.' })],
      'GET /api/quizzes/q': { attempts: [] },
    });
    await press('Open');
    await vi.waitFor(() => expect(screen.getAllByText('No text.')).toHaveLength(2));
  });
});

const radios = (option: number) => screen.getAllByRole('radio')[option];

describe('taking a quiz', () => {
  it('shows the key and the source only once a question is answered', async () => {
    const s = open({ [ANSWERS]: question('x', 1, { answer: answer(1, 1) }) });
    await press('Open');
    await press('Take the quiz');
    await shown('1. What is x?');
    expect([gone('Correct.'), screen.queryByRole('link', { name: /page 2/ })]).toEqual([true, null]);
    await fireEvent.click(radios(1));
    await press('Check answer');
    await shown('Your answer, correct');
    expect(s.sent(ANSWERS)).toEqual([{ question: 'x', choice: 1 }]);
    expect(screen.getByRole('link', { name: 'a.pdf, page 2' }).getAttribute('href')).toContain('#page=2');
    await shown('1 correct, 1 of 2 answered');
    expect(screen.getAllByRole('button', { name: 'Check answer' })).toHaveLength(1);
  });

  it('keeps past attempts, and shows a wrong answer and a changed source in them', async () => {
    open();
    await press('Open');
    await shown(/1 correct, 2 of 2 answered/);
    await press('Open attempt');
    await shown('Not right.');
    await shown('Your answer, wrong');
    await shown('Correct answer');
    await shown('A note or link this question came from has changed since it was made.');
    await press('Back to the quiz');
    await shown('Past attempts');
  });

  it('says when an answer could not be saved', async () => {
    open({ [ANSWERS]: refusal('That question is already answered.') });
    await press('Open');
    await press('Take the quiz');
    await shown('1. What is x?');
    await fireEvent.click(radios(0));
    await press('Check answer');
    await shown('That question is already answered.');
  });

  it('says in the list when one could not be deleted', async () => {
    open({ 'DELETE /api/quizzes/q': refusal('Try later.') });
    dialogs({ confirm: true });
    await shown('On q');
    await press('Delete', 4);
    await shown('Try later.');
  });

  it('is deleted after asking', async () => {
    const s = open({ 'DELETE /api/quizzes/q': undefined });
    await press('Open');
    dialogs({ confirm: false });
    await press('Delete', 4);
    dialogs({ confirm: true });
    s.routes[LIST] = [];
    await press('Delete', 4);
    await shown('No quizzes yet.');
    expect(s.sent('DELETE /api/quizzes/q')).toHaveLength(1);
  });
});

describe('a quiz beside the rest', () => {
  it('takes the place of a note, unless its changes are to be kept', async () => {
    open();
    await press('Edit');
    await screen.findByLabelText('Title');
    await type('Title', 'unsaved');
    dialogs({ confirm: false });
    await press('New quiz');
    expect(screen.queryByRole('button', { name: 'Close quiz' })).toBeNull();
    dialogs({ confirm: true });
    await press('New quiz');
    await press('Close quiz');
    await press('New quiz');
    await press('Edit');
    await vi.waitFor(() => expect(screen.queryByRole('button', { name: 'Close quiz' })).toBeNull());
  });
});

describe('replies that come late', () => {
  const detail = { attempts: [] };
  const card = (id: string) => quiz(id) as Quiz;

  it('do not take the place of what was asked for since', async () => {
    const [first, sitting] = [held(), held()];
    server({ 'GET /api/quizzes/a': first.route, 'GET /api/quizzes/b': detail, 'GET /api/attempts/t': sitting.route });
    const quizzes = new Quizzes('n');
    const slow = quizzes.open('a');
    await quizzes.open('b');
    first.send(detail);
    await slow;
    expect(quizzes.view).toMatchObject({ name: 'quiz', id: 'b' });
    const review = quizzes.review('t');
    expect(quizzes.busy).toBe(true);
    quizzes.close();
    sitting.send(attempt);
    await review;
    expect([quizzes.view, quizzes.busy]).toEqual([null, false]);
  });

  it('do not bring back a list from before', async () => {
    const old = held();
    const s = server({ [LIST]: old.route });
    const quizzes = new Quizzes('n');
    const slow = quizzes.load();
    s.routes[LIST] = [];
    await quizzes.load();
    old.send([quiz('q')]);
    await slow;
    expect(quizzes.list).toEqual([]);
  });

  it('closes only what was deleted, or is about to be shown', async () => {
    const late = held();
    const s = server({
      [LIST]: [],
      'GET /api/quizzes/a': detail,
      'GET /api/quizzes/b': late.route,
      'POST /api/quizzes/q/attempts': attempt,
      'DELETE /api/quizzes/a': undefined,
      'DELETE /api/quizzes/b': undefined,
      'DELETE /api/quizzes/q': undefined,
    });
    dialogs({ confirm: true });
    const quizzes = new Quizzes('n');
    await quizzes.open('a');
    await quizzes.remove(card('b'));
    expect(quizzes.view).toMatchObject({ id: 'a' });
    const opening = quizzes.open('b');
    await quizzes.remove(card('b'));
    late.send(detail);
    await opening;
    expect([quizzes.view, quizzes.busy], 'the deleted one does not arrive').toMatchObject([{ id: 'a' }, false]);
    // A held reply is answered once.
    s.routes['GET /api/quizzes/b'] = detail;
    await quizzes.open('a');
    const next = quizzes.open('b');
    await quizzes.remove(card('a'));
    await next;
    expect(quizzes.view, 'another on its way is left to arrive').toMatchObject({ id: 'b' });
    await quizzes.start('q');
    await quizzes.remove(card('a'));
    expect(quizzes.view).toMatchObject({ name: 'attempt' });
    await quizzes.remove(card('q'));
    expect(quizzes.view).toBeNull();
  });
});
