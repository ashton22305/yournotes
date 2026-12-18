// The browser's side of docs/contracts.md. Mirrors crates/contracts; tested against contracts/fixtures.

export type Id = string;
export type Timestamp = string; // RFC 3339

export interface Account { id: Id; login: string }
export interface Notebook { id: Id; name: string; created_at: Timestamp }

export type SourceStatus = 'queued' | 'processing' | 'ready' | 'failed';
export interface Source {
  id: Id;
  notebook_id: Id;
  title: string;
  label: string | null;
  media_type: string;
  status: SourceStatus;
  error: string | null;
  job_id: Id | null;
  pages: number;
  unreadable_pages: number;
  created_at: Timestamp;
}

export type Locator = { page: number } | { slide: number } | { heading: string; paragraph: number };

export type JobState = 'queued' | 'running' | 'done' | 'failed' | 'cancelled';
export interface Job {
  id: Id;
  state: JobState;
  progress: { parsed: boolean; chunks_total: number; chunks_embedded: number };
  error: string | null;
}

export interface Conversation {
  id: Id;
  notebook_id: Id;
  /** Empty means every ready file. */
  source_ids: Id[];
  title: string | null;
  created_at: Timestamp;
}

export type Outcome = 'answered' | 'partial' | 'not_in_material';
export interface Citation { source_id: Id | null; source_title: string; locator: Locator; quote: string }
export interface Claim { id: string; text: string; kind: 'stated' | 'derived'; steps: string[]; citations: Citation[] }
export interface Message {
  id: Id;
  role: 'user' | 'assistant';
  text: string | null;
  outcome: Outcome | null;
  claims: Claim[];
  keyword_only: boolean;
  created_at: Timestamp;
}

export type Stage = 'understanding' | 'searching' | 'reading' | 'checking' | 'repairing' | 'saving';
export interface Progress { stage: Stage; count: number | null }

export interface Endpoint {
  id: Id;
  name: string;
  base_url: string;
  model: string;
  context_tokens: number;
  has_key: boolean;
  capabilities: { json_schema: boolean; vision: boolean };
}

export interface EndpointInput {
  name: string;
  base_url: string;
  model: string;
  context_tokens: number;
  /** Omit or null keeps the saved key (same URL only). An empty string removes it. */
  key?: string | null;
}

export interface ErrorBody { code: string; message: string; retryable: boolean; dependency?: string }
