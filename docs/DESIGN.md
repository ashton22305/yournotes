# yournotes design

**Status: 21 Dec 2026.** The first two passes (the second is `pass2.md`) are built and run with Docker
Compose. It has not yet run
against a real Entra tenant or chat model, the quality of answers is not measured, and
nothing is deployed to Azure.

yournotes is a study assistant that answers only from a user's own class material. It generates
grounded answers, quizzes, flashcards and study guides, with citations to the original.

## Features in the first pass

The first pass took PDF files only; the second added Word, PowerPoint, text, Markdown and notes.
The MVP adds the rest:

| Types | A citation points to |
|---|---|
| PDF (built) | page |
| Word, `.docx` and `.doc` (built): read directly, original kept for download | heading and paragraph |
| PowerPoint, `.pptx` and `.ppt` (built): read directly, original kept for download | slide |
| Plain text, Markdown (built) | lines, or heading and paragraph |
| Notes (built), versioned | heading and paragraph, in the version cited |
| Images (PNG, JPEG) and scanned PDF pages (built; need a model that reads images) | image or page, shown as its picture |
| Spreadsheets | sheet and rows |

Audio and video are out of scope.

A student can:

1. Sign in with an account the admin created.
2. Use the shared chat model, or add their own.
3. Make notebooks, add files to them and write notes.
4. Ask questions about a notebook. Every question searches all its files.
5. Get an answer made only from those files, or be told they don't cover the question.
6. See which file and page each point came from, and open the PDF there.
7. Keep many conversations in a notebook.
8. Delete conversations, files and notebooks.

An admin can manage accounts from an admin dashboard: add, disable and delete people, set storage
limits, and set the shared chat model. Who is an admin is set in Azure only, never from the dashboard. Usage figures and
system settings may be added later.

A student can also add a link to a web page or a file, which is read like an upload and fetched again
only when asked (section 11).

Answers draw on notes. The user may type anything into a note.

After the MVP: the model creates and changes notes, and possibly files. What it writes follows the
same rules as an answer (only what the user's material supports, cited and checked), and answers may
draw on it.

Also in the MVP: quizzes, flashcards, study guides and export (section 18).

## 1. Decisions

| Topic | Decision |
|---|---|
| Deployment | Docker Compose locally for development and testing; Azure for the cloud. Multi-user, invite-only |
| Chat model | A shared default provided by the operator, and users may add their own |
| Backend | Rust and Axum: separate `auth`, `api`, `worker` and `gateway` processes |
| Frontend | Static Astro pages with Svelte components, under a strict CSP |
| Database | Postgres 17 with pgvector |
| Files and queue | Azure Blob Storage and Storage Queue; the Azurite emulator locally |
| Repositories | A shared Rust crate, not processes |
| Parser | Separate container with no credentials and no network route out |
| Embeddings | An OpenAI-compatible API chosen by the operator, not tied to Azure. Local setups may run a small model in Compose |
| Sign-in | Microsoft Entra External ID, in the cloud and locally; a fake provider in tests |
| Language | English only for now |
| Derived answers | Allowed, labelled, with every premise cited |
| Storage | 2 GB per user by default, configurable by the admin |
| Passwords | Held and reset by Entra External ID, never by us |
| Subscriptions | Possible later, not in the MVP (section 19) |
| Reranker | None, unless retrieval proves to need one |
| Control flow | Code decides the steps. The model fills in schema-constrained results |

## 2. Invariants

1. Every displayed claim cites a source or note, and a location in it, in the user's notebook. A
   derived claim is labelled and cites every premise.
2. Code enforces grounding. Prompts are never the only control.
3. A user's own endpoint is used only for that user. A question is never silently moved from one
   model to another.
4. No service accepts a user id as proof of identity.
5. "Not in your material" is a normal result. A failure is never reported as one. That includes an
   answer whose claims all fail checking.
6. Uploaded files and model output are untrusted.
7. Material leaves the installation only for the owner's browser, the chat model used for their
   question (their own or the shared one), or the operator's embedding provider.

## 3. Architecture

### Overall

```
                                        Browser
                                           | HTTPS
          +--------------------------------|---------------------------------+
          |                                |                                 |
          |                                v                                 |
          |                           +---------+                            |
          |       +------------+------|  proxy  |------+-------------+       |
          |       |            |      +---------+      |             |       |
          |       v            v           v           v             v       |
          |  +---------+  +---------+ +---------+ +---------+   +---------+  |
ENTRA <------|   auth  |  |   web   | |  admin  | |   api   |-->| gateway |-----> CHAT
EXTERNAL  |  +---------+  +---------+ +---------+ +---------+   +---------+  |    MODEL
ID        |                                          |   |            ^      |  (outside)
          |                          job waiting     |   |            |      |
          |                         +----------------+   |            | chat |
          |                         |                    |            |      |
          |                         |                    |            |      |
          |                         v                    |            |      |
          |                    +---------+               |            |      |
          |                    |  queue  |               | embed      |      |
          |                    +---------+               +------------|--------> EMBEDDING
          |                         | wakes              |            |      |     API
          |                         |                    |            |      |
          |                         v                    |            |      |
          |                    +---------+               |            |      |
          |                    |  worker |---------------+            |      |
          |                    +---------+----------------------------+      |
          |                         |                 chat, for scans        |
          |                         | parse                                  |
          |                         |                                        |
          |                         v                                        |
          |                    +---------+                                   |
          |                    |  parser |                                   |
          |                    +---------+                                   |
          |                                                                  |
          |  postgres     used by auth, admin, api, gateway, worker, maintenance|
          |  file store   used by api, worker, maintenance                   |
          |                                                                  |
          |  maintenance  scheduled job: cleans up, re-sends queue messages  |
          |                                                                  |
          +------------------------------------------------------------------+

```

Both auth and admin talk to Entra External ID. The proxy sends model settings to the gateway. The api and worker send it chat calls. Not drawn: the api asks the
`fetcher` for what a link points to, and only the fetcher reaches those sites.

### Where each part runs

| Part | Local (Compose) | Azure |
|---|---|---|
| proxy | container | Container App, the only public one |
| web, auth, admin, api | containers | Container Apps, internal |
| gateway | container | Container App, internal, at most one copy |
| parser | container | Container App, internal |
| fetcher | container | Container App, internal |
| sign-in | Entra External ID | Entra External ID |
| embeddings | small local model, or a hosted API | hosted API |
| worker | container | Container Apps job, started by the queue |
| maintenance | container on a timer | Container Apps job, on a schedule |
| postgres | container with pgvector | Azure Database for PostgreSQL |
| file store | Azurite | Blob Storage |
| queue | Azurite | Storage Queue |
| secrets | files | Container Apps secrets or Key Vault |

The same container images run in both places. Code reaches files and the queue through two small
interfaces, so another provider would mean new adapters, not a redesign.

yournotes never downloads, starts or manages a chat model. In the cloud, a model must have a public
address: one running on the user's own computer cannot be reached.

### The api and the worker are separate

They never call each other. The api records a job in the database and then puts a message on the
queue. The message wakes the worker, which claims the job from the database. The database, not the
queue, says what state a job is in.

| Work | Runs in | Why |
|---|---|---|
| Sign in, notebooks, upload, download | auth or api | Fast |
| Chat answer | api | The user is waiting |
| Reading and indexing files | worker | Minutes long, must survive restarts |
| Quiz, flashcards, study guide (later) | worker | Many model calls |

## 4. Services

| Service | In one line | Database role |
|---|---|---|
| proxy | The only way in: TLS, routing, body limits | none |
| web | Static pages | none |
| auth | Who you are | `auth` |
| admin | The admin dashboard: accounts and storage limits | `admin` |
| api | Your notebooks, files and questions | `api` |
| worker | Turns uploaded files and notes into searchable text | `worker` |
| gateway | Your models, and every call to them | `gateway` |
| parser | File to text by page | none |
| fetcher | What a link points to | none |
| maintenance | Cleans up what failures leave behind | `worker` |
| postgres | All records and search data | |

The route shapes are in [`contracts.md`](contracts.md).

### proxy

The proxy is outside this repository. Compose includes a stand-in (`deploy/proxy.Caddyfile`) so the
system can be tried locally; it does TLS and routing and nothing else. What the services expect of
a proxy: `/api/auth` goes to auth, `/api/admin` to admin, `/api/endpoints` to the gateway's
management listener, the rest of `/api` to api, and `/` to web. The gateway's internal listener is
never routed. Every size and time limit belongs to the services (see Limits in
[`contracts.md`](contracts.md)), not the proxy.

### web

- Serves the Astro build: sign in, notebooks, notebook (files and conversation) and settings.
- Holds no data. The browser calls auth, api and gateway directly through the proxy.

### auth

- **Does:** send the browser to Entra External ID, check what comes back, start and end our
  session, say who is signed in.
- **Reads and writes:** local account records, sessions.
- **Calls:** the database and Entra External ID.
- **Never sees:** passwords, notebooks, files, answers or model keys.

### admin

- **Does:** lists accounts; adds, disables, re-enables and deletes them; sets storage limits.
- **Who may use it:** only someone with the admin role in Entra. The role is granted in Azure, never
  from the dashboard. It is read at sign-in, and admin actions need a sign-in from the last hour, so
  removing the role takes effect within that time.
- **Sees:** email, status, storage used and storage limit. Never notebooks, files, notes or
  conversations. Storage used comes from a database function that returns totals only.
- **Adding a person:** creates the account in Entra with a temporary password, shown to the admin
  once and never stored or logged. It must be changed at first sign-in.
- **Disable or delete:** changes Entra, then ends the account's sessions and job leases here. An
  admin cannot do either to their own account.
- **Calls:** the database and Entra External ID. It is the only service allowed to manage accounts
  in Entra.

### api

One process with two areas.

**Content** (notebooks, files, jobs):

- **Does:** create, rename and delete notebooks; take uploads; list, rename, delete and serve
  files and the text read from them; create, save and delete notes; report and cancel processing.
- **Upload:** checks type and size, streams the file into the file store, then finishes in one
  database transaction: duplicate check, quota and a job. Then it puts a message on the queue.

**Chat** (conversations and answers):

- **Does:** create, list, rename and delete conversations, list messages, answer a question.
- **Answering:** runs section 12 while the user waits, streaming progress. It saves the question,
  answer and citations together, or nothing.
- **Calls:** the database, the embedding API (the question) and the gateway (draft, verify, repair), passing on the user's session.

The api never holds a model key, creates a session or claims a job.

### worker

- **Does:** started by a queue message; claims a job, holds a lease on it, and processes one file
  or note version.
- **Steps:** load the original; parse; save pages and chunks; embed the chunks in batches; mark the
  file ready. Then, for a file with pictures, read them with the job's chat model.
- **Resumes:** after a restart it embeds only the chunks that have no vector. Parsing is redone only
  if its result was not saved.
- **Calls:** the database, the parser, the embedding API and, to read pictures, the gateway with its
  lease. A file without pictures needs no chat model.
- **Reaches:** only the file or note version named by the job it holds.
- **Two ways to run:** locally it runs all the time, waiting on the queue. On Azure it is a Container
  Apps job started by a queue message: it works through what is waiting, then exits, so it costs
  nothing while idle (`WORKER_DRAIN=true`).

### gateway

The only service that reads model keys or connects to a model. It has two listeners.

- **Management** (through the proxy): list, add, change and delete the user's models, and record
  which one they use. Admins set the shared model. Adding or changing one checks the URL and tries
  the model before saving (section 8).
- **Internal** (api and worker only): one chat call. The api sends the user's session, and the user's
  chosen model is used; the worker sends its lease, and the job fixes the model: the one its owner had
  chosen when the job was queued. If that model is deleted the job's calls are refused. The shared
  model's limits count a job's calls as they count questions, and a job waits when they run out.
- **Keeps:** one queue per model, chat ahead of jobs (section 8, calls).
- **Never sees:** the content tables. It gets prompts as they pass through and stores none.

### parser

- **Does:** takes file bytes, returns text for each unit (page, slide, section or block of lines) with
  its location, and marks pages it could not read well. It draws a picture of each PDF page that
  needs one.
- **Isolation:** no credentials, database or network route out; each file in a child process with
  time and memory limits.

### fetcher

- **Does:** takes a URL from the api and passes back what is there.
- **Isolation:** it reaches the internet, and has no database access, storage access or keys. It
  cannot reach any other service: only the api reaches it, and the api listens only on the network it
  shares with the proxy.
- **Addresses:** the gateway's checks (section 8), on every hop, except that a public page may be plain
  `http`, since nothing secret is sent. There are no grants: no student can fetch a private address.
  It follows a few redirects (a setting, 5), sends no cookies and uses no proxy.
- **If down:** adding and refreshing a link fail with a retryable error; saved copies still work.

### Embedding API (not one of our services)

- The api (questions) and worker (chunks) send text to an OpenAI-compatible embeddings endpoint.
  The operator sets its URL, model and key. Students never choose it.
- Locally it may be a small model in a Compose container, so no key is needed.
- **If down:** questions fail with a retryable error, with no fallback to keyword search; file
  processing waits.
- The vector size is not fixed in the design or the schema: it is whatever the configured model
  returns. Each chunk records its model and size.
- Vectors from different models cannot be compared. Changing model means re-indexing everything.

### maintenance

Runs on a timer, because nothing else is running all the time:

- removes the data of accounts deleted more than 30 days ago;
- removes abandoned uploads;
- deletes files whose records are gone;
- puts a new queue message for any job that is waiting or whose worker stopped.

### postgres

- Holds all records, and enforces who may touch what (section 9). Services do not rely on each
  other for that.
- Migrations and private model addresses are handled by hand: locally as a command, on Azure as a one-off job.

Notebooks, quizzes and citations are parts of the api, not services: they share transactions.

Answering code must not be able to save an answer that skipped verification. A verifier that lies
would defeat that step, but not the quote checks, which run in code.

## 5. Boundaries and networks

The rule in both places: only the proxy is reachable from outside, only the gateway needs to reach
chat models, and the parser needs to reach nothing. Besides the gateway, only auth and admin
(Entra) and the api and worker (embeddings) call out. The `fetcher` (links, section 11) also reaches
the internet, and nothing inside.

### Local

| Network | Members | Type |
|---|---|---|
| edge | proxy | normal; publishes the HTTPS port |
| front | proxy, web, auth, admin, api, gateway | isolated |
| data | postgres, Azurite, auth, admin, api, worker, gateway, maintenance | isolated |
| parse | worker, parser | isolated |
| embed | api, worker, local embedder if used | isolated |
| models | api, worker, gateway: the only place the gateway takes model calls | isolated |
| signin | auth, admin | normal; the route to Entra External ID |
| fetch | api, fetcher | isolated |
| outbound | fetcher | normal; the sites that links point to |
| egress | gateway, api, worker | normal; chat models (gateway) and a hosted embedding API |

"Isolated" needs `internal: true` and `gateway_mode_ipv4: isolated`, with IPv6 off. With a local
embedder, api and worker are not on `egress`.

A model on the Docker host is reached as `http://host.docker.internal:<port>/v1`, and the admin must
grant that host and port to the user (section 8).

### Azure

- One Container Apps environment. The proxy has external ingress; every other app has internal
  ingress.
- Internal ingress only limits what comes in. Blocking the parser from calling out
  needs network rules that are **not yet confirmed** (section 20). Until they are, the cloud parser
  is less isolated than the local one.
- Each app gets only the secrets and storage access it needs. Only the gateway has the key that
  encrypts model keys.
- The gateway always refuses Azure's metadata and internal addresses.

## 6. Authentication

**Entra External ID is the source of truth for which accounts exist.** If someone has an enabled
account there, they may use yournotes; if not, they may not. yournotes keeps a local record only to
own that person's data.

- **Invite-only:** self-service sign-up is turned off (`isSignUpAllowed: false` on the user flow).
  The admin creates accounts in Entra. yournotes has no invitations of its own.
- **Flow:** standard OpenID Connect with PKCE. The auth service sends the browser to Entra with a
  random secret's hash (the code challenge), and presents the secret itself when it swaps the
  returned code for a token, so a code stolen from the redirect is useless. It checks the token that
  comes back (signature, issuer, audience, expiry, nonce) and sets our cookie. The first sign-in
  creates the local record. A disabled or deleted account is refused here and gets no session.
- **Account key:** Entra's object id, not the email.
- **Passwords:** entered and stored in Entra. A forgotten password is reset by the user with Entra's
  self-service reset, which emails a one-time code (turn on the Email OTP method). The dashboard
  has no password reset. Apart from the temporary one it sets for a new account, we never see them.
- **Session:** 256-bit random token, hashed at rest, in a
  `__Host-session; Secure; HttpOnly; SameSite=Lax; Path=/` cookie. Logout deletes it.
- **Disabling and deleting** are done from the admin dashboard, which changes Entra and takes effect
  here at once: the account loses its sessions and job leases. A deleted account's data is removed
  30 days later, matching Entra's restore period. Changes made directly in Azure are not detected.
- **Local:** the same Entra tenant setup, redirecting to `localhost`. Needs internet access.
- **Tests:** a fake provider stands in for Entra, both for sign-in and for account management. The
  application has no switch that skips sign-in, and only test setups point at the fake.
- **CSRF:** every write, including gateway routes, requires a matching `Origin`. No CORS.
- **HTTPS:** required for any non-localhost install.

## 7. Authorization

Identity always comes from a secret the database can check.

| Caller | Presents | Database derives |
|---|---|---|
| api, for a browser | session token | user |
| gateway, endpoint management | session token | user |
| gateway, chat | session token | user and their chosen endpoint: their own or the shared one |
| worker | lease token | user and notebook |
| gateway, job | lease token only | user and the one endpoint pinned to the job |

Three layers:

1. **Queries** filter by notebook.
2. **Composite foreign keys** include `user_id` and `notebook_id`, so mismatched rows cannot be
   saved. This matters because foreign-key checks bypass row-level security.
   Unique keys on those tables include `user_id` as well. Otherwise a duplicate-key error reveals
   that another user's row exists, for example that their notebook contains a particular file.
3. **Row-level security** derives the user from the token. A plain `app.user_id` setting is not
   used, because injected SQL could set it to anyone.

Every repository call opens a transaction and sets `app.session` or `app.lease` with
`set_config(..., true)`, so pooled connections retain nothing. Parameter logging stays off so
tokens do not reach Postgres logs. No service connects as a superuser or table owner, since both
bypass RLS.

The gateway has two listeners. The proxy routes only to endpoint management. Model calls use an
internal listener, and the proxy strips any client-supplied internal credential headers.

## 8. Chat models

There is a shared default model, provided by the operator, and users may add their own. The rest of this
section covers users' own models; the same setup and URL rules apply to the shared one.

### The shared model

- An admin gives its endpoint on the admin dashboard. The gateway holds its key like any other, and
  no user can read it.
- Each user picks the shared model or one of their own in Settings. New accounts use the shared one.
  Deleting a chosen model does not switch the user to another; they pick again.
- Each user has a 5-hour and a daily token limit on it. They are set far above normal use, so they
  only stop abuse: the UI shows no count, only a message if one is reached. Users' own models are not
  counted. A hosted service such as OpenRouter can be the shared model, but it bills one key for
  everyone, so these per-person limits are still ours to keep.
- The limits are checked and the use written down by database functions (`usage_free_at`,
  `reserve_usage`) under the person's own `user_lock`, so questions sent together cannot all pass.
  The gateway cannot take that lock itself. The use is corrected by `settle_usage` when the reply
  arrives, whether or not the person is still signed in.
- Whoever sets it receives the questions and passages of everyone using it.

### Setup

1. The browser sends name, base URL, model, context size, the two model settings (below) and key
   to `/api/endpoints`. The key goes straight from proxy to gateway and never passes through the API.
2. The gateway validates the session and URL, then makes one test call to the model with synthetic
   input containing no user material. Nothing else is probed: what a model can do is stated, not
   detected.
3. It encrypts the key with XChaCha20-Poly1305 and a random nonce. Associated data is
   `user_id | endpoint_id | base_url`, so a copied key or swapped URL will not decrypt.
4. Keys are write-only. Changing the URL requires entering the key again.
5. The UI states that material will be sent to this endpoint.

The master key is a secret given only to the gateway, versioned for rotation and backed
up separately from the database.

### Model settings

Models differ, so the person adding one states two things on the form. Every model is assumed to
take a JSON schema.

| Setting | Meaning |
|---|---|
| Reads images | The model is sent pictures of pages and images, at upload and with questions |
| Reasoning model | The model thinks before it answers: calls use `max_completion_tokens`, send no temperature, and get extra reply room (`reasoning_headroom_tokens`, never past the context size) |

A wrong setting shows up as the model refusing the request, which is reported plainly. The gateway
never guesses or retries in another form.

### Where a URL may point

| Destination | Rule |
|---|---|
| Public address over HTTPS | Allowed |
| Public address over HTTP | Rejected |
| Private, loopback or Docker host | Only with an admin grant for `(user, host, port)` |
| The installation's public addresses | Same as private |
| Compose subnets, cloud metadata | Always rejected |

The shared model has grants of its own by the same rule (`migrate grant shared <host> <port>`),
for a shared model on the operator's own network or the test provider. A hosted one at a public
https address needs none.

**Grants are per user, not global.** A local model often has no API key, so with a global allowlist
any invited user could register the same URL and use someone else's model.

On every request the gateway resolves the host, checks every address including IPv4-mapped IPv6,
connects to the checked IP, refuses redirects and ignores proxy environment variables. Responses
have size and time limits. Upstream error bodies are not logged, because they can echo keys.

### Calls

- The adapter supports one format: OpenAI-compatible chat completions, with a JSON schema on every
  call that has one. The answering code validates what comes back and retries once.
- A model that reads no images is never sent one: text pages still work (section 11).
- Each endpoint has a concurrency limit, both set in the limits file: for a person's own model
  (default 1) and for the shared one (default 4). This assumes one gateway replica.
- Chat goes ahead of jobs: a job does not queue while a question waits, and jobs never hold the last
  of several slots. On a person's own model with one slot, a waiting question ends the job's call,
  and the job tries again later.
- A call that was sent and not answered in time is told apart from one that never reached the model,
  since it may be paid for.
- A deleted endpoint makes its jobs fail visibly. An offline one makes them wait.

## 9. Data model

SQL fits because the data is relational and the constraints are part of the security model. File
bytes live in the file store; the database holds everything else and says which files exist.

### Shape

```
account
  +-- session
  +-- private_endpoint_grant          private addresses this user may use
  +-- endpoint                        a chat model; the shared one belongs to no account
  +-- notebook
        +-- source                    one uploaded file
        |     +-- segment             text of one unit: page, slide, section or lines
        |     +-- picture             a picture of one page, or the uploaded image
        |     +-- chunk               a searchable passage, with its vector
        |     +-- job                 processing of this file
        +-- quiz                      its material, questions and citations; has a job
        |     +-- attempt             the choice made for each question
        +-- note                      a title and its current version
        |     +-- note_version        the text as saved; has chunks and a job like a file
        +-- conversation
              +-- message             a question or an answer
                    +-- citation      a file and a location, used by one or more claims
```

`user_lock` has one row per account and serialises per-user limits.

### What a notebook contains

| Area | Holds | Written by |
|---|---|---|
| Sources | uploaded files and links to outside resources | the user |
| Workspace | notes | the user; the model after the MVP |
| Conversations | questions and answers | both |

The model will never write in the sources area. Saved answers are not part of this design.

Answers draw on sources and notes.

### Accounts and models

| Table | Holds |
|---|---|
| `account` | Entra object id, storage quota, blocked since, deleted since (both set by the admin dashboard), chosen model |
| `session` | token hash, account, expiry |
| `private_endpoint_grant` | account, host, port |
| `endpoint` | name, base URL, model, context size, the vision and reasoning settings, encrypted key, revision |

### Library

| Table | Holds |
|---|---|
| `notebook` | owner, name |
| `source` | title, label, type, size, hash, file store key, status, error, pages, last activity (while uploading) |
| `file_cleanup` | keys of stored files waiting to be deleted |
| `link` | notebook, URL; each saved copy of it is a `source` |
| `segment` | order in the file, location, how it was read (`text` or `flagged`), by which version, text |
| `chunk` | a file or a note version, position, location, text, kind (`text`, `transcription` or `description`), search index, vector, embedding model |
| `picture` | file, unit, location, media type, size, state (`pending`, `read`, `unread`); the bytes are in the file store under its id |
| `note`, `note_version` | title and current version; number, body, whether it is searchable, error |

A file never changes after upload; refreshing a link adds another. A file's status goes `uploading` -> `queued` -> `processing` ->
`ready` or `failed`. Only `ready` files are searched.

`segment` is what was read from each page; `chunk` is how that text is cut for search. They are
separate so that text which is expensive to read (a scan) is not read again to re-cut it.

A **location** is one of `{page}`, `{slide}`, `{heading, paragraph}` or `{lines}` (`contracts.md`).

Saving a note writes a new version and search uses only the current one. A citation names the version
it used. A version a saved answer cites is kept as long as the note; other replaced versions are
removed after 30 days.

### Conversations and answers

| Table | Holds |
|---|---|
| `conversation` | notebook, title (the first question until renamed) |
| `message` | number, role, outcome, body |
| `citation` | answer, number, file or note version, title, location, picture when one is cited |

- A notebook has any number of conversations.
- A question is message `2n` and its answer `2n+1`.
- An answer's claims, their steps and its notes (incomplete) are JSON in `body`.
- An answer lists each citation once; its claims refer to them by number, so claims can share one.
- A citation says where a claim came from. It holds no text from the file. It links to the file
  while that exists, and keeps the title and location afterwards.
- Saving a citation checks that the file is ready, or the note version searchable and current, is in
  the conversation's notebook and has that location. The title comes from the database.

### Jobs

| Table | Holds |
|---|---|
| `job` | file, note version or quiz, the model it was queued with, state, progress (parsed, chunks total, chunks embedded), failure and wait counts, next run time, lease, error |

Section 10 describes the queue.

| Table | Holds |
|---|---|
| `quiz` | notebook, title, how many questions were asked for, status, error |
| `quiz_material` | the files and notes it is made from |
| `quiz_question` | number, text, options, which is right |
| `quiz_citation` | as `citation`, for a question |
| `quiz_attempt`, `quiz_response` | a sitting, and the option chosen for each question |

Flashcards and study guides have no tables yet.

### Deletion

| Deleted | Goes with it | Stays |
|---|---|---|
| File | stored file, pages, chunks, pictures, job | past answers and quizzes; their citations lose the link |
| Link (by deleting any copy of it) | every copy, as for a file | past answers and quizzes; their citations lose the link |
| Note | every version, chunks, jobs | past answers and quizzes; their citations lose the link |
| Notebook | everything in it | nothing |
| Conversation | its questions, answers and citations | files |
| Model | its key | answers; a job using it fails |
| Account | everything it owns | nothing |

Deleting from two places is not one step. The record is removed and the file's key is added to
`file_cleanup` in one transaction; the stored file is deleted afterwards, and maintenance retries
until it is gone. Only the api and maintenance can reach stored files for deletion.

A picture's bytes are stored before its record is, so its key is added to `file_cleanup` first, not
to be removed for an hour, and taken off by the transaction that records it.

Claim text in a past answer may repeat facts from a deleted file. That is accepted.

### Who can reach what

- Who the caller is comes only from a session or lease token the database can check, and each
  service's login role decides which of the two counts.
- Every content row carries its owner and notebook. Composite foreign keys stop a row pointing into
  another user's or notebook's data, and row-level security limits reads and writes to your own.
- A lease reaches its own job's file or note version and nothing else.
- Each role has only the columns and operations its service needs. Saved messages and citations
  cannot be edited by any service.
- Locks are taken in one order (user_lock, notebook, job, source or note, note_version,
  conversation, chunk/segment, message, citation) to avoid deadlocks.

## 10. Job queue

Jobs are internal: the browser sees only a file's or note's status, progress and error, and stops
processing by deleting it. A job is a row in `job`; a queue message only says that one is waiting. A lost or repeated message
is harmless: the worker claims from the database, and maintenance sends messages again. State
changes go through database functions, each callable only by the role shown.

| Function | Role | Behavior |
|---|---|---|
| `start_upload`, `finish_upload` | api | Open an upload; finish it: hash, duplicate rule, quota, record the job |
| `create_note`, `save_note` | api | Write a note version and its job together |
| `start_link`, `start_refresh`, `finish_link` | api | Open the upload for a link's copy; finish it, keeping nothing if the content is unchanged |
| `delete_source`, `delete_note`, `delete_notebook` | api | Lock jobs before what they reach, then delete |
| `claim_job(quiz)` | worker | A new random lease token for one eligible job, or nothing; only quizzes, or only the rest, when asked |
| `renew_lease()` | worker | Extends by 2 minutes; called every 30 seconds |
| `release_job(why)` | worker | `waiting`, `failed` or `shutdown`, below |
| `release_until(at, seconds)` | worker | As `waiting`, and not due before the time a usage limit frees up, or a quiz's deadline if sooner |
| `ingest_start`, `ingest_publish`, `ingest_fail` | worker | File or note version and job states, together |
| `create_quiz`, `delete_quiz` | api | Write a quiz, its material and its job together; delete it |
| `quiz_state`, `quiz_asked`, `quiz_passages` | worker | Read the leased quiz: how far it has got, its saved questions, its material |
| `quiz_save`, `quiz_publish` | worker | Save a part's draft or questions and how far it has got; finish the quiz and its job |
| `sweep()` | maintenance | Removes uploads with no activity for a while (a setting, default an hour), accounts deleted long enough ago, expired sessions, old usage records, replaced note versions and link copies that no answer or quiz cites |
| `waiting_jobs()` | maintenance | Jobs whose queue message may have been lost |

**Claiming.** Eligible means queued and due, or running with an expired lease, for an enabled user
with fewer than 2 live jobs. Prefer users with the fewest running jobs, then the oldest due job.
Claims for one user are serialized by that user's `user_lock` row with `SKIP LOCKED`; no service
can take that lock, and nothing relies on an advisory lock, which any role could take.

**Retries.** A parser that crashes on a file, or runs out of time on it, fails that file at once with
no retry. A parser that is busy or unreachable only makes the job wait. Otherwise a failed attempt counts toward 5 failures, after which the job and its source fail
with "This file couldn't be processed. Try uploading it again." An expired lease (a stopped
worker) counts as a failure. An offline dependency waits with backoff (5 s doubling to 5 minutes)
and never fails the job; a model call that was sent and timed out, or whose reply broke off, is a
failed attempt. Shutdown requeues immediately and counts nothing.

**Crashes.** Every worker write holds the job row, so a worker that lost its lease cannot commit.
Jobs may repeat a model call, but not a saved result.

## 11. Ingestion

```
upload
  |  api: check type and size, stream to the file store,
  |       then finish: hash, duplicate rule, quota and job together,
  |       then put a message on the queue
  v
parse ----------------- worker -> parser
  |
  +-- has usable text ----------------------------------+
  |                                                     |
  +-- scan, photo, handwriting                          |
        |  worker -> gateway -> CHAT MODEL (outside     |
        |  Docker), if it supports vision               |
        v                                               v
      transcription --------------------------------> chunk
                                                        |  worker -> embedding API
                                                        v
                                                save and mark ready
```

- **Parser:** converts a file into text with locations; it is not an LLM. Written in Rust, using
  PDFium through `pdfium-render`.
  Each file gets a child process with time and memory limits, so a bad
  file cannot take down the service. A crash or timeout of the reader on a file fails the file. A parser that is busy, slow to answer or down is not the file's fault: the job waits and retries.
- **Word and PowerPoint:** read directly by the `office_oxide` crate inside the parser's sandbox,
  after checks on the archive's size and entry count. Nothing is converted to PDF. Text inside images
  and charts is not read (SmartArt text is), and reading order may differ from what a person sees.
  Hidden slides are read and counted, so slide numbers match the file.
- **Pictures:** an uploaded PNG or JPEG is one. A PDF page gets one when it has little readable text,
  an image over a set share of the page, or many drawn shapes; blank pages get none. The thresholds,
  the size drawn and the most per file are limits. Pictures are drawn by a second child process,
  after the text is read, with a time and size budget of its own: running out, or crashing, costs
  only pictures. One that was wanted and not drawn is recorded as unread, and the file says how many
  weren't read. Word and PowerPoint files have none yet: drawing
  their pages needs a renderer that passes the dependency checks, and there is no fallback that
  uses the pictures embedded in them.
- **Reading pictures:** after the file's text is searchable the worker publishes it, then asks the
  job's model for each picture's words and a description of the whole of it. The words become
  passages that can be quoted. The description is searched, never quoted and never shown to a model
  as text: what it finds is the picture itself. A transcription is not stored again when the page's own
  text already holds every line of it. A job reads a few pictures and goes to the back of the queue, so one large file does
  not keep others waiting.
- **When reading fails:** a picture is given up only if the model refuses that request, gives an
  unusable reply, or has run out of time on it several times. Until one picture of a file has been read, several
  refusals in a row are held as a fault of the model and not of the pictures, a
  limited number of times since each reply may be paid for, and several pictures
  given up for time end the reading of that file. Anything else (the key, the address,
  the model's name, credit, a limit, an outage) leaves it waiting, never fails the job, and is shown
  on the file. With a model that reads no images the pictures are left unread; a file with no text at
  all then fails, saying why. A picture left unread is not read later if the model changes: delete
  the file and add it again.
- **Large uploads (MVP):** the browser sends a file to the api in pieces, so that no one request
  has to finish within Azure's 240 seconds. The file never goes to the file store directly.
- **Links:** the api has the `fetcher` bring what a URL points to and stores it through the upload
  path, so size, quota, jobs and citations are those of a file. A copy is saved, answers cite that
  copy, and it changes only when the user asks for a refresh, which saves a new copy. A new copy that
  cannot be read replaces nothing. Once the new
  copy's text is ready it alone is searched; a copy a saved answer or quiz cites is kept, with its
  pictures. A web page is tokenized
  (`html5ever`, with no tree built and nothing run) in the parser's sandbox and cut at its headings,
  like Markdown. The images it shows are not read. A link to a supported file, an image included,
  is read as that file.
- **Chunks:** target 350 tokens, maximum 500, no overlap. Never cross a slide, and never split a
  table row or equation. Neighbors are fetched at answer time, from the file's own text only, not what was read from pictures. A chunk is embedded as its text alone, with the model's
  prefix.
- **Local embedder:** nomic-embed-text-v1.5, 146 MB as Q8 GGUF, on llama.cpp. Baked into
  the image because the container has no internet. Use its `search_document:` and `search_query:`
  prefixes. Changing the embedding model requires re-indexing; changing the chat model does not.
- **Flagged pages** keep and index whatever text they have, besides their picture.
- **Re-upload:** uploading a file again replaces a failed or cancelled copy of it. Any other
  duplicate in the same notebook is rejected.
- **Limits:** 100 MB and 1,000 pages per file, plus a decompressed-size limit and a per-user quota
  (2 GB by default, configurable by the admin).
- **Notes:** saving a note with changed text records a new version and its job; the worker cuts it
  at its headings and embeds it like a Markdown file. The parser is not involved.
- **Visibility:** search uses only `ready` sources and each note's current version, once it is
  searchable.

## 12. Answering

The api runs this fixed sequence while the user waits, streaming progress.

Answers should be quick. The whole sequence has a limit of 60 seconds, well under the 240 seconds after
which Azure closes a request, and each model call has its own shorter limit. Over the limit, the
user gets a retryable error and nothing is saved. The same limit applies locally.

```
question
  |
  |  1. find the ready files and notes (others are left out)
  |  2. keyword top 30 + vector top 30, fuse, keep 8
  |     (no relevance gate: the model may say the passages do not answer it)
  |  4. add neighboring passages within context budget
  |  5. draft claims with quotes, given the conversation [model]
  |  6. check every citation and quote in code
  |  7. verify each claim against its passage            [model]
  |  8. repair failures once, then drop them             [model]
  v
save, then show: answered | partial | not in your material
```

- **Outcomes:** these mean different things and are never merged.

  | Situation | The user sees | Saved |
  |---|---|---|
  | The material does not cover it | "Your material doesn't cover this." | yes |
  | The material covers part of it | "Your material only covers part of this." | yes |
  | Some claims failed checking | "Some of the answer couldn't be verified and was left out." | yes |
  | Every claim failed checking | "Couldn't produce an answer I could verify." | no, retryable |
  | No file or note is ready | An error saying so | no |

- **Pictures:** a passage from a pictured page brings the picture, to a model that reads images,
  within a count, size and context budget from the limits. The draft and the verifier are both shown
  it. A citation of what a picture shows has no quote, and is accepted only for a picture the model
  was shown; quotes are still checked against text word for word. Such a citation opens the picture,
  as does one of words read from it, labelled so. A model that reads no images gets text alone, and
  the answer names the pictures it was not shown.
- **Search:** exact pgvector cosine search within the notebook, so no approximate index yet.
  Keyword terms are OR-joined, because requiring every word of a question loses good matches.
  Combine with reciprocal rank fusion, `sum(1 / (60 + rank))`.
- **No relevance gate:** an earlier design refused before calling the model when the best cosine
  similarity was low and no keyword matched. It refused real questions the embedder could not link
  to the text (an abbreviation such as "YOE"), and the checks do not need it: the draft may say
  "none", and steps 6-7 are the strict checks. The cost is a model call for an off-topic question.
  Search refuses only when it finds no passage at all (no file or note is ready).
- **Draft schema:**

  ```json
  {"answerable": "full | partial | none",
   "claims": [{"id": "a1", "text": "...", "kind": "stated | derived",
               "steps": ["..."],
               "citations": [{"evidence": "E2", "quote": "..."}]}]}
  ```

- **Derived claims:** may combine or calculate from cited premises and values given in the
  question, such as applying a lecture formula to a new problem. Every premise needs its own
  citation, and the steps are shown. Arithmetic, algebra and logic are allowed; outside facts,
  formulas and constants are not. The UI labels the claim "Worked out from your material".
- **Quote check:** the alias was issued in this request, and the quote occurs in the passage after
  NFC and a short list of safe folds (ligatures, full-width forms, ellipsis), whitespace and
  line-break hyphens. No fuzzy match. Both ends must fall on boundaries from an allow-list, so a
  quote cannot drop a sign, negation, digit group or exponent (`¬P`, `2 500`, `N^2`). A quote under
  15 characters must be a whole line with real content: an equation or a word of 6 or more letters.
  Quotes exist only to check a draft: they are not saved or shown. A citation records the file and
  the location in it (page, slide or section), and two from the same place are one.
- **Verifier:** fresh context containing only claims, steps, cited passages and the question (for
  its given values, never as evidence). A derived claim passes only if every step follows. A missing verdict means
  unsupported. A truncated or unparseable reply is retried once; then an error, and nothing is
  saved.
- **History:** a follow-up is not rewritten. The draft call is given the earlier messages of the
  conversation (a number of them, cut to a length: both settings) so it can understand what the
  question refers to. The search is for the question as asked. History is never evidence: claims
  cite passages only, and the verifier never sees it.
- **Streaming:** progress only. Unverified draft text is never displayed.
- **Parameters:** low temperature and no presence or repetition penalty, which would harm exact
  quotes. Send the form the model's settings call for (section 8).

## 13. Study tools

Quizzes are built, with multiple choice questions only. Flashcards and study guides are not, and
their data model is not designed yet.

These are fixed sequences run by the worker, not model-driven tool loops.

| Job | Sequence |
|---|---|
| Quiz | Divide the count across the material, draft, check quotes, verify the answer and that only one option is correct, deduplicate, top up once, save |
| Flashcards | Same, for front and back |
| Study guide | Process every passage in scope into cited bullets, verify, order and merge by bullet id without new prose, report coverage, save |

Study items follow the same rules for derived content, including the label.

Return fewer items rather than invent them. A request such as "quiz me on lectures 3-5" may use one
model call to fill a validated `{kind, source_ids, count, focus}` form, which the UI shows before
code enqueues the job. The model has no tools.

### Quizzes

The student ticks ready files and notes (all are ticked to begin with) and says how many questions.

A quiz is made from the material's own words. What was read from pictures is left out: a description
is never quoted, and the checking call below is shown no pictures to hold a transcription against. So
a file that is only pictures, such as a scan, cannot yet be quizzed on.

1. The questions are divided between the files and notes: at least one for each while there are
   questions enough, the rest in proportion to their length. Each file or note's passages are cut into
   consecutive parts, one per model call, 5 questions at most to a call. With fewer questions than
   files and notes, neighbouring ones share a call, each with its share of the room. A part too long
   for the call is thinned evenly across its length, not cut off at the end. All the parts of a quiz
   together hold at most 60,000 tokens of passages.
2. Each call drafts questions with 4 options, the right one, and quoted citations.
3. Code drops a question with the wrong number of options, two options alike, or a quote that is not
   in the passage it names. The options of the rest are shuffled.
4. A second call answers each question from the same passages **without being told the key**, seeing
   the options in the order the student will. A question is kept only if it finds the marked option
   correct, no other, and shown by the cited passages.
5. A question sharing 0.8 of its words with one already kept is dropped.
6. Each part's draft is saved before it is checked, and its kept questions as soon as they are, with
   how far the job has got, so a job that waits or stops resumes there and buys no draft twice. If
   the material has changed meanwhile, the pass starts again. The database leaves out any citation whose file or note
   has gone meanwhile, and any question left with none.
7. If there are too few, steps 1 to 6 run once more for the rest.

A quiz with no question fails and says why; one with fewer than asked for says so. A job that fails
for good after some parts were saved finishes the quiz with those. An account has one quiz being made
at a time, and one not made 6 hours after it was asked for is finished with what it has. The worker
makes quizzes beside files and notes, not in line with them, so a long quiz holds up no upload.

Each attempt is kept, one choice per question, never changed. The right option and the sources are
sent to the browser only for a question the attempt has answered. A question stays when its file or
note is deleted or its note is edited, and is marked. A note version a question cites is kept like one
an answer cites. Deleting a quiz deletes its attempts.

A job reads only the material of its own quiz, through a database function; it cannot read or write
the quiz tables. If the shared model's limit runs out the job waits until the limit frees up. A model
call that was sent and timed out counts as a failed attempt, since it may have been paid for.

## 14. HTTP routes

| Route | Service | Phase |
|---|---|---|
| `GET /api/auth/{login,callback,me}`, `POST /api/auth/logout` | auth | First pass |
| `GET POST PATCH DELETE /api/admin/accounts[/{id}]` | admin | First pass |
| `GET POST PATCH DELETE /api/endpoints[/{id}]` | gateway | First pass |
| `GET POST PATCH DELETE /api/notebooks[/{id}]` | api | First pass |
| `GET POST /api/notebooks/{id}/sources` (upload returns 202) | api | First pass |
| `GET PATCH DELETE /api/sources/{id}`, `GET .../original` | api | First pass |
| `POST /api/notebooks/{id}/conversations` | api | First pass |
| `POST /api/conversations/{id}/messages` (SSE progress, then result) | api | First pass |
| `GET /api/sources/{id}/text` | api | Second pass |
| `POST /api/notebooks/{id}/links`, `POST /api/links/{id}/refresh` | api | Third pass |
| `GET POST /api/notebooks/{id}/notes` | api | Second pass |
| `GET PATCH DELETE /api/notes/{id}`, `GET .../versions/{version}` | api | Second pass |
| `GET POST /api/notebooks/{id}/quizzes` (returns 202) | api | Third pass |
| `GET DELETE /api/quizzes/{id}`, `POST .../attempts` | api | Third pass |
| `GET /api/attempts/{id}`, `POST .../answers` | api | Third pass |
| `GET /api/quizzes/{id}/export.md` | api | MVP |

Errors are `{code, message, retryable}`. An id belonging to another user returns 404, like an id
that does not exist.

## 15. Threats and limits

| Threat | Control |
|---|---|
| Reading another user's data | Token-derived RLS, composite foreign keys |
| Using another user's endpoint or local model | Owner lookup, pinned jobs, per-user private grants |
| Probing the internal network through a model URL | Gateway address checks, pinned IP, no redirects |
| Probing the internal network through a link | The same checks in the fetcher on every redirect hop, pinned IP, and a network that reaches no other service |
| Instructions inside a document or a picture | No tools, fixed steps, validated output, verifier |
| Data leaking through rendered output | No raw HTML or remote images, strict CSP (the build fails on inline scripts or styles), system fonts |
| Malicious upload | Isolated parser, child-process limits, `nosniff` on downloads |

Database roles cannot create objects, temporary tables or large objects. Postgres still lets a
role change its own defaults (`ALTER ROLE ... SET`); with nothing to create, every `SECURITY
DEFINER` function pinning its `search_path`, and the credential settings made per transaction,
that changes only that role's own sessions.

What this does not protect against:

- The operator can read the database and decrypt keys.
- A compromised gateway exposes endpoint keys.
- A compromised auth service can create a session for anyone.
- A compromised API can act as users who are active during the compromise.
- A compromised worker can read the notebooks of jobs it is able to claim.
- A verifier can be wrong, and a `ChatModel` implementation that lies defeats it. Citations are
  checked against their passage in code, and the database re-checks that the file is in scope;
  interpretations are not guaranteed.

## 16. Failures and operations

| Failure | Result |
|---|---|
| Chat endpoint offline | Chat shows a retryable error; browsing works; jobs back off up to 5 minutes |
| Worker down | Chat and browsing work; jobs wait |
| Queue message lost | Maintenance sends it again |
| File store down | Upload, download and file processing fail; chat still works |
| API down | Running jobs continue |
| Embedding API down | Questions fail with a retryable error; ingestion waits |
| Parser crashes | That file fails at once, with no retry |
| API restarts during an answer | Nothing is published; the user retries |

- Migrations run once before the services start.
- On Azure, set a budget alert.
- Back up the database and the file store together. Store the gateway master key separately.

### Logging

- Every service writes one JSON line per event to standard output. Locally, read it with
  `docker compose logs`. On Azure, Container Apps sends it to a Log Analytics workspace. No code
  depends on Azure.
- Every line has the time, level, service, event name and request id, and where relevant the account
  id, file id, duration and error code.
- The request id comes from the proxy if it sends one, and is made by the first service otherwise.
  It is passed to every service, including in queue messages.
- Events: each finished request, each call to a model or the embedding API, each job state change and
  every error.
- Never logged: document text, questions, answers, tokens or keys.
- Logs are kept 30 days.
- Admin actions are also recorded in an audit table in the database, kept until deleted.
- Alerts, dashboards and tracing are not included yet.

## 17. Testing

CI uses real Postgres and fake model endpoints. These are release blockers:

- Every table and route, as user A against user B's ids
- No, forged, expired and revoked tokens; disabled account; pooled-connection reuse
- Each database role against everything outside its grants
- A lease against another notebook or endpoint; stale-worker writes; racing claims
- Endpoint checks: private ranges, redirects, DNS rebinding, another user's grant
- Networks: the parser cannot reach the host, internet or chat model
- Sign-in: wrong issuer or audience, replayed nonce; an account disabled or deleted from the
  dashboard
- Host-model connectivity on Linux and Docker Desktop

The tests check that the app does its part: that search, the citation and quote checks, verification
and saving behave as described, with the test provider standing in for the model. They do not judge
how good a real model's answers are. A grounding evaluation is left until the app is further along,
and is not part of development.

### Checks on the code

Much of this code is written by a model, which writes code that compiles and tests that pass. So
CI also runs checks that need no judgement, and each fails the build (`.github/workflows/checks.yml`):

| Check | What it keeps true |
|---|---|
| `scripts/checks/limits.py` | No limit is in code: any number besides 0, 1 and 2 in the services or the web pages must come from `config/yournotes.toml` or be listed, with its reason, in `scripts/checks/allowed-numbers.txt`. The configuration, the `Limits` struct and the limits table in `contracts.md` agree |
| `scripts/checks/contracts.py` | Every browser-facing route, and every error code with its status and retry flag, is the same in the code and in `contracts.md` |
| `scripts/checks/migrations.py` | A migration that has shipped (`migrations/FROZEN`) is never edited |
| `tests/access.snap` | Each role's column grants, policies, function rights and row security, as text. A change to who can reach what shows in the diff and fails until the snapshot is updated on purpose |
| `cargo fmt`, `cargo clippy -D warnings` (in the test workflow) | Formatting. The lints in `Cargo.toml`: no `unwrap`, `expect`, `panic`, string slicing or printing in service code, and limits of 15 complexity, 20 lines and 5 arguments per function (`clippy.toml`). No `allow` or `expect` attribute outside tests (`scripts/checks/exceptions.py`). The web code is held to the same limits by ESLint |
| `cargo machete`, `knip` | Dependencies, files and exports that nothing uses |
| `jscpd` | Copied code, in Rust, TypeScript, Svelte and Python |
| `cargo deny`, `npm audit` | Advisories, licences, banned crates (a second TLS stack), where crates come from |
| `hadolint`, `trivy config`, `docker compose config`, `gitleaks` | Dockerfiles, container settings, Compose files, secrets in the history |
| `cargo llvm-cov --fail-under-lines 85 --fail-under-functions 90` | At least 85% of the Rust lines and 90% of the functions are run by the cargo tests (unit, database and service tests). Nothing is left out, the start-up code in `src/bin` included |
| `npm test` (in the test workflow) | At least 85% of the lines and 90% of the functions of `web/src` are run by the unit and component tests (Vitest) |
| `cargo mutants --in-diff` (pull requests, except those of the first pass, whose whole codebase was new, and of the second) | Each changed line of Rust is altered a little, and the unit tests of its crate must fail; for the queries in `store.rs`, the database and service tests. A test that passes either way proves nothing |

Mutation testing covers only the lines a pull request changes, so its cost follows the size of the
change. It runs the unit, database and service tests; the upload loop, which only the end-to-end
tests reach, is left out of it (`.cargo/mutants.toml`).

The service tests (`tests/services.rs`) run auth, admin, api and gateway and the worker in one
process, against a real Postgres, Azurite, the test provider and the real parser (a process of its
own, with the PDFium library from `scripts/fetch-pdfium`), and walk through what a person does: sign
in, add a model, add a PDF, ask, and try to reach someone else's data. The end-to-end
tests still run the real containers.

Unit tests cover each part on its own; the integration tests in `tests/` check that the parts work
together, and a unit test is never replaced by one of them. So that a part can be tested alone:

- A crate reaches the database only through a trait, implemented with the queries in its
  `store.rs`, and reaches another service only through a trait. Unit tests put fakes behind both.
- `store.rs` holds queries and the reading of their rows, and no decisions. The database tests check
  what the queries and the access rules do, which a fake cannot.

`tests/programs` runs every program in `src/bin` as a process, told everything through its
environment as Compose does, and stops it with SIGTERM. A process that is killed writes no coverage,
so these are the tests that count the start-up code.

### Frontend

The web code is checked by `svelte-check`, ESLint with the same size and complexity limits as Rust,
Prettier, `knip`, `jscpd`, a build that fails on anything the CSP forbids, unit and component tests
of `web/src` with a coverage floor (`web/tests`, Vitest), and browser tests (Playwright,
`tests/e2e/browser.py`) against the test stack.

The browser tests are split by screen (`tests/e2e/screens`), each test with cookies of its own, and
all of them run even when one fails. Any console error fails a test, apart from the browser's own
note of a request that a test failed on purpose.

- **Failures** the test stack does not produce are faked in Playwright: a failed upload, an answer
  stream that breaks off midway, a reply that arrives after the user has moved on.
- **Accessibility:** axe scans each screen, in the light and dark colours and at both sizes. No rule
  is turned off. The scanner's version is pinned by `tests/e2e/package-lock.json`.
- **Phone layout:** on every screen, no sideways scroll at 320px, and every link, button and field
  is at least 44px each way, links in running text included.
- **Browsers:** Chromium, Firefox and WebKit, one CI job each.

Screenshots are kept when a test fails; they are not compared.

The Rust floor has no exception either: the start-up code in `src/bin` counts towards it.

## 18. Build order

| Step | Deliverable | Done when |
|---|---|---|
| 1 | Compose, networks, migrations, roles | Network and role tests pass |
| 2 | Auth and isolation | Cross-user suite passes |
| 3 | Gateway | Two users use separate fake endpoints and cannot cross |
| 4 | Queue, worker, text-PDF ingestion | Killing the worker mid-file resumes correctly |
| 5 | Retrieval | Search finds the right passage in the tests |
| 6 | Verified Q&A and basic UI | **First pass:** a question is answered with checked citations |
| 7 | Vision, other file types, notes, links, study tools, export | **MVP** |
| 7a | Azure deployment | The same images pass the same tests on Azure |
| 8 | Spaced repetition, OIDC, packaged releases, multilingual, possibly subscriptions | Later |

Audio is out of scope.

## 19. Possible later: paid subscriptions

Not in the MVP and not yet designed. The idea is a Stripe-billed subscription that includes model
access through an API.

It would be a separate service run by the yournotes operator, because provider and Stripe secrets
cannot ship in a self-hosted install. To an installation it would be one more OpenAI-compatible
endpoint, so **the MVP needs no changes to allow for it.** Pricing, usage limits, provider resale
terms and privacy are to be worked out then.

## 20. Open questions

Decided for the cloud:

- **Shared chat model.** A paid provider that does not train on what it is sent.
- **Embedding provider.** Azure OpenAI. The local model stays for local use.
- **First request after idle.** Scale to zero, measure, then decide whether to keep any app running.

Still open:

- **Container registry.** Which one.
- **Chat models.** Which paid provider, who configures the shared model, the values of its limits,
  and what happens when a model is too weak or unavailable.

To verify on Azure:

- pgvector on the free database size (B1MS), and enough connections for all services.
- Blocking outbound traffic from the parser.
- In a test tenant: that a temporary password must be changed at first sign-in, that disabling
  and deleting work on customer accounts, and that self-service password reset works for
  admin-created accounts while sign-up is off. Google sign-in for admin-created accounts is unconfirmed; start with email.
- The gateway's two listeners, and passing the client's address through Azure's ingress.

For the MVP:

- **Figures.** Whether the thresholds for a pictured page suit real course material, and how the UI
  shows a file that is searchable while its pictures are still being read.

## References

- [Docker gateway modes](https://docs.docker.com/engine/network/port-publishing/)
- [Docker host access](https://docs.docker.com/desktop/features/networking/networking-how-tos/)
- [Postgres row security](https://www.postgresql.org/docs/17/ddl-rowsecurity.html)
- [pgvector](https://github.com/pgvector/pgvector)
- [nomic-embed-text-v1.5 GGUF](https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF)
