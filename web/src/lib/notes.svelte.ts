// The notes of one notebook, and the one being written.
import { api, message, type Note } from './api';
import { latest } from './latest';

type Draft = { id: string | null; title: string; body: string };

export class Notes {
  list = $state<Note[]>([]);
  draft = $state<Draft | null>(null);
  listError = $state('');
  saveError = $state('');
  saving = $state(false);
  #saved = $state({ title: '', body: '' });
  /** Counts what was last asked to be opened, so an overtaken reply is ignored. */
  #asked = 0;
  dirty = $derived(
    this.draft !== null && (this.draft.title !== this.#saved.title || this.draft.body !== this.#saved.body),
  );
  processing = $derived(this.list.some((n) => n.status === 'processing'));
  ready = $derived(this.list.some((n) => n.status === 'ready'));

  constructor(private readonly notebook: string) {}

  load = latest(
    () => api<Note[]>('GET', `/api/notebooks/${this.notebook}/notes`),
    (found) => (this.list = found),
  );

  async #run(error: 'listError' | 'saveError', work: () => Promise<unknown>) {
    this[error] = '';
    try {
      await work();
    } catch (e) {
      this[error] = message(e);
    }
  }

  /** Whether the open note may be put away: it has no unsaved changes, or losing them is fine. */
  #mayLeave(): boolean {
    return !this.dirty || confirm('Discard your unsaved changes?');
  }

  #start(draft: Draft) {
    this.draft = draft;
    this.#saved = { title: draft.title, body: draft.body };
    this.saveError = '';
  }

  create() {
    this.#asked++;
    if (this.#mayLeave()) this.#start({ id: null, title: '', body: '' });
  }

  async open(id: string) {
    const mine = ++this.#asked;
    if (id === this.draft?.id || !this.#mayLeave()) return;
    const left = JSON.stringify(this.draft);
    this.listError = '';
    try {
      const note = await api<Note>('GET', `/api/notes/${id}`);
      if (mine !== this.#asked) return;
      // Typing may have gone on since the question was answered: ask again before losing it.
      if (JSON.stringify(this.draft) !== left && !this.#mayLeave()) return;
      this.#start({ id, title: note.title, body: note.body ?? '' });
    } catch (e) {
      if (mine === this.#asked) this.listError = message(e);
    }
  }

  close() {
    this.#asked++;
    if (this.#mayLeave()) this.draft = null;
  }

  #send(id: string | null, content: unknown): Promise<Note> {
    return id
      ? api('PATCH', `/api/notes/${id}`, content)
      : api('POST', `/api/notebooks/${this.notebook}/notes`, content);
  }

  async save() {
    const draft = this.draft;
    if (!draft || this.saving) return;
    // What was sent is what counts as saved: typing may go on while it is on its way.
    const sent = { title: draft.title, body: draft.body };
    this.saving = true;
    this.saveError = '';
    try {
      await this.#store(draft, sent);
    } catch (e) {
      if (this.draft === draft) this.saveError = message(e);
    }
    this.saving = false;
  }

  /** Another note may have been opened while this one was on its way: its state is left alone. */
  async #store(draft: Draft, sent: { title: string; body: string }) {
    draft.id = (await this.#send(draft.id, sent)).id;
    if (this.draft === draft) this.#saved = sent;
    await this.load();
  }

  async remove(note: Note) {
    if (!confirm(`Delete "${note.title}"?`)) return;
    await this.#run('listError', async () => {
      await api('DELETE', `/api/notes/${note.id}`);
      // A note still on its way was chosen before this one was deleted: give up on it too.
      if (this.draft?.id === note.id) {
        this.#asked++;
        this.draft = null;
      }
      await this.load();
    });
  }
}
