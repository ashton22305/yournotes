<script lang="ts">
  import {
    api,
    ask,
    message,
    upload,
    ApiError,
    type Conversation,
    type Message,
    type Models,
    type Notebook,
    type SourceFile,
    type Stage,
  } from '../lib/api';
  import { latest } from '../lib/latest';
  import { Notes } from '../lib/notes.svelte';
  import Answer from './Answer.svelte';
  import LinkForm from './LinkForm.svelte';
  import LinkRow from './LinkRow.svelte';
  import { isOffice, OFFICE_FACT } from '../lib/office';
  import NoteEditor from './NoteEditor.svelte';
  import NoteList from './NoteList.svelte';
  import { Quizzes } from '../lib/quizzes.svelte';
  import QuizList from './QuizList.svelte';
  import QuizPanel from './QuizPanel.svelte';

  const id = new URLSearchParams(location.search).get('id') ?? '';
  const notes = new Notes(id);
  const quizzes = new Quizzes(id);
  const FILE_TYPES = '.pdf,.docx,.doc,.pptx,.ppt,.png,.jpg,.jpeg,.txt,.md,.markdown';

  let notebook = $state<Notebook | null>(null);
  let files = $state<SourceFile[]>([]);
  let conversations = $state<Conversation[]>([]);
  let current = $state<string | null>(null);
  let messages = $state<Message[]>([]);
  let question = $state('');
  let working = $state('');
  let usable = $state(true);
  let tab = $state<'files' | 'conversation'>('conversation');
  let fileError = $state('');
  let askError = $state<ApiError | null>(null);
  let pageError = $state('');
  let uploading = $state<string[]>([]);
  /** The few numbers that come from the configuration. */
  type Settings = { file_poll_seconds: number; quiz_questions: { default: number; max: number } };
  let settings = $state<Settings | null>(null);
  const readyFiles = $derived(files.filter((f) => f.status === 'ready'));
  const readyNotes = $derived(notes.list.filter((n) => n.status === 'ready'));
  /** A question asked before the conversations are in would be put in one of its own, then lost. */
  let loaded = $state(false);
  /** The chosen conversation's messages are on their way. */
  let opening = $state(false);
  let opened = 0;

  const states = { uploading: 'Uploading', queued: 'Waiting', processing: 'Reading', ready: 'Ready', failed: '' };
  // A ready file may still have pictures to read, and its notice changes as they are.
  const unsettled = (f: SourceFile) => f.status === 'queued' || f.status === 'processing' || !!f.pictures_pending;
  const reading = $derived(files.some(unsettled));
  const busy = $derived(reading || notes.processing || quizzes.processing);
  /** An older copy of a link goes on being searched while a newer one is read. */
  const searchable = (f: SourceFile) => f.status === 'ready' || !!f.link?.searchable;
  const ready = $derived(notes.ready || files.some(searchable));

  const loadFiles = latest(
    () => api<SourceFile[]>('GET', `/api/notebooks/${id}/sources`),
    (found) => (files = found),
  );
  async function load() {
    try {
      settings = await api('GET', '/api/settings');
      notebook = await api('GET', `/api/notebooks/${id}`);
      await Promise.all([loadFiles(), notes.load(), quizzes.load()]);
      conversations = await api('GET', `/api/notebooks/${id}/conversations`);
      const models = await api<Models>('GET', '/api/endpoints');
      usable = models.choice === 'shared' ? models.shared !== null : models.choice !== null;
      if (conversations[0]) await open(conversations[0].id);
      loaded = true;
    } catch (e) {
      pageError = message(e);
    }
  }
  async function open(conversation: string | null) {
    const mine = ++opened;
    current = conversation;
    askError = null;
    messages = [];
    opening = !!conversation;
    if (!conversation) return;
    try {
      const found = await api<Message[]>('GET', `/api/conversations/${conversation}/messages`);
      if (mine === opened) messages = found;
    } catch (e) {
      if (mine === opened) askError = new ApiError('internal', message(e));
    }
    if (mine === opened) opening = false;
  }

  // While any file, note or quiz is being processed, look again every few seconds.
  $effect(() => {
    if (!busy || !settings) return;
    const timer = setInterval(() => {
      void Promise.all([loadFiles(), notes.load(), quizzes.load()]).catch(() => {});
    }, settings.file_poll_seconds * 1000);
    return () => clearInterval(timer);
  });

  async function add(event: Event) {
    const input = event.target as HTMLInputElement;
    fileError = '';
    for (const file of Array.from(input.files ?? [])) {
      uploading = [...uploading, file.name];
      try {
        await upload(id, file);
      } catch (e) {
        fileError = `${file.name}: ${message(e)}`;
      }
      uploading = uploading.filter((n) => n !== file.name);
      await loadFiles().catch(() => {});
    }
    input.value = '';
  }

  async function fileAction(work: () => Promise<unknown>) {
    fileError = '';
    try {
      await work();
      await loadFiles();
    } catch (e) {
      fileError = message(e);
    }
  }
  /** A saved web page is shown as its text; anything else opens as it is. */
  const openHref = (f: SourceFile) =>
    f.type === 'text/html' ? `/viewer?file=${f.id}` : `/api/sources/${f.id}/original`;

  function renameFile(f: SourceFile) {
    const title = prompt('Name', f.title);
    if (title) void fileAction(() => api('PATCH', `/api/sources/${f.id}`, { title }));
  }
  function labelFile(f: SourceFile) {
    const label = prompt('Label', f.label ?? '');
    if (label !== null) void fileAction(() => api('PATCH', `/api/sources/${f.id}`, { label }));
  }
  function removeFile(f: SourceFile) {
    if (confirm(`Delete "${f.title}"?`)) void fileAction(() => api('DELETE', `/api/sources/${f.id}`));
  }

  async function removeConversation() {
    const doomed = current;
    if (!doomed || working || !confirm('Delete this conversation?')) return;
    working = 'Deleting';
    try {
      await api('DELETE', `/api/conversations/${doomed}`);
      conversations = conversations.filter((c) => c.id !== doomed);
      await open(conversations[0]?.id ?? null);
    } catch (e) {
      askError = e as ApiError;
    }
    working = '';
  }

  function progressText(p: Stage): string {
    const verbs: Record<string, string> = { reading: 'Reading', checking: 'Checking', repairing: 'Rechecking' };
    const verb = verbs[p.stage];
    if (!verb) return 'Searching your files';
    return `${verb} ${p.count} ${p.stage === 'reading' ? 'passages' : 'claims'}`;
  }

  async function conversationToAsk(): Promise<string> {
    if (current) return current;
    const made = await api<Conversation>('POST', `/api/notebooks/${id}/conversations`);
    conversations = [made, ...conversations];
    current = made.id;
    return made.id;
  }

  async function submit(event?: Event) {
    event?.preventDefault();
    if (!loaded || opening || !question.trim() || working || !ready) return;
    askError = null;
    working = 'Searching your files';
    const sent = question;
    try {
      const saved = await ask(await conversationToAsk(), sent, (p: Stage) => (working = progressText(p)));
      messages = [...messages, ...saved];
      // A follow-up typed while the answer was on its way stays.
      if (question === sent) question = '';
      // Only the titles: the answer is in, so failing here is not a failure to ask.
      conversations = await api<Conversation[]>('GET', `/api/notebooks/${id}/conversations`).catch(() => conversations);
    } catch (e) {
      askError = e instanceof ApiError ? e : new ApiError('internal', message(e));
    }
    working = '';
  }
  /** One thing at a time on the right: a note, a quiz or the conversation. */
  function leaveNote(): boolean {
    notes.close();
    if (notes.draft) return false;
    tab = 'conversation';
    return true;
  }
  function noteOpened() {
    quizzes.close();
    tab = 'conversation';
  }
  const shown = $derived(notes.draft ? 'Note' : quizzes.view ? 'Quiz' : 'Conversation');
  void load();
</script>

{#if pageError}
  <h1>Notebook</h1>
  <p class="error" role="alert">{pageError}</p>
{:else if notebook}
  <h1>{notebook.name}</h1>
  <div class="tabs row">
    <button aria-pressed={tab === 'files'} onclick={() => (tab = 'files')}>Files and notes</button>
    <button aria-pressed={tab === 'conversation'} onclick={() => (tab = 'conversation')}>
      {shown}
    </button>
  </div>
  <div class="columns">
    <section class:hidden={tab !== 'files'} aria-label="Files and notes">
      <label class="file">Add file <input type="file" accept={FILE_TYPES} multiple onchange={add} /></label>
      {#if fileError}<p class="error" role="alert">{fileError}</p>{/if}
      <LinkForm notebook={id} changed={loadFiles} />
      <ul class="list">
        {#each uploading as name, i (i)}<li>{name}<br /><span class="secondary">Uploading</span></li>{/each}
        {#each files as f (f.id)}
          <li>
            <a href={openHref(f)} target="_blank" rel="noopener">{f.title}</a>
            {#if f.label}<span class="secondary">{f.label}</span>{/if}
            <br />
            {#if isOffice(f.type)}<span class="secondary">{OFFICE_FACT}</span><br />{/if}
            {#if f.status === 'failed'}
              <span class="error">{f.error}</span>
            {:else}
              <span class="secondary">
                {states[f.status]}{#if f.status === 'processing' && f.progress.chunks_total}, {f.progress
                    .chunks_embedded}
                  of {f.progress.chunks_total}{/if}
              </span>
              {#if f.notice}<br /><span class="secondary">{f.notice}</span>{/if}
            {/if}
            <div class="row">
              {#if f.status !== 'failed'}
                <button onclick={() => renameFile(f)}>Rename</button>
                <button onclick={() => labelFile(f)}>Label</button>
              {/if}
              <button onclick={() => removeFile(f)}>Delete</button>
              {#if f.link}<LinkRow file={f} changed={loadFiles} />{/if}
            </div>
          </li>
        {:else}
          <li class="secondary">No files yet.</li>
        {/each}
      </ul>
      <NoteList {notes} opened={noteOpened} />
      <QuizList {quizzes} leave={leaveNote} />
    </section>
    {#if notes.draft}
      <section class:hidden={tab !== 'conversation'} aria-label="Note">
        <NoteEditor {notes} />
      </section>
    {:else if quizzes.view && settings}
      <section class:hidden={tab !== 'conversation'} aria-label="Quiz">
        <QuizPanel {quizzes} files={readyFiles} notes={readyNotes} questions={settings.quiz_questions} />
      </section>
    {/if}
    <!-- Only hidden while a note or quiz is open, so a half-typed question is still there afterwards. -->
    <section class:hidden={tab !== 'conversation'} hidden={shown !== 'Conversation'} aria-label="Conversation">
      <div class="row">
        <label class="grow">
          Conversation
          <select value={current ?? ''} onchange={(e) => open(e.currentTarget.value || null)} disabled={!!working}>
            <option value="">New conversation</option>
            {#each conversations as c (c.id)}<option value={c.id}>{c.title ?? 'Untitled'}</option>{/each}
          </select>
        </label>
        {#if current}<button onclick={removeConversation} disabled={!!working}>Delete</button>{/if}
      </div>
      {#each messages as m (m.id)}
        {#if m.role === 'user'}
          <p class="question">{m.text}</p>
        {:else}
          <Answer answer={m} />
        {/if}
      {/each}
      {#if working}<p class="secondary" role="status">{working}</p>{/if}
      {#if askError}
        <p class="error" role="alert">
          {askError.message}
          {#if askError.retryable && !askError.retryAt}<button onclick={() => submit()}>Ask again</button>{/if}
        </p>
      {/if}
      {#if !usable}
        <p><a href="/settings">Choose a model in Settings</a> before asking.</p>
      {:else}
        <form onsubmit={submit}>
          <label>
            Question
            <textarea
              bind:value={question}
              rows="3"
              required
              onkeydown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) void submit(e);
              }}></textarea>
          </label>
          <button class="primary" disabled={!loaded || opening || !ready || !!working}>Ask</button>
          {#if !ready}<span class="secondary">Add a file or a note and wait for it to be ready.</span>{/if}
        </form>
      {/if}
    </section>
  </div>
{/if}
