// The browser's side of docs/contracts.md. Mirrors crates/contracts; fixtures.test.ts checks these
// types against the same golden files in contracts/fixtures that the Rust tests use.

export type Id = string;
export type Timestamp = string; // RFC 3339

// Each union is derived from its list, so the lists are complete by construction.
export const SOURCE_STATUSES = ['queued', 'processing', 'ready', 'failed'] as const;
export type SourceStatus = (typeof SOURCE_STATUSES)[number];
export const JOB_KINDS = ['ingest'] as const;
export type JobKind = (typeof JOB_KINDS)[number];
export const JOB_STATES = ['queued', 'running', 'done', 'failed', 'cancelled'] as const;
export type JobState = (typeof JOB_STATES)[number];
export const ROLES = ['user', 'assistant'] as const;
export type Role = (typeof ROLES)[number];
export const OUTCOMES = ['answered', 'partial', 'not_in_material'] as const;
export type Outcome = (typeof OUTCOMES)[number];
export const REFUSALS = ['below_gate', 'model_declined'] as const;
export type Refusal = (typeof REFUSALS)[number];
export const CLAIM_KINDS = ['stated', 'derived'] as const;
export type ClaimKind = (typeof CLAIM_KINDS)[number];
export const STAGES = ['understanding', 'searching', 'reading', 'checking', 'repairing', 'saving'] as const;
export type Stage = (typeof STAGES)[number];
export const DEPENDENCIES = ['database', 'chat_model', 'embedder', 'parser', 'gateway'] as const;
export type Dependency = (typeof DEPENDENCIES)[number];
export const ERROR_CODES = [
  'unauthenticated', 'forbidden', 'not_found', 'conflict', 'invalid', 'too_large', 'rate_limited',
  'lease_lost', 'unavailable', 'upstream', 'unverified', 'internal',
] as const;
export type ErrorCode = (typeof ERROR_CODES)[number];

export interface Account { id: Id; login: string }
export interface Notebook { id: Id; name: string; created_at: Timestamp }

export interface Source {
  id: Id;
  notebook_id: Id;
  title: string;
  label: string | null;
  media_type: string;
  size_bytes: number;
  status: SourceStatus;
  /** Only when failed. */
  error: string | null;
  job_id: Id | null;
  pages: number;
  /** Pages whose text may be incomplete: say so next to the file. */
  flagged_pages: number;
  created_at: Timestamp;
}

export type Locator = { page: number } | { slide: number } | { heading: string; paragraph: number };

export interface JobProgress { parsed: boolean; chunks_total: number; chunks_embedded: number }
export interface Job {
  id: Id;
  kind: JobKind;
  state: JobState;
  progress: JobProgress;
  error: string | null;
}

export interface Conversation {
  id: Id;
  notebook_id: Id;
  /** `null` means every ready file. Never an empty list. */
  source_ids: Id[] | null;
  title: string | null;
  created_at: Timestamp;
}

export interface Citation { source_id: Id | null; source_title: string; locator: Locator; quote: string }
export interface Claim { id: string; text: string; kind: ClaimKind; steps: string[]; citations: Citation[] }
export interface SkippedSource { source_id: Id | null; title: string }
export interface Message {
  id: Id;
  role: Role;
  text: string | null;
  outcome: Outcome | null;
  refusal: Refusal | null;
  /** "Some of the answer couldn't be verified and was left out." Independent of `partial`. */
  incomplete: boolean;
  /** Name these: "Not used, not ready yet: ...". */
  skipped_sources: SkippedSource[];
  claims: Claim[];
  keyword_only: boolean;
  created_at: Timestamp;
}

export interface Progress { stage: Stage; count: number | null }

export interface Capabilities {
  json_schema: boolean;
  vision: boolean;
  max_completion_tokens: boolean;
  no_temperature: boolean;
}

export interface Endpoint {
  id: Id;
  name: string;
  base_url: string;
  model: string;
  context_tokens: number;
  has_key: boolean;
  capabilities: Capabilities;
  /** Send back as `EndpointInput.revision` when editing. */
  revision: number;
}

export interface ErrorBody { code: ErrorCode; message: string; retryable: boolean; dependency?: Dependency }

// ---- request bodies

export interface AcceptInviteBody { invite: string; login: string; password: string }
export interface LoginBody { login: string; password: string }
export interface PasswordBody { current: string; new: string }
/** `token` is read from the reset link's URL fragment, never sent anywhere else. */
export interface ResetPasswordBody { token: string; password: string }
export interface NameBody { name: string }
export interface NewConversationBody { source_ids: Id[] | null }
export interface AskBody { question: string; endpoint_id: Id }
/** An empty label clears it. A missing field is unchanged. */
export interface SourcePatch { title?: string; label?: string }
export interface EndpointInput {
  name: string;
  base_url: string;
  model: string;
  context_tokens: number;
  /** Omit or null keeps the saved key, which the server refuses if the URL changed. "" removes it. */
  key?: string | null;
  /** Required when editing: the endpoint's `revision`. */
  revision?: number;
}

/** Questions are counted in Unicode code points, as the server counts them. */
export const MAX_QUESTION_CHARS = 2000;
export function questionLength(text: string): number {
  return [...text.trim()].length;
}
