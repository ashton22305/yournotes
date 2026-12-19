# Contracts

What the services promise each other and the browser. [`DESIGN.md`](DESIGN.md) says why. The scope
is the first pass, which is built. Values are starting points. The admin dashboard is part
of it. Notes and links are in the MVP, but not this first pass.

## Who may call what

| Caller | May call |
|---|---|
| browser | auth, api, gateway management (all through the proxy); Entra External ID |
| auth | database, Entra External ID |
| admin | database, Entra External ID |
| api | database, file store, queue, embedding API, gateway |
| worker | database, file store, queue, embedding API, parser, gateway (for scans, later) |
| gateway | database, chat models |
| maintenance | database, file store, queue |
| parser | nothing |

## Who owns each rule

Each check has one owner. Others rely on it and do not repeat it.

| Rule | Owner |
|---|---|
| Which accounts exist | Entra External ID |
| Who the caller is, and which rows they reach | database |
| Writes come from our own origin | every browser-facing service |
| Request shape, size and unknown fields | the service that receives it |
| Duplicate file, quota, uploads in flight | database |
| Citation is in scope when saved | database |
| Quote checks, verification and repair | the answering code in api |
| Job state, retries and backoff | database; a queue message only wakes the worker |

## Errors

Every failure, public or internal, is `{code, message, retryable, dependency?, retry_at?}`.
`retry_at` says when a usage limit frees up.

| Code | Status | When | Retryable |
|---|---|---|---|
| `unauthenticated` | 401 | no valid session | no |
| `forbidden` | 403 | wrong origin, or a blocked address | no |
| `not_found` | 404 | missing, or another user's | no |
| `conflict` | 409 | duplicate, quota, too many uploads, already finished | no |
| `lease_lost` | 409 | the worker no longer owns the job (internal) | no |
| `too_large` | 413 | over a size limit | no |
| `invalid` | 422 | bad input | no |
| `rate_limited` | 429 | too many requests | yes |
| `internal` | 500 | a bug; details only in logs | no |
| `upstream` | 502 | a dependency answered unusably | no |
| `unverified` | 502 | no claim of an answer passed checking | yes |
| `unavailable` | 503 | a dependency is down or slow | yes |

Messages are written for students and never repeat text from another service.

## Browser-facing HTTP

JSON in and out unless noted. Every write needs a matching `Origin`. Everything except sign-in and
its callback needs the session cookie.

### auth

| Route | Result |
|---|---|
| `GET /api/auth/login` | redirect to Entra |
| `GET /api/auth/callback` | checks Entra's reply, sets the cookie, redirects to the app |
| `GET /api/auth/me` | the signed-in account, and whether it is an admin |
| `POST /api/auth/logout` | 204, clears the cookie |

### admin

Every route needs the admin role and a sign-in from the last hour, else 403.

| Route | Request | Result |
|---|---|---|
| `GET /api/admin/accounts` | | id, email, status, storage used, storage limit |
| `POST /api/admin/accounts` | email | 201, `{id, email, temporary_password}`, the password this once |
| `PATCH /api/admin/accounts/{id}` | enabled, storage limit | the account |
| `DELETE /api/admin/accounts/{id}` | | 204; data removed 30 days later |

Disabling or deleting your own account is a `conflict`.

### gateway: model settings

| Route | Request | Result |
|---|---|---|
| `GET /api/endpoints` | | `{models, shared, choice}`: never keys; only admins see where the shared model is |
| `POST /api/endpoints` | name, base URL, model, context size, key | 201, after a test call |
| `PATCH /api/endpoints/{id}` | the same, with `revision` | 200; a changed URL needs the key again |
| `DELETE /api/endpoints/{id}` | | 204 |
| `PUT /api/endpoints/choice` | a model id, or `shared` | 204 |
| `PUT /api/endpoints/shared` | name, base URL, model, context size, key | admins only; 200, after a test call |

### api: notebooks and files

| Route | Request | Result |
|---|---|---|
| `GET`, `POST /api/notebooks` | name | list, or 201 |
| `GET`, `PATCH`, `DELETE /api/notebooks/{id}` | name | notebook, or 204 |
| `GET /api/notebooks/{id}/sources` | | files |
| `POST /api/notebooks/{id}/sources?filename=` | the PDF as the raw body | 202 file |
| `GET`, `PATCH`, `DELETE /api/sources/{id}` | title, label | file, or 204 |
| `GET /api/sources/{id}/original` | | the PDF, shown inline |

While any file is processing, the browser fetches the file list again every few seconds.

A citation links to `/api/sources/{id}/original#page=<n>`.

### api: conversations

| Route | Request | Result |
|---|---|---|
| `GET`, `POST /api/notebooks/{id}/conversations` | no body | list, or 201 |
| `GET`, `PATCH`, `DELETE /api/conversations/{id}` | title | conversation, or 204 |
| `GET /api/conversations/{id}/messages` | | messages |
| `POST /api/conversations/{id}/messages` | question | stream |

The stream is zero or more `progress` events, then one `result` or `error`. If it breaks, the
browser reloads the messages: an answer is saved whole or not at all.

## Shapes

What the browser receives, and what each thing belongs to.

```mermaid
classDiagram
    direction LR
    Account "1" *-- "*" Model
    Account "1" *-- "*" Notebook
    Notebook "1" *-- "*" File
    Notebook "1" *-- "*" Conversation
    Conversation "1" *-- "*" Message
    Message "1" *-- "*" Claim : answers only
    Message "1" *-- "*" Citation : answers only
    Claim "*" --> "1..*" Citation : uses
    Citation "*" ..> "0..1" File : points to
```

A filled diamond means "belongs to": deleting the owner deletes it. A citation outlives its file.

| Shape | Belongs to | Fields |
|---|---|---|
| account | | id, email, is admin |
| model | account | id, name, base URL, model, context size, has key, capabilities, revision |
| notebook | account | id, name, created |
| file | notebook | id, title, label, type, size, status, progress (parsed, chunks total, chunks embedded), error, pages, created |
| conversation | notebook | id, title, created |
| message | conversation | id, role, question text, outcome, refusal, claims, citations, incomplete, files not ready, created |
| claim | message | id, text, kind (`stated` or `derived`), steps, numbers of the citations it uses |
| citation | message | number, file id (empty once the file is deleted), file title, location |

A location is part of a citation, in one of three forms: `{page}`, `{slide}` or
`{heading, paragraph}`. A message's citations are listed once, and several claims may use the same
one.

## Internal calls

| Call | Caller | Contract |
|---|---|---|
| gateway model | api | the context size of the user's chosen model |
| gateway chat | api, worker | messages, max tokens, temperature, optional JSON schema; returns content and whether it was cut off. The api sends the session; the worker sends its lease |
| parser | worker | file bytes; returns text per page with how much was unreadable or image |
| embedding API | api, worker | OpenAI-compatible; returns vectors of whatever size the model uses |
| queue message | api, maintenance to worker | the job id only |

No internal route is reachable through the proxy.

## Limits and timeouts

All of these are set in one configuration file that every service reads at startup, so changing one
needs a restart, not a code change. Limits the database enforces are copied into it from the same
file when the installation starts. A user's storage limit can also be changed on the admin
dashboard; the file gives the default. The values below are the defaults.

| Limit | Default |
|---|---|
| File | 100 MB, 1,000 pages, 20 MB of text |
| Storage per user | 2 GB |
| Uploads at once per user | 2 |
| Jobs at once per user | 2 |
| Question | 2,000 characters |
| Shared model, per user, per 5 hours and per day | tokens; values not set, far above normal use |
| Smallest model context | 4,096 tokens |
| Session | 30 days |
| Whole answer | 210 s |
| One model call, and waiting for a free slot | 90 s and 30 s, within the answer limit |
| Embedding a question | 15 s |
| Parsing one file | 240 s |
| Job lease | 120 s, renewed every 30 s |
| Job failures before giving up | 5 |

## Configuration

| Setting | Used by |
|---|---|
| Public origin | every browser-facing service |
| Database address and each service's password | auth, admin, api, worker, gateway, maintenance |
| Entra tenant, client id and secret | auth, admin (with separate permissions) |
| File store and queue addresses | api, worker, maintenance |
| Embedding URL, model and key | api, worker |
| Gateway and parser addresses | api, worker |
| Keys that encrypt model keys, blocked address ranges | gateway |

## Logs

One JSON line per event: `time`, `level`, `service`, `event`, `request_id`, and where relevant
`account_id`, `file_id`, `duration_ms`, `error_code`. Never document text, questions, answers,
tokens or keys. The request id travels between services and in queue messages.

Audit records: time, admin, action, account acted on.
