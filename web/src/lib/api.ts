// The browser's view of docs/contracts.md.

export type Account = { id: string; email: string; is_admin: boolean };
export type Notebook = { id: string; name: string; created: string };
export type SourceFile = {
  id: string;
  title: string;
  label: string | null;
  /** The media type. */
  type: string;
  status: 'uploading' | 'queued' | 'processing' | 'ready' | 'failed';
  progress: { parsed: boolean; chunks_total: number; chunks_embedded: number };
  error: string | null;
  /** What to know of a usable file, such as pictures not read. */
  notice?: string | null;
  pictures_pending?: number;
  /**
   * For a saved copy of a link: where from, whether a later copy has been saved, why the last refresh
   * failed, and whether any copy of it can be searched.
   */
  link: { id: string; url: string; newer: boolean; error: string | null; searchable: boolean } | null;
  created: string;
};
export type Conversation = { id: string; title: string | null; created: string };
export type Location =
  { page: number } | { slide: number } | { heading: string | null; paragraph: number } | { lines: [number, number] };
export type Unit = { location: Location; text: string };
export type Citation = {
  number: number;
  file: string | null;
  note: { id: string; version: string } | null;
  title: string;
  location: Location;
  /** Set when a picture is cited, or text read from one. */
  picture?: string | null;
};
/** A picture the model was not shown. */
export type Unread = { title: string; location: Location };
export type Note = {
  id: string;
  title: string;
  status: 'processing' | 'ready' | 'failed';
  error: string | null;
  /** Only when one note is read, not in the list. */
  body?: string;
};
export type NoteVersion = { title: string; units: Unit[]; created: string; newer: boolean };
export type Claim = { id: string; text: string; kind: 'stated' | 'derived'; steps: string[]; citations: number[] };
export type Message = {
  id: string;
  role: 'user' | 'assistant';
  text: string | null;
  outcome: 'answered' | 'partial' | 'not_in_material' | null;
  claims: Claim[];
  citations: Citation[];
  incomplete: boolean;
  unread?: Unread[];
};
export type Model = {
  id: string;
  name: string;
  base_url: string;
  model: string;
  context_size: number;
  capabilities: { vision: boolean; reasoning: boolean };
  has_key: boolean;
  revision: number;
};
export type Models = {
  models: Model[];
  shared: (Partial<Model> & { name: string; model: string }) | null;
  choice: string | null;
};
export type ModelInput = {
  name: string;
  base_url: string;
  model: string;
  context_size: number;
  vision: boolean;
  reasoning: boolean;
  key?: string;
  revision?: number;
};
export type AccountRow = {
  id: string;
  email: string;
  status: 'active' | 'disabled';
  storage_used: number;
  storage_limit: number;
};

export class ApiError extends Error {
  constructor(
    public code: string,
    message: string,
    public retryable = false,
    public retryAt: string | null = null,
  ) {
    super(message);
  }
}

type ErrorBody = { code?: string; message?: string; retryable?: boolean; retry_at?: string };

function toError(body: ErrorBody): ApiError {
  let message = body.message ?? 'Something went wrong.';
  if (body.retry_at) {
    const at = new Date(body.retry_at);
    const today = at.toDateString() === new Date().toDateString();
    message += ` You can use it again at ${today ? at.toLocaleTimeString() : at.toLocaleString()}.`;
  }
  return new ApiError(body.code ?? 'internal', message, body.retryable, body.retry_at ?? null);
}

async function send(path: string, init: RequestInit = {}): Promise<Response> {
  let response: Response;
  try {
    response = await fetch(path, { credentials: 'same-origin', ...init });
  } catch {
    throw new ApiError('unavailable', "Couldn't reach yournotes. Check your connection.", true);
  }
  if (response.ok) return response;
  if (response.status === 401 && location.pathname !== '/signin') {
    location.assign('/signin');
  }
  // The proxy refuses an oversized body itself, without our error shape.
  const fallback = response.status === 413 ? { code: 'too_large', message: 'That file is too large.' } : {};
  throw toError((await response.json().catch(() => fallback)) as ErrorBody);
}

export async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const init: RequestInit = { method };
  if (body !== undefined) {
    init.body = JSON.stringify(body);
    init.headers = { 'content-type': 'application/json' };
  }
  const response = await send(path, init);
  if (response.status === 204) return undefined as T;
  return (await response.json()) as T;
}

export async function upload(notebook: string, file: File): Promise<SourceFile> {
  const response = await send(`/api/notebooks/${notebook}/sources?filename=${encodeURIComponent(file.name)}`, {
    method: 'POST',
    body: file,
    headers: { 'content-type': 'application/octet-stream' },
  });
  return (await response.json()) as SourceFile;
}

export type Stage = { stage: string; count: number | null };

/** One server-sent event: its name and its decoded data, or nothing for a block without both. */
function parseBlock(block: string): { name: string; parsed: unknown } | null {
  const lines = block.split('\n');
  const name = lines
    .find((l) => l.startsWith('event:'))
    ?.slice(6)
    .trim();
  const data = lines
    .filter((l) => l.startsWith('data:'))
    .map((l) => l.slice(5).trimStart())
    .join('\n');
  if (!name || !data) return null;
  return { name, parsed: JSON.parse(data) };
}

/** The complete event blocks in a buffer, and what is left over after them. */
function takeBlocks(buffer: string): { blocks: string[]; rest: string } {
  const parts = buffer.split('\n\n');
  return { blocks: parts.slice(0, -1), rest: parts[parts.length - 1] ?? '' };
}

/** Reports progress, throws a reported error, and returns the messages of the final result. */
function handle(event: { name: string; parsed: unknown } | null, onProgress: (p: Stage) => void): Message[] | null {
  if (event?.name === 'progress') onProgress(event.parsed as Stage);
  if (event?.name === 'error') throw toError(event.parsed as ErrorBody);
  return event?.name === 'result' ? (event.parsed as { messages: Message[] }).messages : null;
}

const DROPPED = 'The connection dropped. Reload to see whether the answer was saved.';

function readerOf(response: Response) {
  if (!response.body) throw new ApiError('unavailable', 'The connection dropped.', true);
  return response.body.pipeThrough(new TextDecoderStream()).getReader();
}

/** Asks, reporting progress, and returns the saved question and answer. */
export async function ask(conversation: string, question: string, onProgress: (p: Stage) => void): Promise<Message[]> {
  const response = await send(`/api/conversations/${conversation}/messages`, {
    method: 'POST',
    body: JSON.stringify({ question }),
    headers: { 'content-type': 'application/json' },
  });
  const reader = readerOf(response);
  let buffer = '';
  for (;;) {
    const { value, done } = await reader.read().catch(() => ({ value: undefined, done: true }));
    if (done) break;
    const taken = takeBlocks(buffer + (value ?? ''));
    buffer = taken.rest;
    for (const block of taken.blocks) {
      const result = handle(parseBlock(block), onProgress);
      if (result) return result;
    }
  }
  throw new ApiError('unavailable', DROPPED, true);
}

export const message = (e: unknown) => (e instanceof Error ? e.message : 'Something went wrong.');
