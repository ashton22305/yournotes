// The quizzes of one notebook, and the one on screen.
import { api, message, type Citation } from './api';
import { latest } from './latest';

export type Quiz = {
  id: string;
  title: string;
  requested: number;
  /** How many it has: it may be fewer than were asked for. */
  questions: number;
  status: 'processing' | 'ready' | 'failed';
  error: string | null;
  created: string;
};
type Sitting = { id: string; answered: number; correct: number; created: string };
export type Question = {
  id: string;
  number: number;
  text: string;
  options: string[];
  mark: 'changed' | 'deleted' | null;
  /** Only once answered: the key and the sources are not sent before. */
  answer: { choice: number; correct: number; citations: Citation[] } | null;
};
export type Attempt = { id: string; quiz: string; title: string; questions: Question[] };
type Material = { count: number; files: string[]; notes: string[] };
type View = { name: 'new' } | { name: 'quiz'; id: string; attempts: Sitting[] } | { name: 'attempt'; attempt: Attempt };

export class Quizzes {
  list = $state<Quiz[]>([]);
  view = $state<View | null>(null);
  error = $state('');
  busy = $state(false);
  processing = $derived(this.list.some((q) => q.status === 'processing'));

  // What is on screen is settled by the last thing asked for: a reply to an earlier one is dropped.
  #turn = 0;
  /** The quiz being opened, until it is. */
  #target: string | null = null;

  constructor(private readonly notebook: string) {}

  async #run(work: (current: () => boolean) => Promise<unknown>, target: string | null = null) {
    const turn = ++this.#turn;
    const current = () => turn === this.#turn;
    this.#target = target;
    this.error = '';
    this.busy = true;
    try {
      await work(current);
    } catch (e) {
      if (current()) this.error = message(e);
    }
    if (!current()) return;
    this.#target = null;
    this.busy = false;
  }

  load = latest(
    () => api<Quiz[]>('GET', `/api/notebooks/${this.notebook}/quizzes`),
    (found) => (this.list = found),
  );

  /** Whatever is on its way is no longer wanted. */
  #drop() {
    this.#turn += 1;
    this.#target = null;
    this.busy = false;
  }

  #leave(view: View | null) {
    this.#drop();
    this.error = '';
    this.view = view;
  }

  compose() {
    this.#leave({ name: 'new' });
  }

  close() {
    this.#leave(null);
  }

  async #show(id: string, current: () => boolean) {
    const quiz = await api<{ attempts: Sitting[] }>('GET', `/api/quizzes/${id}`);
    if (current()) this.view = { name: 'quiz', id, attempts: quiz.attempts };
  }

  open = (id: string) => this.#run((current) => this.#show(id, current), id);

  make = (material: Material) =>
    this.#run(async (current) => {
      const quiz = await api<Quiz>('POST', `/api/notebooks/${this.notebook}/quizzes`, material);
      await this.load();
      if (current()) await this.#show(quiz.id, current);
    });

  async #sit(current: () => boolean, call: Promise<Attempt>) {
    const attempt = await call;
    if (current()) this.view = { name: 'attempt', attempt };
  }

  start = (quiz: string) =>
    this.#run((current) => this.#sit(current, api('POST', `/api/quizzes/${quiz}/attempts`)), quiz);

  review = (attempt: string) => {
    const quiz = this.view?.name === 'quiz' ? this.view.id : null;
    return this.#run((current) => this.#sit(current, api('GET', `/api/attempts/${attempt}`)), quiz);
  };

  answer = (attempt: Attempt, question: string, choice: number) =>
    this.#run(async () => {
      const answered = await api<Question>('POST', `/api/attempts/${attempt.id}/answers`, { question, choice });
      attempt.questions = attempt.questions.map((q) => (q.id === question ? answered : q));
    });

  #shows(quiz: string) {
    const view = this.view;
    if (view?.name === 'quiz') return view.id === quiz;
    return view?.name === 'attempt' && view.attempt.quiz === quiz;
  }

  async remove(quiz: Quiz) {
    if (!confirm(`Delete the quiz on "${quiz.title}" and its attempts?`)) return;
    try {
      await api('DELETE', `/api/quizzes/${quiz.id}`);
      // Only the deleted quiz is put away: another asked for since is left on its way.
      if (this.#target === quiz.id) this.#drop();
      if (this.#shows(quiz.id)) this.view = null;
      await this.load();
    } catch (e) {
      this.error = message(e);
    }
  }
}
