// Implemented by ./http.ts as `createClient(fetchImpl?)`. Components take a `Client`, so tests pass a fake.

import type {
  Account, Conversation, Endpoint, EndpointInput, ErrorBody, Id, Job, Message, Notebook, Progress, Source,
} from './types';

/** Every rejected promise from a Client is one of these, network failures included (status 0). */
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
  logout(): Promise<void>;
  changePassword(current: string, next: string): Promise<void>;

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
  upload(notebook: Id, file: File, signal?: AbortSignal): Promise<Source>;
  updateSource(id: Id, patch: { title?: string; label?: string }): Promise<Source>;
  deleteSource(id: Id): Promise<void>;
  originalUrl(id: Id, page?: number): string;
  job(id: Id): Promise<Job>;
  cancelJob(id: Id): Promise<void>;

  conversations(notebook: Id): Promise<Conversation[]>;
  createConversation(notebook: Id, sourceIds: Id[]): Promise<Conversation>;
  messages(conversation: Id): Promise<Message[]>;
  /** Resolves with the saved answer. Rejects on an `error` event or a stream that ends early. */
  ask(
    conversation: Id,
    question: string,
    endpoint: Id,
    onProgress: (progress: Progress) => void,
    signal?: AbortSignal,
  ): Promise<Message>;
}
