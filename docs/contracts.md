# Contracts

What the services promise each other and the browser. [`DESIGN.md`](DESIGN.md) says why. The scope
is the first two passes, which are built. Values are starting points. The admin dashboard is part
of it, and so are links.

## Who may call what

| Caller | May call |
|---|---|
| browser | auth, api, gateway management (all through the proxy); Entra External ID |
| auth | database, Entra External ID |
| admin | database, Entra External ID |
| api | database, file store, queue, embedding API, gateway, fetcher |
| worker | database, file store, queue, embedding API, parser, gateway (for scans, later) |
| gateway | database, chat models |
| maintenance | database, file store, queue |
| parser | nothing |
| fetcher | the public addresses that links point to |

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
| Which addresses a link may reach, redirects included | fetcher |
| The size of what a link brings | api, as for an upload |
| Quote checks, verification and repair | the answering code in api |
| Job state, retries and backoff | database; a queue message only wakes the worker |

## Errors

Every failure, public or internal, is `{code, message, retryable, dependency?, retry_at?}`.
`retry_at` says when a usage limit frees up.

| Code | Status | When | Retryable |
|---|---|---|---|
| `unauthenticated` | 401 | no valid session | no |
| `forbidden` | 403 | wrong origin, or a blocked address (of a model or a link) | no |
| `not_found` | 404 | missing, or another user's | no |
| `conflict` | 409 | duplicate file or link, quota, too many uploads, already finished, a link still being read | no |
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
| `POST /api/endpoints` | name, base URL, model, context size, vision, reasoning, key | 201, after a test call |
| `PATCH /api/endpoints/{id}` | the same, with `revision` | 200; a changed URL needs the key again |
| `DELETE /api/endpoints/{id}` | | 204 |
| `PUT /api/endpoints/choice` | a model id, or `shared` | 204 |
| `PUT /api/endpoints/shared` | name, base URL, model, context size, vision, reasoning, key | admins only; 200, after a test call |

### api: notebooks and files

| Route | Request | Result |
|---|---|---|
| `GET`, `POST /api/notebooks` | name | list, or 201 |
| `GET`, `PATCH`, `DELETE /api/notebooks/{id}` | name | notebook, or 204 |
| `GET /api/notebooks/{id}/sources` | | files |
| `POST /api/notebooks/{id}/sources?filename=` | the file as the raw body | 202 file |
| `GET`, `PATCH`, `DELETE /api/sources/{id}` | title, label | file, or 204 |
| `GET /api/sources/{id}/original` | | the file: a PDF shown inline, anything else downloaded |
| `GET /api/sources/{id}/text` | | title, and the units read from the file |
| `GET /api/settings` | | what the browser needs from the configuration (`file_poll_seconds`, `deletion_days`, and `default_model`: the name, URL, model, context size and reasoning flag the shared-model form starts with) |

Files are PDF, Word (`.docx`, `.doc`), PowerPoint (`.pptx`, `.ppt`), text (`.txt`) and Markdown
(`.md`, `.markdown`). PDF, Word and PowerPoint are told by their content; a text or Markdown file
must have one of those names and be UTF-8 without NUL bytes.

While any file is processing, the browser fetches the file list again every `file_poll_seconds`.

A PDF citation links to `/api/sources/{id}/original#page=<n>`. Any other citation opens the
extracted text at the cited unit.

### api: links

| Route | Request | Result |
|---|---|---|
| `POST /api/notebooks/{id}/links` | url | 202 file: the first saved copy of the link |
| `POST /api/links/{id}/refresh` | no body | 202 file: a new copy; or 200 with the latest copy if the content is byte for byte the same |

A link is an `http` or `https` address without a user name; its query is kept and its `#` part
dropped. The request waits while the address is fetched. It may lead to a web page or to any kind of
file that can be added, and is held to the same size and storage limits; a web page is held to the
text file's size limit. Where there are more than `fetch_max_redirects` redirects, the address answers
with an error, it cannot be reached or takes too long, or what is there cannot be read, the result is
`invalid`; a private address, at the first hop or a later one, is `forbidden`. Nothing is kept of a
link whose first fetch fails. A notebook holds an address once.

Each saved copy is a file, read, cited, shown and downloaded like an upload, with `link: {id, url,
newer, error, searchable}` (`link` is null for an upload). `newer` says a later copy exists, `error`
why a later one could not be read, and `searchable` that a copy of the link is ready. The list of a
notebook's files shows a link once, as its latest copy; one that could not be read is passed over
for an earlier one. Refreshing is refused with `conflict` while a copy is being read. Search uses the latest copy that is ready. A replaced copy no answer cites
is removed after `note_version_keep_days`; a cited one is kept, so the citation opens it. Deleting any
copy with `DELETE /api/sources/{id}` deletes the link and every copy.

A web page is read as text, in the character set the server names for it, cut at its headings, and
cited by heading and paragraph. Scripts, menus
(`nav`), footers, asides and form controls are left out, and images are not read. A page that shows
its text only by running JavaScript cannot be read. It is downloaded as a `.html` file, never shown
as a page of this site.

### api: notes

| Route | Request | Result |
|---|---|---|
| `GET`, `POST /api/notebooks/{id}/notes` | title, body | list (without bodies), or 201 note |
| `GET`, `PATCH`, `DELETE /api/notes/{id}` | title, body | note, or 204 |
| `GET /api/notes/{id}/versions/{version}` | | title, units, created, whether a newer version exists |

Saving writes a new version when the text changed, and search uses only the current one. A version
that a saved answer cites is kept as long as the note is.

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
| model | account | id, name, base URL, model, context size, has key, capabilities (`vision`, `reasoning`), revision |
| notebook | account | id, name, created |
| file | notebook | id, title, label, type, size, status, progress (parsed, chunks total, chunks embedded), error, pages (units read), created, link (null, or id, url, newer, error and searchable) |
| note | notebook | id, title, body, version, status (`processing`, `ready` or `failed`), error, updated |
| unit | file or note version | location, text |
| conversation | notebook | id, title, created |
| message | conversation | id, role, question text, outcome, refusal, claims, citations, incomplete, created |
| claim | message | id, text, kind (`stated` or `derived`), steps, numbers of the citations it uses |
| citation | message | number, file id (empty once the file is deleted), note (id and version, or empty), title, location |

A location is part of a citation and of a unit, in one of four forms: `{page}`, `{slide}`,
`{heading, paragraph}` (the heading is empty before the first one, and paragraphs are numbered on
through sections that share a heading) or `{lines: [from, to]}`. A message's citations are listed once, and several claims may use the same
one.

## Internal calls

| Call | Caller | Contract |
|---|---|---|
| gateway model | api | the context size of the user's chosen model |
| gateway chat | api, worker | messages, max tokens, temperature, optional JSON schema; returns content and whether it was cut off. The api sends the session; the worker sends its lease |
| parser | worker | file bytes and their media type; returns text per unit with its location, and whether a unit may hold more than its text |
| embedding API | api, worker | OpenAI-compatible; returns vectors of whatever size the model uses |
| queue message | api, maintenance to worker | the job id only |
| fetch | api to fetcher | a URL; returns the bytes as they arrive, the server's content type and, in `x-final-url`, the address they came from after redirects |

No internal route is reachable through the proxy.

## Limits and timeouts

**No limit is written into the code, the browser pages or the proxy.** Every size, count, length,
time and tuning number is set in one configuration file (`config/yournotes.toml`) that every
service reads at startup, so changing one needs a restart, not a code change. Limits the database
enforces are copied into it from the same file when the installation starts. A user's storage limit
can also be changed on the admin dashboard; the file gives the default. The values below are the
defaults; the file lists them all, with comments.

| Limit | Default |
|---|---|
| File | 100 MB, 1,000 pages, 20 MB of text |
| Text or Markdown file | 5 MB; plain text is read in units of 60 lines |
| Word or PowerPoint file | refused if its zip holds over 10,000 entries, or unpacks to over 400 MB or 200 times its packed size |
| Note | 100,000 characters; a request that saves one, 700 KB |
| Replaced note version no answer cites | kept 30 days |
| Storage per user | 2 GB |
| Uploads at once per user | 2 |
| Jobs at once per user | 2 |
| Question | 2,000 characters |
| Link | 2,000 characters; fetched within 60 s, redirects included; at most 5 redirects, each address checked again |
| Heading a passage is cited by | cut at 200 characters; the whole heading stays in the text |
| Web page | refused if one tag or comment runs much past 512 KB |
| Shared model, per user, per 5 hours and per day | 2,000,000 and 5,000,000 tokens, far above normal use |
| Smallest model context | 4,096 tokens |
| Session | 30 days |
| Whole answer | 60 s |
| One model call, and waiting for a free slot | 20 s and 10 s, within the answer limit |
| A rate-limited model (429) | retried once after 2 s, within the one call's 20 s |
| Embedding a question | 15 s |
| Parsing one file | 240 s and 1,024 MB of memory; the worker waits 30 s longer than the parser |
| Job lease | 120 s, renewed every 30 s |
| Job failures before giving up | 5 |
| Request bodies other than uploads and saving a note | 64 KB; the gateway's internal model call 16 MB |
| Names, titles, labels | 200, 200 and 100 characters; conversation titles 80; model names 100, model ids 200, emails 254 |
| Models per person | 20 |
| Context size a model may be given | 4,096 to 2,000,000 tokens |
| Context size the shared-model form starts with | 10,000 tokens |
| Upload | blocks of 4 MB; dropped after 60 s with no data; swept after 3,600 s with no activity (a slow trickle counts as activity) |
| Model concurrency | 1 for a person's own model, 4 for the shared one |
| Admin sign-in age | 3,600 s |
| Deleted account's data kept | 30 days |
| Search | 30 passages from each search, 8 kept, fusion constant 60, 64 keyword terms |
| Passages | cut near 350 tokens, never past 500 |
| Page flagged | under 50 characters, over 5% unreadable, or an image over 50% of the page |
| Answer | draft 1,500 and verify 600 reply tokens; at most 16 claims, 8 citations each, 4,000 characters each |
| Conversation context | 6 earlier messages, 600 characters each |
| Quote check | under 15 characters must be a whole line with a word of 6 letters or an equation; over 8,000 characters, or under 3 letters and digits, refused |
| Reasoning model | 8,000 extra reply tokens |
| Database connections | auth 8, admin 4, api 16, gateway 12, worker 4, maintenance 2; waiting for one is given up after 10 s |
| Request id sent in | used only at 8 to 64 characters |
| Temporary password | 24 random characters after a fixed prefix |
| File list refresh while processing | 3 s |
| Job back-off | 5 s doubling to 300 s; 32 jobs looked at when claiming |

## Configuration

| Setting | Used by |
|---|---|
| Public origin | every browser-facing service |
| Database address and each service's password | auth, admin, api, worker, gateway, maintenance |
| Entra tenant, client id and secret | auth, admin (with separate permissions) |
| File store and queue addresses | api, worker, maintenance |
| Embedding URL, model and key | api, worker; migrate reads the model name for `reembed` |
| Gateway and parser addresses | api, worker |
| Fetcher address | api |
| `FETCH_PRIVATE`: private `host:port` a link may reach, comma separated. Development only, for the test provider | fetcher |
| Keys that encrypt model keys, blocked address ranges | gateway |

## Logs

One JSON line per event: `time`, `level`, `service`, `event`, `request_id`, and where relevant
`account_id`, `file_id`, `duration_ms`, `error_code`. Every line written while handling a signed-in
request carries its `account_id`. Never document text, questions, answers,
tokens or keys. The request id travels between services and in queue messages.

Audit records: time, admin, action, account acted on.
