// The notes of one notebook, and the one being written.
import { api, message, type Note } from './api';

type Draft = { id: string | null; title: string; body: string };

export class Notes {
  list = $state<Note[]>([]);
  draft = $state<Draft | null>(null);
  listError = $state('');
  saveError = $state('');
  saving = $state(false);
  #saved = $state({ title: '', body: '' });
  dirty = $derived(
    this.draft !== null && (this.draft.title !== this.#saved.title || this.draft.body !== this.#saved.body),
  );
  processing = $derived(this.list.some((n) => n.status === 'processing'));
  ready = $derived(this.list.some((n) => n.status === 'ready'));

  constructor(private readonly notebook: string) {}

  load = async () => {
    this.list = await api('GET', `/api/notebooks/${this.notebook}/notes`);
  };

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
    if (this.#mayLeave()) this.#start({ id: null, title: '', body: '' });
  }

  async open(id: string) {
    if (id === this.draft?.id || !this.#mayLeave()) return;
    await this.#run('listError', async () => {
      const note = await api<Note>('GET', `/api/notes/${id}`);
      this.#start({ id, title: note.title, body: note.body ?? '' });
    });
  }

  close() {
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
      if (this.draft?.id === note.id) this.draft = null;
      await this.load();
    });
  }
}
