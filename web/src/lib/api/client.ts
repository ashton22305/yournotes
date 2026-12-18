// Implemented by ./http.ts as `createClient(fetchImpl?)`. Components take a `Client`, so tests pass a fake.

import type {
  Account, Conversation, Endpoint, EndpointInput, ErrorBody, Id, Job, Message, Notebook, Progress, Source,
  SourcePatch,
} from './types';

/**
 * Every rejected promise from a Client is one of these. Branch on `body.code`, not on `status`.
 * - network failure: status 0, code `unavailable`, dependency `gateway`
 * - a non-JSON error (from the proxy): 413 is `too_large`; 502, 503 and 504 are `unavailable`
 *   with dependency `gateway`; anything else is `internal`
 * - an SSE `error` event: the body as sent, with status 0
 */
export class ApiError extends Error {
  constructor(readonly status: number, readonly body: ErrorBody) {
    super(body.message);
    this.name = 'ApiError';
  }
}

export interface Client {
  me(): Promise<Account>;
  login(login: string, password: string): Promise<Account>;
  acceptInvite(invite: string, login: string, password: string): Promise<Account>;
  /** Resolves also when the session had already ended. */
  logout(): Promise<void>;
  changePassword(current: string, next: string): Promise<void>;
  resetPassword(token: string, password: string): Promise<void>;

  endpoints(): Promise<Endpoint[]>;
  createEndpoint(input: EndpointInput): Promise<Endpoint>;
  updateEndpoint(id: Id, input: EndpointInput): Promise<Endpoint>;
  deleteEndpoint(id: Id): Promise<void>;
  testEndpoint(id: Id): Promise<Endpoint>;

  notebooks(): Promise<Notebook[]>;
  notebook(id: Id): Promise<Notebook>;
  createNotebook(name: string): Promise<Notebook>;
  renameNotebook(id: Id, name: string): Promise<Notebook>;
  deleteNotebook(id: Id): Promise<void>;

  sources(notebook: Id): Promise<Source[]>;
  /** Sends `Content-Type: application/pdf` for a `.pdf` file even when `File.type` is empty. */
  upload(notebook: Id, file: File, signal?: AbortSignal): Promise<Source>;
  updateSource(id: Id, patch: SourcePatch): Promise<Source>;
  deleteSource(id: Id): Promise<void>;
  originalUrl(id: Id, page?: number): string;
  job(id: Id): Promise<Job>;
  /** Calls `onJob` for each `job` event; resolves with the final state. */
  watchJob(id: Id, onJob: (job: Job) => void, signal?: AbortSignal): Promise<Job>;
  cancelJob(id: Id): Promise<void>;

  conversations(notebook: Id): Promise<Conversation[]>;
  /** `null` means every ready file. Never pass an empty list: disable Ask instead. */
  createConversation(notebook: Id, sourceIds: Id[] | null): Promise<Conversation>;
  messages(conversation: Id): Promise<Message[]>;
  /**
   * Resolves with the saved answer. Rejects on an `error` event. If the stream ends early, it
   * reloads `messages` and resolves with the answer if it was saved, so a retry never duplicates
   * it. Aborting the signal abandons the answer: nothing is saved.
   */
  ask(
    conversation: Id,
    question: string,
    endpoint: Id,
    onProgress: (progress: Progress) => void,
    signal?: AbortSignal,
  ): Promise<Message>;
}
