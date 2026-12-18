// Checks types.ts against the golden files the Rust tests also check (crates/contracts/tests/fixtures.rs).
// Each shape below must name exactly the keys of its TypeScript type (`satisfies Shape<T>`), and
// each fixture must match its shape exactly, so a field added, renamed or retyped on either side fails.

import { readdirSync, readFileSync } from 'node:fs';
import { describe, expect, test } from 'vitest';
import * as T from './types';

const dir = new URL('../../../../contracts/fixtures/', import.meta.url);
const read = (name: string) => readFileSync(new URL(name, dir), 'utf8');
const json = (name: string) => JSON.parse(read(name));

type Kind =
  | 'string' | 'number' | 'posint' | 'count' | 'boolean' | 'id' | 'time'
  | { enum: readonly string[] }
  | { nullable: Kind }
  | { array: Kind }
  | { object: Record<string, Kind>; optional?: readonly string[] }
  | { oneOf: Kind[] };
type Shape<O> = { [K in keyof O]-?: Kind };
const obj = <O>(fields: Shape<O>, optional: readonly (keyof O & string)[] = []): Kind => ({ object: fields, optional });

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const RFC3339 = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)$/;

function problems(value: unknown, kind: Kind, path = '$'): string[] {
  const bad = (what: string) => [`${path}: expected ${what}, got ${JSON.stringify(value)}`];
  if (typeof kind === 'string') {
    switch (kind) {
      case 'string': return typeof value === 'string' ? [] : bad('string');
      case 'number': return typeof value === 'number' && Number.isFinite(value) ? [] : bad('number');
      case 'posint': return Number.isInteger(value) && (value as number) >= 1 ? [] : bad('integer >= 1');
      case 'count': return Number.isInteger(value) && (value as number) >= 0 ? [] : bad('integer >= 0');
      case 'boolean': return typeof value === 'boolean' ? [] : bad('boolean');
      case 'id': return typeof value === 'string' && UUID.test(value) ? [] : bad('uuid');
      case 'time': return typeof value === 'string' && RFC3339.test(value) ? [] : bad('RFC 3339 time');
    }
  }
  if ('enum' in kind) return kind.enum.includes(value as string) ? [] : bad(`one of ${kind.enum.join('|')}`);
  if ('nullable' in kind) return value === null ? [] : problems(value, kind.nullable, path);
  if ('array' in kind) {
    if (!Array.isArray(value)) return bad('array');
    return value.flatMap((v, i) => problems(v, kind.array, `${path}[${i}]`));
  }
  if ('oneOf' in kind) {
    return kind.oneOf.some((k) => problems(value, k, path).length === 0) ? [] : bad('one of the alternatives');
  }
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return bad('object');
  const record = value as Record<string, unknown>;
  const out = Object.keys(record).filter((k) => !(k in kind.object)).map((k) => `${path}.${k}: unknown field`);
  for (const [k, sub] of Object.entries(kind.object)) {
    if (!(k in record)) {
      if (!kind.optional?.includes(k)) out.push(`${path}.${k}: missing`);
    } else {
      out.push(...problems(record[k], sub, `${path}.${k}`));
    }
  }
  return out;
}

const expectShape = (value: unknown, kind: Kind) => expect(problems(value, kind)).toEqual([]);

// ---- shapes

const Locator: Kind = {
  oneOf: [obj<{ page: number }>({ page: 'posint' }), obj<{ slide: number }>({ slide: 'posint' }),
    obj<{ heading: string; paragraph: number }>({ heading: 'string', paragraph: 'posint' })],
};
const Account = obj<T.Account>({ id: 'id', login: 'string' });
const Notebook = obj<T.Notebook>({ id: 'id', name: 'string', created_at: 'time' });
const Source = obj<T.Source>({
  id: 'id', notebook_id: 'id', title: 'string', label: { nullable: 'string' }, media_type: 'string',
  size_bytes: 'count', status: { enum: T.SOURCE_STATUSES }, error: { nullable: 'string' }, job_id: { nullable: 'id' },
  pages: 'count', flagged_pages: 'count', created_at: 'time',
});
const Job = obj<T.Job>({
  id: 'id', kind: { enum: T.JOB_KINDS }, state: { enum: T.JOB_STATES },
  progress: obj<T.JobProgress>({ parsed: 'boolean', chunks_total: 'count', chunks_embedded: 'count' }),
  error: { nullable: 'string' },
});
const Conversation = obj<T.Conversation>({
  id: 'id', notebook_id: 'id', source_ids: { nullable: { array: 'id' } }, title: { nullable: 'string' }, created_at: 'time',
});
const Citation = obj<T.Citation>({ source_id: { nullable: 'id' }, source_title: 'string', locator: Locator, quote: 'string' });
const Claim = obj<T.Claim>({
  id: 'string', text: 'string', kind: { enum: T.CLAIM_KINDS }, steps: { array: 'string' }, citations: { array: Citation },
});
const Message = obj<T.Message>({
  id: 'id', role: { enum: T.ROLES }, text: { nullable: 'string' }, outcome: { nullable: { enum: T.OUTCOMES } },
  refusal: { nullable: { enum: T.REFUSALS } }, incomplete: 'boolean',
  skipped_sources: { array: obj<T.SkippedSource>({ source_id: { nullable: 'id' }, title: 'string' }) },
  claims: { array: Claim }, keyword_only: 'boolean', created_at: 'time',
});
const Progress = obj<T.Progress>({ stage: { enum: T.STAGES }, count: { nullable: 'count' } });
const Endpoint = obj<T.Endpoint>({
  id: 'id', name: 'string', base_url: 'string', model: 'string', context_tokens: 'posint', has_key: 'boolean',
  capabilities: obj<T.Capabilities>({ json_schema: 'boolean', vision: 'boolean', max_completion_tokens: 'boolean', no_temperature: 'boolean' }),
  revision: 'count',
});
const ErrorBody = obj<T.ErrorBody>(
  { code: { enum: T.ERROR_CODES }, message: 'string', retryable: 'boolean', dependency: { enum: T.DEPENDENCIES } },
  ['dependency'],
);
const EndpointInput = obj<T.EndpointInput>(
  { name: 'string', base_url: 'string', model: 'string', context_tokens: 'posint', key: { nullable: 'string' }, revision: 'count' },
  ['key', 'revision'],
);
const Requests: Record<string, Kind> = {
  accept_invite: obj<T.AcceptInviteBody>({ invite: 'string', login: 'string', password: 'string' }),
  login: obj<T.LoginBody>({ login: 'string', password: 'string' }),
  password: obj<T.PasswordBody>({ current: 'string', new: 'string' }),
  reset_password: obj<T.ResetPasswordBody>({ token: 'string', password: 'string' }),
  name: obj<T.NameBody>({ name: 'string' }),
  new_conversation_all: obj<T.NewConversationBody>({ source_ids: { nullable: { array: 'id' } } }),
  new_conversation_some: obj<T.NewConversationBody>({ source_ids: { nullable: { array: 'id' } } }),
  ask: obj<T.AskBody>({ question: 'string', endpoint_id: 'id' }),
  source_patch: obj<T.SourcePatch>({ title: 'string', label: 'string' }, ['title', 'label']),
  endpoint_create: EndpointInput,
  endpoint_update: EndpointInput,
};
const InvalidRequests: Record<string, Kind> = {
  login: Requests.login,
  new_conversation: Requests.new_conversation_all,
  ask: Requests.ask,
  source_patch: Requests.source_patch,
  endpoint_input: EndpointInput,
};

// Fixtures only Rust and Python read. Listed so that a new browser-facing fixture cannot go unchecked.
const NOT_BROWSER = [
  'chat_request.json', 'chat_response.json', 'parsed_document.json', 'parser_errors.json',
  'embed_request.json', 'embed_response.json', 'limits.json',
];
const VIEWS: Record<string, Kind> = {
  'account.json': Account, 'notebook.json': Notebook, 'source.json': Source, 'source_failed.json': Source,
  'conversation.json': Conversation, 'conversation_selected.json': Conversation,
  'message_question.json': Message, 'message_answer.json': Message, 'message_not_in_material.json': Message,
  'job.json': Job, 'job_cancelled.json': Job, 'endpoint.json': Endpoint, 'progress.json': Progress,
};
const OTHERS = ['enums.json', 'errors.json', 'locators.json', 'requests.json', 'requests_invalid.json',
  'sse_ask.txt', 'sse_ask_error.txt', 'sse_job.txt'];

test('every fixture is checked', () => {
  const present = readdirSync(dir).sort();
  expect(present).toEqual([...Object.keys(VIEWS), ...OTHERS, ...NOT_BROWSER].sort());
});

describe('views', () => {
  for (const [name, kind] of Object.entries(VIEWS)) test(name, () => expectShape(json(name), kind));
});

test('enums list the same values as types.ts, in order', () => {
  const e = json('enums.json');
  expect(e).toEqual({
    source_status: [...T.SOURCE_STATUSES], job_kind: [...T.JOB_KINDS], job_state: [...T.JOB_STATES],
    role: [...T.ROLES], outcome: [...T.OUTCOMES], refusal: [...T.REFUSALS], claim_kind: [...T.CLAIM_KINDS],
    stage: [...T.STAGES], chat_role: ['system', 'user', 'assistant'], dependency: [...T.DEPENDENCIES],
    error_code: [...T.ERROR_CODES],
  });
});

test('errors', () => {
  for (const { status, body } of json('errors.json')) {
    expect(Number.isInteger(status)).toBe(true);
    expectShape(body, ErrorBody);
  }
});

test('locators', () => {
  const { valid, invalid } = json('locators.json');
  for (const v of valid) expectShape(v, Locator);
  for (const v of invalid) expect(problems(v, Locator), JSON.stringify(v)).not.toEqual([]);
});

test('request bodies', () => {
  const all = json('requests.json');
  expect(Object.keys(all).sort()).toEqual(Object.keys(Requests).sort());
  for (const [name, kind] of Object.entries(Requests)) expectShape(all[name], kind);
  const bad = json('requests_invalid.json');
  expect(Object.keys(bad).sort()).toEqual(Object.keys(InvalidRequests).sort());
  for (const [name, kind] of Object.entries(InvalidRequests)) {
    for (const v of bad[name]) expect(problems(v, kind), `${name} ${JSON.stringify(v)}`).not.toEqual([]);
  }
});

/** `[event, data]` pairs; comment lines are keep-alives. */
function frames(text: string): [string, unknown][] {
  return text.split('\n\n').filter((f) => f.trim()).flatMap((frame) => {
    let event = '';
    let data: unknown;
    for (const line of frame.split('\n')) {
      if (line.startsWith('event: ')) event = line.slice(7);
      else if (line.startsWith('data: ')) data = JSON.parse(line.slice(6));
      else expect(line.startsWith(':'), line).toBe(true);
    }
    return event ? [[event, data] as [string, unknown]] : [];
  });
}

test('ask stream', () => {
  const ok = frames(read('sse_ask.txt'));
  const last = ok.pop()!;
  for (const [event, data] of ok) {
    expect(event).toBe('progress');
    expectShape(data, Progress);
  }
  expect(last[0]).toBe('result');
  expect(last[1]).toEqual(json('message_answer.json'));
  const failed = frames(read('sse_ask_error.txt'));
  expect(failed.at(-1)![0]).toBe('error');
  expectShape(failed.at(-1)![1], ErrorBody);
});

test('job stream', () => {
  const events = frames(read('sse_job.txt'));
  for (const [event, data] of events) {
    expect(event).toBe('job');
    expectShape(data, Job);
  }
  expect((events.at(-1)![1] as T.Job).state).toBe('done');
});

test('a shape catches drift', () => {
  const source = json('source.json');
  expect(problems({ ...source, unreadable_pages: 1 }, Source)).not.toEqual([]);
  const { flagged_pages: _, ...missing } = source;
  expect(problems(missing, Source)).not.toEqual([]);
  expect(problems({ ...source, status: 'uploading' }, Source)).not.toEqual([]);
});
