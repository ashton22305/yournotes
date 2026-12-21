// The quizzes of one notebook, and the one on screen.
import { api, message, type Citation } from './api';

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

  constructor(private readonly notebook: string) {}

  async #run(work: () => Promise<unknown>) {
    this.error = '';
    this.busy = true;
    try {
      await work();
    } catch (e) {
      this.error = message(e);
    }
    this.busy = false;
  }

  load = async () => {
    this.list = await api('GET', `/api/notebooks/${this.notebook}/quizzes`);
  };

  compose() {
    this.error = '';
    this.view = { name: 'new' };
  }

  close() {
    this.view = null;
  }

  async #show(id: string) {
    const quiz = await api<{ attempts: Sitting[] }>('GET', `/api/quizzes/${id}`);
    this.view = { name: 'quiz', id, attempts: quiz.attempts };
  }

  open = (id: string) => this.#run(() => this.#show(id));

  make = (material: Material) =>
    this.#run(async () => {
      const quiz = await api<Quiz>('POST', `/api/notebooks/${this.notebook}/quizzes`, material);
      await this.load();
      await this.#show(quiz.id);
    });

  start = (quiz: string) =>
    this.#run(async () => {
      this.view = { name: 'attempt', attempt: await api('POST', `/api/quizzes/${quiz}/attempts`) };
    });

  review = (attempt: string) =>
    this.#run(async () => {
      this.view = { name: 'attempt', attempt: await api('GET', `/api/attempts/${attempt}`) };
    });

  answer = (attempt: Attempt, question: string, choice: number) =>
    this.#run(async () => {
      const answered = await api<Question>('POST', `/api/attempts/${attempt.id}/answers`, { question, choice });
      attempt.questions = attempt.questions.map((q) => (q.id === question ? answered : q));
    });

  async remove(quiz: Quiz) {
    if (!confirm(`Delete the quiz on "${quiz.title}" and its attempts?`)) return;
    await this.#run(async () => {
      await api('DELETE', `/api/quizzes/${quiz.id}`);
      this.view = null;
      await this.load();
    });
  }
}
