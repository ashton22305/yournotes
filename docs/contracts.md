# Contracts

How the parts of yournotes fit together. [`DESIGN.md`](DESIGN.md) says why; this says exactly what.
The scope is the **first pass** (DESIGN section 18, steps 1-6).

| Boundary | Contract | Checked by |
|---|---|---|
| Rust component to Rust component | `crates/contracts/src/ports.rs` | compiler, generated mocks |
| JSON shapes | `crates/contracts/src/{model,wire,error}.rs` | golden files in `contracts/fixtures/` |
| Database | `migrations/` | `scripts/dev dbtest` |
| HTTP | this file | router tests with mocked ports, web tests with mocked fetch |

## Rules

1. A component depends on `yn-contracts`, plus `yn-pg` (stores) or `yn-http-kit` (routers), and on
   no other component. `crates/server` is the only place implementations meet.
2. Test a component by mocking the ports it consumes. Only `store-*` tests use Postgres.
3. Changing a contract is its own commit, with every implementer and consumer updated.
4. Never log or put in an error: document text, questions, answers, tokens, keys, upstream bodies.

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
| `grounding` | `Grounder` | `ChatModel` |
| `answer` | `Answerer` | `ConversationStore`, `Retriever`, `Grounder`, `ChatModel` |
| `ingest` | `JobHandler` | `IngestStore`, `Parser`, `Chunker`, `Embedder` |
| `worker` | claim and renew loop | `JobQueue`, `JobHandler` |
| `clients` | `ChatModel`, `Parser`, `Embedder` over HTTP | internal HTTP |
| `vault` | `KeyVault` | none |
| `netguard` | `Outbound` | network |
| `openai` | `Upstream` | `Outbound` |
| `gateway` | endpoint routes, internal chat, `ChatModel` | `EndpointStore`, `KeyVault`, `Outbound`, `Upstream` |
| `admin` | `yn-admin` CLI | Postgres as superuser |
| `evals` | evaluation runner | public HTTP API |
| `server` | four binaries | everything |

## Browser-facing HTTP

JSON in and out unless noted. Lists are plain arrays. A failure is an `ErrorBody` with the status
from `Error::status()`. Every write needs `Origin` equal to the public origin. Every route except
login and accept-invite needs the session cookie. Another user's id is a 404.

### auth

| Route | Request | Success |
|---|---|---|
| `POST /api/auth/accept-invite` | `AcceptInviteBody` | 201 `AccountView`, sets cookie |
| `POST /api/auth/login` | `LoginBody` | 200 `AccountView`, sets cookie |
| `POST /api/auth/logout` | none | 204, clears cookie, also without a valid session |
| `GET /api/auth/me` | none | 200 `AccountView` |
| `POST /api/auth/password` | `PasswordBody` | 204, clears cookie |

### gateway, management listener

| Route | Request | Success |
|---|---|---|
| `GET /api/endpoints` | none | 200 `EndpointView[]` |
| `POST /api/endpoints` | `EndpointInput` | 201 `EndpointView` |
| `PATCH /api/endpoints/{id}` | complete `EndpointInput` | 200 `EndpointView` |
| `DELETE /api/endpoints/{id}` | none | 204 |
| `POST /api/endpoints/{id}/test` | none | 200 `EndpointView` with fresh capabilities |

Create and update run the URL check and a probe first. If either fails, nothing is saved.
A changed `base_url` without a `key` drops the stored key; it is never sent to the new URL.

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
| `POST /api/jobs/{id}/cancel` | none | 204 |

Upload is a raw body, not multipart, so it streams to Postgres in 1 MB rows. The first pass accepts
only PDF, checked by the `%PDF-` magic bytes as well as the header. A citation links to
`/api/sources/{id}/original#page=<n>`.

### api, chat

| Route | Request | Success |
|---|---|---|
| `GET /api/notebooks/{id}/conversations` | none | 200 `ConversationView[]` |
| `POST /api/notebooks/{id}/conversations` | `NewConversationBody` | 201 `ConversationView` |
| `GET /api/conversations/{id}` | none | 200 `ConversationView` |
| `GET /api/conversations/{id}/messages` | none | 200 `MessageView[]` |
| `POST /api/conversations/{id}/messages` | `AskBody` | SSE, below |

An invalid body or session fails with a normal status before the stream starts. Otherwise the
stream is zero or more `progress` events, then exactly one `result` or `error`:

```
event: progress
data: {"stage":"reading","count":6}

event: result
data: {<MessageView>}
```

`EventSource` cannot POST, so the browser reads the stream with `fetch`. Comment lines are
keep-alives.

## Internal HTTP

No internal route is reachable through the proxy.

| Route | Caller | Contract |
|---|---|---|
| `POST gateway-internal/internal/chat` | api, worker | `ChatRequest` to `ChatResponse`. Either `x-yn-session` + `x-yn-endpoint`, or `x-yn-lease` alone |
| `POST parser/parse` | worker | file bytes to `ParsedDocument`; failure is an `ErrorBody` |
| `POST embedder/v1/embeddings` | api, worker | OpenAI shape: `{"model","input":[...]}` to `{"data":[{"index","embedding"}]}` |
| `GET <service>/healthz` | Docker | 204 |

## Configuration

Secrets come from files so they never show in `docker inspect`.

| Variable | auth | api | worker | gateway | Meaning |
|---|---|---|---|---|---|
| `YN_PUBLIC_ORIGIN` | x | x | | x | exact browser origin |
| `YN_BIND` | x | x | x | x | default `0.0.0.0:8080`; health only on the worker |
| `YN_DB_HOST`, `YN_DB_PORT`, `YN_DB_NAME` | x | x | x | x | user is the service name |
| `YN_DB_PASSWORD_FILE` | x | x | x | x | that role's password |
| `YN_GATEWAY_URL` | | x | x | | internal listener base URL |
| `YN_EMBEDDER_URL` | | x | x | | |
| `YN_PARSER_URL` | | | x | | |
| `YN_WORKER_CONCURRENCY` | | | x | | default 2 |
| `YN_INTERNAL_BIND` | | | | x | an address on the `data` network only |
| `YN_MASTER_KEYS_FILE` | | | | x | lines of `<version>:<base64 32 bytes>`; highest seals |
| `YN_BLOCKED_CIDRS` | | | | x | Compose subnets; never reachable, even with a grant |
| `YN_INSTALLATION_CIDRS` | | | | x | this installation's own public addresses; need a grant |

`yn-admin` takes `YN_DB_HOST`, `YN_DB_PORT`, `YN_DB_NAME`, `YN_DB_SUPERUSER` and
`YN_DB_SUPERUSER_PASSWORD_FILE`. `yn-admin migrate` also reads
`YN_{AUTH,API,WORKER,GATEWAY}_DB_PASSWORD_FILE` and sets those role passwords.
