# Contracts

How the parts of yournotes fit together. [`DESIGN.md`](DESIGN.md) says why; this says exactly what.
The scope is the **first pass** (DESIGN section 18, steps 1-6).

| Boundary | Contract | Checked by |
|---|---|---|
| Rust component to Rust component | `crates/contracts/src/ports.rs` | compiler; components test against fakes of the ports they consume |
| JSON shapes | `crates/contracts/src/{model,wire,error}.rs` | golden files in `contracts/fixtures/`, from Rust and TypeScript |
| Grounding | `crates/contracts/src/grounding.rs` | `crates/contracts/tests/grounding_*.rs` |
| Database | `migrations/` | `crates/pg/tests` through `scripts/dev dbtest` |
| HTTP | this file | router tests with fake ports, web tests with a fake fetch |

## Rules

1. A component depends on `yn-contracts`, plus `yn-pg` (stores) or `yn-http-kit` (routers), and on
   no other component. `crates/server` is where implementations meet; `crates/evals` is a second
   composition root that wires `clients`, `retrieval` and `store-search` so retrieval can be
   measured without a chat model.
2. Test a component with fakes of the ports it consumes. Only `store-*` and `yn-pg` tests use
   Postgres.
3. Changing a contract is its own commit, with every implementer and consumer updated.
4. Never log or put in an error: document text, questions, answers, tokens, keys, upstream bodies.
   `Debug` on every type that holds them is redacted, and tested.
5. `server` owns the outer layers of every listener: `http_kit::finish` (health, 404, 405),
   `http_kit::browser_facing` (Origin) on the public ones, and connect info for the client IP.

## Components

| Crate | Implements | Consumes |
|---|---|---|
| `store-auth` | `AuthStore` | Postgres as `auth` |
| `store-content` | `NotebookStore`, `SourceStore` | Postgres as `api` |
| `store-chat` | `ConversationStore` | Postgres as `api` |
| `store-search` | `PassageSearch` | Postgres as `api` |
| `store-jobs` | `JobQueue`, `IngestStore` | Postgres as `worker` |
| `store-endpoints` | `EndpointStore` | Postgres as `gateway` |
| `auth` | auth routes | `AuthStore` |
| `api-content` | notebook, source and job routes | `NotebookStore`, `SourceStore` |
| `api-chat` | conversation routes, SSE | `ConversationStore`, `Answerer` |
| `chunking` | `Chunker` | none |
| `retrieval` | `Retriever` | `PassageSearch`, `Embedder` |
| `grounding` | `Grounder` | `ChatModel`, the kernel in `yn_contracts::grounding` |
| `answer` | `Answerer` | `ConversationStore`, `Retriever`, `Grounder`, `ChatModel` |
| `ingest` | `JobHandler` | `IngestStore`, `Parser`, `Chunker`, `Embedder` |
| `worker` | claim, renew and sweep loop | `JobQueue`, `JobHandler` |
| `clients` | `ChatModel`, `Parser`, `Embedder` over HTTP | internal HTTP |
| `vault` | `KeyVault` | none |
| `netguard` | `Outbound` | network |
| `openai` | `Upstream` | `Outbound` |
| `gateway` | endpoint routes, internal chat, `ChatModel` | `EndpointStore`, `KeyVault`, `Outbound`, `Upstream` |
| `admin` | `yn-admin` CLI | Postgres as superuser |
| `evals` | evaluation runner | `clients`, `retrieval`, `store-search`, `yn-pg` |
| `server` | four binaries | everything |

## Who owns what

Each check, retry, timeout and mapping has one owner. Others may rely on it and must not repeat it.

| Concern | Owner | Notes |
|---|---|---|
| JSON body shape, size, unknown fields | `http_kit::Body` | Objects only; never echoes input; 413 is `TooLarge` |
| Names, logins, questions, base URLs, hosts | `yn_contracts::canon` | Called by the router or gateway that receives them |
| Origin on writes | `http_kit::browser_facing` | Exactly one `Origin`, equal to `YN_PUBLIC_ORIGIN` |
| Who the caller is | Postgres (`current_user_id`, row security) | `yn_pg::begin` rejects a dead credential early; the database decides |
| Duplicate, quota, upload limits | Postgres (`start_upload`, `finish_upload`, part trigger) | The router checks type and magic bytes only |
| Citation scope and quote on save | Postgres (citation trigger) | After the kernel's own checks |
| Grounding: quotes, verifier call, repair | `yn_contracts::grounding` | `grounding` drafts; it cannot skip the kernel |
| Model call retries | none, except the kernel: one retry of an unparseable verifier reply | `openai` makes exactly one upstream call |
| Job retries and backoff | Postgres (`release_job`, `claim_job`) | The worker only says why it released |
| Parser crash retry | `ingest` | Once, then the file fails |
| Database error mapping | `yn_pg::db_error`, `lease_db_error` | Table below |
| Internal HTTP error mapping | `Error::from_body` in `clients` | Unknown codes never keep the remote text |
| Upstream model error mapping | `openai` | Table below |
| HTTP status of an error | `Error::status()` via `http_kit::ApiError` | |

Timeouts nest, so each caller waits longer than everything it calls (`limits.rs`):

| Timeout | Owner | Value |
|---|---|---|
| `MODEL_CALL_TIMEOUT` | gateway, through `Outbound` | 180 s |
| `MODEL_QUEUE_WAIT` | gateway, per endpoint slot | 60 s, then `Unavailable(ChatModel)` |
| `MODEL_CLIENT_TIMEOUT` | `clients` | queue + call + 15 s |
| `PROBE_TIMEOUT` | gateway | 30 s |
| `ANSWER_DEADLINE` | `answer` | five model calls + 60 s |
| `PARSER_CHILD_TIMEOUT` < `PARSER_CLIENT_TIMEOUT` | parser service < `clients` | 240 s < 270 s |
| `EMBED_QUERY_TIMEOUT`, `EMBED_BATCH_TIMEOUT` | `clients` | 15 s, 120 s |
| `LEASE_TTL`, renewed every `LEASE_RENEW_EVERY` | Postgres, `worker` | 120 s, 30 s |
| `SSE_KEEPALIVE` | `api-chat`, `api-content` | 15 s |

Token budgets add up at the smallest allowed context (`MIN_CONTEXT_TOKENS`, 4096): framing,
question, rewrite and draft output come first; `evidence_budget` is what is left for passages.

### Model errors

`openai` maps one upstream call; the gateway adds its own cases. Messages are shown to the student
and never contain upstream text.

| Situation | Error |
|---|---|
| Connect failure, timeout, 408, 429, 500, 502, 503, 504 | `Unavailable(ChatModel)` |
| No free slot within `MODEL_QUEUE_WAIT` | `Unavailable(ChatModel)` |
| 401, 403 | `Upstream(ChatModel, "The model rejected its key. Check it in Settings.")` |
| 404 | `Upstream(ChatModel, "The model or its URL wasn't found. Check it in Settings.")` |
| Any other 4xx | `Upstream(ChatModel, "The model refused the request.")` |
| Unreadable, oversized (8 MB) or empty reply | `Upstream(ChatModel, "The model's reply couldn't be read.")` |
| Reply hit the token limit | Not an error: `ChatResponse.truncated`, which callers treat as unreadable |
| Endpoint deleted | `NotFound` before work starts, `Conflict("That model was removed. Choose another.")` after |
| Private address without a grant, redirect | `Forbidden` |
| Gateway itself unreachable (seen by `clients`) | `Unavailable(Gateway)` |

### Database errors

The schema raises SQLSTATEs; `yn_pg::db_error` maps them. Messages are never read except to tell a
dead credential from a missing grant.

| SQLSTATE | Error |
|---|---|
| 42501, row security or no caller | `Unauthenticated` (session) or `LeaseLost` (lease) |
| 42501 "permission denied" | `Internal`: a missing grant is a bug |
| YN001 | `LeaseLost` |
| YN002 | `TooLarge` |
| YN003 | `Conflict("You've used all your storage. Delete some files first.")` |
| YN004 | `Conflict("That file is already in this notebook.")` |
| YN005 | `Conflict("A file used for this answer was deleted. Ask again.")` |
| YN006 | `Conflict("That file isn't fully processed yet.")` |
| YN007, 23503 | `NotFound` (every foreign key cascades or nulls, so it is a parent you cannot see) |
| YN008 | `Conflict("Wait for your other uploads to finish.")` |
| YN009 | `Conflict("That has already finished.")` |
| YN011 | `Invalid("That file is empty.")` |
| 23505 | `Conflict("That already exists.")` |
| 08xxx, 40001, 40P01, 53300, 55P03, 57P01-03; pool timeout, I/O | `Unavailable(Database)`, retryable |
| Anything else | `Internal`, with the code only |

## Browser-facing HTTP

JSON in and out unless noted. Lists are plain arrays, in the order each port documents. A failure is
an `ErrorBody` with the status from `Error::status()`. Every write needs `Origin` equal to the
public origin. Every route except login, accept-invite and reset-password needs the session cookie.
Another user's id is a 404.

### auth

| Route | Request | Success |
|---|---|---|
| `POST /api/auth/accept-invite` | `AcceptInviteBody` | 201 `AccountView`, sets cookie |
| `POST /api/auth/login` | `LoginBody` | 200 `AccountView`, sets cookie |
| `POST /api/auth/reset-password` | `ResetPasswordBody` | 204; every session of that account ends |
| `POST /api/auth/logout` | none | 204, clears cookie, also without a valid session |
| `GET /api/auth/me` | none | 200 `AccountView` |
| `POST /api/auth/password` | `PasswordBody` | 204, clears cookie; every session ends |

Failed logins are limited per account and per client IP (`AUTH_FAILURES_PER_*`). The client IP
comes only from `x-yn-client-ip`, which the proxy sets and overwrites.

Every token (session, lease, invite, reset) is 64 hex characters from `canon::new_token` and is
stored only as the SHA-256 of its UTF-8 text (`canon::token_hash`, in SQL
`sha256(convert_to(token, 'UTF8'))`). Links issued by `yn-admin` carry the token in the fragment,
so it never reaches a server log:
`<origin>/invite#<token>` and `<origin>/reset#<token>`. The page posts it in the body.

### gateway, management listener

| Route | Request | Success |
|---|---|---|
| `GET /api/endpoints` | none | 200 `EndpointView[]` |
| `POST /api/endpoints` | `EndpointInput` | 201 `EndpointView` |
| `PATCH /api/endpoints/{id}` | complete `EndpointInput` with `revision` | 200 `EndpointView` |
| `DELETE /api/endpoints/{id}` | none | 204 |
| `POST /api/endpoints/{id}/test` | none | 200 `EndpointView` with fresh capabilities |

Create and update run the URL check and a probe first. If either fails, nothing is saved. A stale
`revision` is `Conflict("This model was changed elsewhere. Reload and try again.")`. A changed
`base_url` with a stored key requires the key again (DESIGN 8); it is never sent to the new URL.

### api, content

| Route | Request | Success |
|---|---|---|
| `GET /api/notebooks` | none | 200 `NotebookView[]` |
| `POST /api/notebooks` | `NameBody` | 201 `NotebookView` |
| `GET /api/notebooks/{id}` | none | 200 `NotebookView` |
| `PATCH /api/notebooks/{id}` | `NameBody` | 200 `NotebookView` |
| `DELETE /api/notebooks/{id}` | none | 204 |
| `GET /api/notebooks/{id}/sources` | none | 200 `SourceView[]` |
| `POST /api/notebooks/{id}/sources?filename=<name>` | raw file body, `Content-Type: application/pdf` | 202 `SourceView` |
| `GET /api/sources/{id}` | none | 200 `SourceView` |
| `PATCH /api/sources/{id}` | `SourcePatch` | 200 `SourceView` |
| `DELETE /api/sources/{id}` | none | 204 |
| `GET /api/sources/{id}/original` | none | 200 bytes, inline, `nosniff`, `Cache-Control: private, no-store` |
| `GET /api/jobs/{id}` | none | 200 `JobView` |
| `GET /api/jobs/{id}/events` | none | SSE: `job` events with `JobView`, ends at a final state |
| `POST /api/jobs/{id}/cancel` | none | 204; finished already: 409 |

Upload is a raw body, not multipart. It is stored in `BLOB_PART_BYTES` parts, one short
transaction each, so a slow client holds no transaction; a client idle for `UPLOAD_IDLE` loses the
upload. The first pass accepts only PDF, checked by the `%PDF-` magic bytes as well as the header.
A citation links to `/api/sources/{id}/original#page=<n>`.

### api, chat

| Route | Request | Success |
|---|---|---|
| `GET /api/notebooks/{id}/conversations` | none | 200 `ConversationView[]` |
| `POST /api/notebooks/{id}/conversations` | `NewConversationBody` | 201 `ConversationView` |
| `GET /api/conversations/{id}` | none | 200 `ConversationView` |
| `GET /api/conversations/{id}/messages` | none | 200 `MessageView[]` |
| `POST /api/conversations/{id}/messages` | `AskBody` | SSE, below |

`source_ids` is required: `null` means every ready file, now and later; a list selects files.

An invalid body or session fails with a normal status before the stream starts. Otherwise the
stream is zero or more `progress` events, then exactly one `result` or `error`
(`contracts/fixtures/sse_ask.txt`, `sse_ask_error.txt`):

```
event: progress
data: {"stage":"reading","count":6}

event: result
data: {<MessageView>}
```

`EventSource` cannot POST, so the browser reads the stream with `fetch`. Comment lines are
keep-alives. If the stream breaks, the browser reloads the messages: an answer is either saved
whole or not at all.

## Internal HTTP

No internal route is reachable through the proxy.

| Route | Caller | Contract |
|---|---|---|
| `POST gateway-internal/internal/chat` | api, worker | `ChatRequest` to `ChatResponse`. Either `x-yn-session` + `x-yn-endpoint`, or `x-yn-lease` alone |
| `POST parser/parse` | worker | file bytes to `ParsedDocument`; failure is an `ErrorBody` |
| `POST embedder/v1/embeddings` | api, worker | `EmbedRequest` to `EmbedResponse` (the OpenAI shape) |
| `GET <service>/healthz` | Docker | 204 |

## Database

`migrations/` is the schema, isolation, grants and queue, and DESIGN 9-10 says what it
guarantees. `deploy/db/bootstrap.sql` runs first, as superuser: extension, roles, and the revokes
of schema, temporary-table and large-object creation. Adapters open every transaction with
`yn_pg::begin`, which sets the credential as bound parameters. Lock order: see DESIGN 9.

## Configuration

Secrets come from files so they never show in `docker inspect`. A secret file's content is used
with one trailing newline removed; an empty file is a startup error. Lists are comma-separated.

| Variable | auth | api | worker | gateway | Meaning |
|---|---|---|---|---|---|
| `YN_PUBLIC_ORIGIN` | x | x | | x | exact browser origin, `https://`, or `http://localhost` |
| `YN_BIND` | x | x | x | x | default `0.0.0.0:8080`; health only on the worker |
| `YN_DB_HOST`, `YN_DB_PORT`, `YN_DB_NAME` | x | x | x | x | user is the service name |
| `YN_DB_PASSWORD_FILE` | x | x | x | x | that role's password |
| `YN_GATEWAY_URL` | | x | x | | internal listener base URL |
| `YN_EMBEDDER_URL` | | x | x | | |
| `YN_PARSER_URL` | | | x | | |
| `YN_WORKER_CONCURRENCY` | | | x | | default 2 |
| `YN_INTERNAL_BIND` | | | | x | an address on the `data` network only |
| `YN_MASTER_KEYS_FILE` | | | | x | lines of `<version>:<base64 32 bytes>`; highest seals |
| `YN_BLOCKED_CIDRS` | | | | x | Compose subnets; never reachable, even with a grant. Must not be empty |
| `YN_INSTALLATION_CIDRS` | | | | x | this installation's own public addresses; need a grant |

The gateway image includes the system CA certificates for HTTPS endpoints. Postgres runs with
`log_parameter_max_length = 0` and `log_parameter_max_length_on_error = 0`, so bound tokens never
reach its log.

`yn-admin` takes `YN_DB_HOST`, `YN_DB_PORT`, `YN_DB_NAME`, `YN_DB_SUPERUSER`,
`YN_DB_SUPERUSER_PASSWORD_FILE` and `YN_PUBLIC_ORIGIN` (for links).

| Command | Effect |
|---|---|
| `yn-admin migrate` | Bootstrap and migrations; reads `YN_{AUTH,API,WORKER,GATEWAY}_DB_PASSWORD_FILE` and sets those role passwords |
| `yn-admin invite` | Prints a one-time invite link, valid `INVITE_TTL` |
| `yn-admin reset <login>` | Prints a one-time password reset link, valid `RESET_TTL` |
| `yn-admin disable <login>`, `enable <login>` | Disabling ends every session and stops its jobs being claimed |
| `yn-admin grant <login> <host> <port>`, `revoke ...` | A private endpoint address for that user only |
| `yn-admin quota <login> <bytes>` | Storage quota; default 2 GB |

## Fixtures

`contracts/fixtures/` holds one golden file per shape: every view, every enum value, every error,
every request body (and invalid ones that must be refused), every internal shape and SSE stream,
and the limits the browser mirrors. Rust (`crates/contracts/tests/fixtures.rs`) decodes each file
into the real type and re-encodes it, so any drift fails; TypeScript
(`web/src/lib/api/fixtures.test.ts`) checks each file against its type. A fixture file that no
test reads fails both suites. Change a fixture by hand, in the same commit as the type.
