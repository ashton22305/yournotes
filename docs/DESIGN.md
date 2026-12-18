# yournotes design

**Status: draft 2, 18 Dec 2026. Design only.** The SQL in section 9 was run once on Postgres 17 with
draft grants and queue functions that are not part of this document. Docker networking, the
services and grounding quality are untested.

yournotes is a study assistant that answers only from a user's own class material. It generates
grounded answers, quizzes, flashcards and study guides, with citations to the original.

## 1. Decisions

| Topic | Decision |
|---|---|
| Deployment | Self-hosted with Docker Compose, multi-user, invite-only |
| Chat model | **Outside Docker.** Each user brings an OpenAI-compatible endpoint |
| Backend | Rust and Axum: separate `auth`, `api`, `worker` and `gateway` processes |
| Frontend | Astro, with Svelte islands |
| Database | Postgres 17 with pgvector, including original files and the job queue |
| Repositories | A shared Rust crate, not processes |
| Parser | Separate container with no credentials and no network route out |
| Embeddings | Small model shipped inside Docker |
| Language | English only for now |
| Derived answers | Allowed, labelled, with every premise cited |
| Storage | 2 GB per user by default, configurable by the admin |
| Forgotten password | An admin command issues a one-time reset link |
| Subscriptions | Possible later, not in the MVP (section 19) |
| Reranker | None, unless evaluation shows retrieval needs one |
| Control flow | Code decides the steps. The model fills in schema-constrained results |

## 2. Invariants

1. Every displayed claim cites passages in the user's notebook and selected scope. A derived claim
   is labelled and cites every premise.
2. Code enforces grounding. Prompts are never the only control.
3. A user's endpoint is used only for that user. There is no fallback endpoint.
4. No service accepts a user id as proof of identity.
5. "Not in your material" is a normal result. A failure is never reported as one. That includes an
   answer whose claims all fail checking.
6. Uploaded files and model output are untrusted.
7. Material leaves the installation only for the owner's browser or configured endpoint.

## 3. Architecture

### What runs where

```
                              Browser
                                 |
                                 | HTTPS
                                 |
+=== DOCKER COMPOSE =============|=====================================+
|                                v                                     |
|                        +---------------+                             |
|                        | reverse proxy |                             |
|                        +-------+-------+                             |
|                                |                                     |
|        +---------------+-------+-------+---------------+             |
|        | /             | /api/auth     | /api          | /api/       |
|        v               v               v               | endpoints   |
|  +-----------+   +-----------+   +-----------+         |             |
|  |    web    |   |   auth    |   |    api    |         |             |
|  |   Astro   |   |   Axum    |   |   Axum    |         |             |
|  +-----------+   +-----+-----+   +--+--+--+--+         |             |
|                        |            |  |  |            |             |
|                        |            |  |  | chat       |             |
|                        |            |  |  +---------+  |             |
|                        |            |  |            |  |             |
|                        |  +---------+  | embed      |  |             |
|                        |  |            v            |  |             |
|                        |  |      +-----------+      |  |             |
|                        |  |      | embedder  |      |  |             |
|                        |  |      +-----------+      |  |             |
|                        |  |            ^            |  |             |
|                        |  |            | embed      |  |             |
|                        v  v            |            v  v             |
|  +-----------+   +-----------+   +-----+-----+   +-----------+       |
|  |  parser   |   | Postgres  |<--+  worker   +-->|  gateway  |       |
|  |           |   | + queue   |   |           |   |           |       |
|  +-----------+   +-----------+   +-----+-----+   +-----+-----+       |
|        ^                               |               |             |
|        +-------------------------------+               |             |
|                      parse                             |             |
+========================================================|=============+
                                                         |
                                  OpenAI-compatible HTTP |
                                                         |
  OUTSIDE DOCKER                                         |
                      +----------------------------------+
                      |                                  |
                      v                                  v
        +---------------------------+      +---------------------------+
        | CHAT MODEL                |  or  | CHAT MODEL                |
        | on the Docker host or LAN |      | remote provider           |
        | llama.cpp, Ollama, vLLM   |      | user's own URL and key    |
        +---------------------------+      +---------------------------+
```

The gateway also reads encrypted endpoint keys from Postgres; that line is omitted for legibility.

yournotes never downloads, starts or manages a chat model. The embedder is a model too, but it is
small, runs on CPU and is part of the installation.

### The API and the worker are separate processes

They are separate binaries, containers and database roles, and they never call each other.

```
browser      api              Postgres            worker        gateway     chat model
   |          |                   |                  |             |      (outside Docker)
   | upload   |                   |                  |             |             |
   |--------->| save file + job   |                  |             |             |
   |          |------------------>|                  |             |             |
   | 202      |                   |   claim job      |             |             |
   |<---------|                   |<-----------------|             |             |
   |          |                   |   lease token    |             |             |
   |          |                   |----------------->|             |             |
   |          |                   |                  | lease token |             |
   |          |                   |                  |------------>| owner's     |
   |          |                   |                  |             | endpoint    |
   |          |                   |                  |             |------------>|
   |          |                   |  save + finish   |             |             |
   |          |                   |<-----------------|             |             |
   | progress | read job state    |                  |             |             |
   |<---------|<------------------|                  |             |             |
```

| Work | Runs in | Why |
|---|---|---|
| Login, CRUD, upload, download | auth or api | Fast |
| Chat answer | api | The user is waiting |
| Ingestion, embedding files, vision | worker | Minutes long, must survive restarts |
| Quiz, flashcards, study guide | worker | Many model calls |

Either can restart or scale without the other. With the worker down, chat and browsing still work
and jobs wait.

## 4. Services

| Service | Responsibility | Owns or accesses | Must not access |
|---|---|---|---|
| proxy | TLS, routing, body limits | nothing | database |
| web | Serves the Astro build | nothing | database, cookies (stripped by proxy) |
| auth | Invites, login, sessions | accounts, invites, sessions | content, endpoint keys |
| api | HTTP, authorization, chat, enqueue | current user's content | keys, session creation, job claims |
| worker | Runs jobs | content in the leased job's notebook | keys, job creation |
| gateway | Endpoint CRUD, all chat-model traffic | endpoint keys | content tables |
| parser | File bytes to located text and page images | nothing | database, secrets, internet, host |
| embedder | Text to vectors | nothing | database, secrets, internet, host |
| postgres | Data, files, queue | everything | internet, host |

Notebooks, quizzes and citations are modules, not services: they share transactions.

### Repository layout

```
crates/
  domain/       types and rules; no I/O
  db/           repositories (sqlx), token-scoped transactions
  grounding/    quote checks, citation rules, verifier
  retrieval/    hybrid search and fusion
  clients/      gateway, parser and embedder clients
bins/
  auth/  api/  worker/  gateway/  admin/
services/
  parser/       small Python service
web/            Astro + Svelte
migrations/
deploy/         compose.yaml, proxy config
evals/          runner and format; no course material in git
```

Only `db` contains content SQL. Only `grounding` can construct `Verified<T>`, and saving an answer
or study item requires one.

## 5. Docker boundary and networks

| Network | Members | Type |
|---|---|---|
| edge | proxy | normal; publishes the HTTPS port |
| front | proxy, web, auth, api, gateway | isolated |
| data | postgres, auth, api, worker, gateway | isolated |
| parse | worker, parser | isolated |
| embed | api, worker, embedder | isolated |
| egress | gateway | normal; the route to chat models |

"Isolated" needs both settings. With `internal: true` alone, containers can still reach host
services listening on the bridge address or `0.0.0.0`, which could include the chat model.

```yaml
networks:
  parse:
    internal: true
    driver_opts:
      com.docker.network.bridge.gateway_mode_ipv4: isolated
```

IPv6 stays disabled on these networks, or gets the equivalent option.

Reaching a model on the Docker host:

```yaml
services:
  gateway:
    networks: [front, data, egress]
    extra_hosts: ["host.docker.internal:host-gateway"]
```

- The user enters `http://host.docker.internal:<port>/v1`. `localhost` would mean the gateway
  container, so the form rejects it with that explanation.
- The admin must first grant that host and port **to that user** (section 8).
- On Linux, expect that a model bound only to `127.0.0.1` is unreachable. Bind it to the bridge
  address, set an API key and firewall the port. To be tested on Linux and Docker Desktop.

## 6. Authentication

- **Bootstrap:** the `admin` CLI creates the first invite. Invites are random, hashed at rest,
  single-use and expire after 7 days.
- **Passwords:** Argon2id. Login is rate-limited by account and IP, with one generic error.
  OIDC may come later.
- **Session:** 256-bit random token, hashed at rest, in a
  `__Host-session; Secure; HttpOnly; SameSite=Lax; Path=/` cookie. No JWTs. Expires after 30 days.
- **Revocation:** logout deletes the session. A password change deletes all of them. Disabling an
  account immediately invalidates its job leases and deletes its sessions, so re-enabling it
  requires a new login.
- **Forgotten password:** the `admin` CLI issues a reset link for one account. The token is random,
  hashed at rest, single-use and carried in the URL fragment. Using it deletes all of that
  account's sessions.
- **CSRF:** every write, including gateway routes, requires a matching `Origin`. No CORS.
- **HTTPS:** required for any non-localhost install, through a domain certificate or the proxy's
  internal CA.

## 7. Authorization

Identity always comes from a secret the database can check.

| Caller | Presents | Database derives |
|---|---|---|
| api, for a browser | session token | user |
| gateway, endpoint management | session token | user |
| gateway, chat | session token + endpoint id | user; RLS hides endpoints they don't own |
| worker | lease token | user and notebook |
| gateway, job | lease token only | user and the one endpoint pinned to the job |

Three layers:

1. **Queries** filter by notebook and scope.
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

## 8. User-provided endpoints

### Setup

1. The browser sends name, base URL, model, context size and key to `/api/endpoints`. The key goes
   straight from proxy to gateway and never passes through the API.
2. The gateway validates the session and URL, then probes chat, JSON schema and vision with
   synthetic input containing no user material.
3. It encrypts the key with XChaCha20-Poly1305 and a random nonce. Associated data is
   `user_id | endpoint_id | base_url`, so a copied key or swapped URL will not decrypt.
4. Keys are write-only. Changing the URL requires entering the key again.
5. The UI states that material will be sent to this endpoint.

The master key is a Docker secret mounted only into the gateway, versioned for rotation and backed
up separately from the database.

### Where a URL may point

| Destination | Rule |
|---|---|
| Public address over HTTPS | Allowed |
| Public address over HTTP | Rejected |
| Private, loopback or Docker host | Only with an admin grant for `(user, host, port)` |
| The installation's public addresses | Same as private |
| Compose subnets, cloud metadata | Always rejected |

**Grants are per user, not global.** A local model often has no API key, so with a global allowlist
any invited user could register the same URL and use someone else's model.

On every request the gateway resolves the host, checks every address including IPv4-mapped IPv6,
connects to the checked IP, refuses redirects and ignores proxy environment variables. Responses
have size and time limits. Upstream error bodies are not logged, because they can echo keys.

### Calls

- The adapter supports one format: OpenAI-compatible chat completions.
- Without JSON schema support, request JSON, validate it in code and retry once.
- Without vision, pages that need it are flagged and text pages still work.
- Each endpoint has a concurrency limit, default 1, with chat ahead of jobs. This assumes one
  gateway replica.
- A deleted endpoint makes its jobs fail visibly. An offline one makes them wait.

## 9. Data model

SQL fits because the data is relational and the constraints are part of the security model. JSONB
holds document-shaped bodies. Files are stored as 1 MB rows so they can be streamed, giving one
backup and transactional deletion.

### Tables

```sql
-- Bootstrap, as superuser:
--   CREATE EXTENSION vector;
--   roles: app_owner (NOLOGIN BYPASSRLS), auth, api, worker, gateway
-- Everything below runs as app_owner.
ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;

CREATE TABLE account (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  login text NOT NULL UNIQUE,
  password_hash text NOT NULL,
  disabled boolean NOT NULL DEFAULT false
);

CREATE TABLE invite (
  token_hash bytea PRIMARY KEY,
  expires_at timestamptz NOT NULL,
  used_at timestamptz
);

CREATE TABLE session (
  token_hash bytea PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  expires_at timestamptz NOT NULL
);

CREATE TABLE private_endpoint_grant (   -- written only by the admin CLI
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  host text NOT NULL,
  port integer NOT NULL,
  PRIMARY KEY (user_id, host, port)
);

CREATE TABLE endpoint (
  id uuid PRIMARY KEY,                  -- gateway generates it before encrypting
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  name text NOT NULL,
  base_url text NOT NULL,
  model text NOT NULL,
  context_tokens integer NOT NULL,
  capabilities jsonb NOT NULL DEFAULT '{}',
  key_ciphertext bytea,                 -- NULL for endpoints without a key
  key_version integer,
  UNIQUE (id, user_id)
);

CREATE TABLE notebook (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  name text NOT NULL,
  UNIQUE (id, user_id)
);

CREATE TABLE source (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  title text NOT NULL,
  label text,                           -- e.g. "Lecture 4"
  media_type text NOT NULL,
  sha256 bytea NOT NULL,
  status text NOT NULL DEFAULT 'queued'
    CHECK (status IN ('queued','processing','ready','failed')),
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  UNIQUE (user_id, notebook_id, sha256),
  UNIQUE (id, notebook_id, user_id)
);

CREATE TABLE source_blob (
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid NOT NULL,
  seq integer NOT NULL,
  data bytea NOT NULL CHECK (octet_length(data) <= 1048576),
  PRIMARY KEY (user_id, notebook_id, source_id, seq),
  FOREIGN KEY (source_id, notebook_id, user_id)
    REFERENCES source (id, notebook_id, user_id) ON DELETE CASCADE
);

CREATE TABLE segment (                  -- a page, slide or DOCX section
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid NOT NULL,
  seq integer NOT NULL,
  locator jsonb NOT NULL,               -- {"page":3}, {"slide":12}, {"heading":"...","paragraph":8}
  method text NOT NULL CHECK (method IN ('text','vision','unreadable')),
  producer text NOT NULL,               -- parser or model, with version
  body text,
  PRIMARY KEY (user_id, notebook_id, source_id, seq),
  FOREIGN KEY (source_id, notebook_id, user_id)
    REFERENCES source (id, notebook_id, user_id) ON DELETE CASCADE
);

CREATE TABLE chunk (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid NOT NULL,
  seq integer NOT NULL,
  locator jsonb NOT NULL,
  heading_path text NOT NULL DEFAULT '',
  body text NOT NULL,
  search tsvector GENERATED ALWAYS AS
    (to_tsvector('english'::regconfig, heading_path || ' ' || body)) STORED,
  embedding vector(768),
  embedding_model text,
  FOREIGN KEY (source_id, notebook_id, user_id)
    REFERENCES source (id, notebook_id, user_id) ON DELETE CASCADE,
  UNIQUE (user_id, notebook_id, source_id, seq),
  UNIQUE (id, notebook_id, user_id)
);
CREATE INDEX chunk_scope ON chunk (user_id, notebook_id, source_id);

CREATE TABLE conversation (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_ids uuid[] NOT NULL,
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, user_id)
);

CREATE TABLE message (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  conversation_id uuid NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  role text NOT NULL CHECK (role IN ('user','assistant')),
  outcome text CHECK (outcome IN ('answered','partial','not_in_material','error')),
  body jsonb NOT NULL,
  FOREIGN KEY (conversation_id, notebook_id, user_id)
    REFERENCES conversation (id, notebook_id, user_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, user_id)
);

CREATE TABLE study_item (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  kind text NOT NULL CHECK (kind IN ('quiz','deck','guide')),
  source_ids uuid[] NOT NULL,
  body jsonb NOT NULL,
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, user_id)
);

CREATE TABLE attempt (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  study_item_id uuid NOT NULL,
  responses jsonb NOT NULL,
  score real,
  FOREIGN KEY (study_item_id, notebook_id, user_id)
    REFERENCES study_item (id, notebook_id, user_id) ON DELETE CASCADE
);

CREATE TABLE citation (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  message_id uuid,
  study_item_id uuid,
  part text NOT NULL,                   -- claim, question or card id within body
  chunk_id uuid,                        -- NULL once the source is deleted
  source_title text NOT NULL,
  locator jsonb NOT NULL,
  quote text NOT NULL,
  CHECK (num_nonnulls(message_id, study_item_id) = 1),
  FOREIGN KEY (message_id, notebook_id, user_id)
    REFERENCES message (id, notebook_id, user_id) ON DELETE CASCADE,
  FOREIGN KEY (study_item_id, notebook_id, user_id)
    REFERENCES study_item (id, notebook_id, user_id) ON DELETE CASCADE,
  FOREIGN KEY (chunk_id, notebook_id, user_id)
    REFERENCES chunk (id, notebook_id, user_id) ON DELETE SET NULL (chunk_id)
);

CREATE TABLE job (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  endpoint_id uuid,                     -- not needed for text-only ingestion
  kind text NOT NULL CHECK (kind IN ('ingest','quiz','deck','guide')),
  payload jsonb NOT NULL,
  checkpoint jsonb NOT NULL DEFAULT '{}',
  state text NOT NULL DEFAULT 'queued'
    CHECK (state IN ('queued','running','done','failed','cancelled')),
  attempts integer NOT NULL DEFAULT 0,
  run_after timestamptz NOT NULL DEFAULT now(),
  created_at timestamptz NOT NULL DEFAULT now(),
  lease_hash bytea UNIQUE,
  lease_until timestamptz,
  error text,
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  FOREIGN KEY (endpoint_id, user_id)
    REFERENCES endpoint (id, user_id) ON DELETE SET NULL (endpoint_id)
);
```

### Isolation

```sql
CREATE FUNCTION current_lease() RETURNS job
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT j.* FROM public.job j JOIN public.account a ON a.id = j.user_id
  WHERE j.lease_hash = sha256(convert_to(nullif(current_setting('app.lease', true), ''), 'UTF8'))
    AND j.state = 'running' AND j.lease_until > now() AND NOT a.disabled
$$;

CREATE FUNCTION current_user_id() RETURNS uuid
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT CASE
    WHEN coalesce(current_setting('app.lease', true), '') <> ''
      THEN (SELECT user_id FROM public.current_lease())
    ELSE (
      SELECT s.user_id FROM public.session s JOIN public.account a ON a.id = s.user_id
      WHERE s.token_hash =
              sha256(convert_to(nullif(current_setting('app.session', true), ''), 'UTF8'))
        AND s.expires_at > now() AND NOT a.disabled)
  END
$$;

GRANT EXECUTE ON FUNCTION current_lease(), current_user_id() TO api, worker, gateway;

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['private_endpoint_grant','endpoint','notebook','source','source_blob',
    'segment','chunk','conversation','message','study_item','attempt','citation','job']
  LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY own ON %I USING (user_id = (SELECT current_user_id()))', t);
  END LOOP;

  -- A lease reaches one notebook, not all of that user's notebooks.
  FOREACH t IN ARRAY ARRAY['source','source_blob','segment','chunk','conversation','message',
    'study_item','attempt','citation']
  LOOP
    EXECUTE format($p$CREATE POLICY lease_notebook ON %I AS RESTRICTIVE
      USING (coalesce(current_setting('app.lease', true), '') = ''
             OR notebook_id = (SELECT notebook_id FROM current_lease()))$p$, t);
  END LOOP;
END $$;

CREATE POLICY lease_notebook ON notebook AS RESTRICTIVE
  USING (coalesce(current_setting('app.lease', true), '') = ''
         OR id = (SELECT notebook_id FROM current_lease()));

CREATE POLICY lease_endpoint ON endpoint AS RESTRICTIVE
  USING (coalesce(current_setting('app.lease', true), '') = ''
         OR id = (SELECT endpoint_id FROM current_lease()));
```

### Grants

| Table | auth | api | worker | gateway |
|---|---|---|---|---|
| account | select, insert, update password | - | - | - |
| invite | select, update `used_at` | - | - | - |
| session | select, insert, delete | - | - | - |
| private_endpoint_grant | - | - | - | select |
| endpoint | - | select, excluding key columns | - | all |
| notebook | - | all | select | - |
| source | - | all | select, update status | - |
| source_blob | - | select, insert | select | - |
| segment, chunk | - | select | all | - |
| conversation, message, attempt | - | all | - | - |
| study_item, citation | - | all | select, insert | - |
| job | - | select except lease; insert only user, notebook, endpoint, kind, payload | through functions only | - |

## 10. Job queue

A job is a row in `job`. The worker has no direct table access to it and uses these
`SECURITY DEFINER` functions, whose execute grants are limited to the role shown.

| Function | Role | Behavior |
|---|---|---|
| `claim_job()` | worker | Returns a new random lease token for one eligible job |
| `current_lease()` | worker | Returns the leased job, including payload and checkpoint |
| `assert_lease()` | worker | Locks the job row; errors if the lease is not live |
| `renew_lease()` | worker | Extends by 2 minutes; called every 30 seconds |
| `save_checkpoint(jsonb)` | worker | Records progress |
| `release_job(delay, error)` | worker | Requeues with backoff |
| `finish_job(state, error)` | worker | Marks done or failed and clears the lease |
| `cancel_job(id)` | api | Only for the current user's job |

**Claiming.** Eligible means queued and due, or running with an expired lease, for an enabled user
with fewer than 2 live jobs. Prefer users with the fewest running jobs, then the oldest job. Select
with `FOR UPDATE SKIP LOCKED`. A short transaction-level advisory lock makes the per-user count safe
with several workers.

**Crashes.** Every result write calls `assert_lease()` in the same transaction and saves the
checkpoint with it, so a worker that lost its lease cannot commit. Jobs may repeat a model call, but
not a saved result. Five crashes fail the job. An offline endpoint does not count toward that.

## 11. Ingestion

```
upload
  |  api: check type and size, hash, save file + job in one transaction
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
                                                        |  worker -> embedder
                                                        v
                                                save and mark ready
```

- **Parser:** converts a file into text with locations; it is not an LLM. Start with pypdfium2,
  python-docx and python-pptx. Each file gets a child process with time and memory limits, so a bad
  file cannot take down the service.
- **Locations:** PDFs cite pages and PPTX cites slides. DOCX has no stable pages, so it cites
  heading and paragraph.
- **Vision triggers:** under 50 characters, over 5% unreadable characters, or an image covering
  over half the page. These are starting values. Transcriptions are labelled in the UI.
- **Chunks:** target 350 tokens, maximum 500, no overlap. Never cross a slide, and never split a
  table row or equation. Neighbors are fetched at answer time.
- **Embedder:** nomic-embed-text-v1.5, 146 MB as Q8 GGUF, 768 dimensions, on llama.cpp. Baked into
  the image because the container has no internet. Use its `search_document:` and `search_query:`
  prefixes. Changing the embedding model requires re-indexing; changing the chat model does not.
- **Until vision exists:** a flagged page keeps and indexes whatever text it has, and the UI shows
  that the page may be incomplete. A file with no text at all fails.
- **Re-upload:** uploading a file again replaces a failed or cancelled copy of it. Any other
  duplicate in the same notebook is rejected.
- **Limits:** 100 MB and 1,000 pages per file, plus a decompressed-size limit and a per-user quota
  (2 GB by default, configurable by the admin).
- **Visibility:** search uses only `ready` sources.

## 12. Answering

The API runs this fixed sequence.

```
question + selected sources
  |
  |  1. resolve scope
  |  2. if a follow-up, rewrite it as standalone         [model]
  |  3. keyword top 30 + vector top 30, fuse, keep 8
  |  4. relevance gate ------------------------------->  not in your material
  |  5. add neighboring passages within context budget
  |  6. draft claims with quotes                         [model]
  |  7. check every citation and quote in code
  |  8. verify each claim against its passage            [model]
  |  9. repair failures once, then drop them             [model]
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
  | Some selected files aren't ready | The answer from the ready files, naming those skipped | yes |
  | No selected file is ready | An error saying so | no |

- **Search:** exact pgvector cosine search within the notebook, so no approximate index yet.
  Keyword terms are OR-joined, because requiring every word of a question loses good matches.
  Combine with reciprocal rank fusion, `sum(1 / (60 + rank))`.
- **Gate:** refuse only when best cosine similarity is low *and* there is no keyword match. It is
  deliberately loose. Fused rank is not a relevance score. Steps 6-8 are the strict checks.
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
- **Quote check:** the alias was issued in this request, and the quote has at least 15 characters
  or is a whole line, and occurs in the passage after normalizing Unicode, whitespace and line-break
  hyphens. No fuzzy match.
- **Verifier:** fresh context containing only claims, steps, cited passages and the question (for
  its given values, never as evidence). A derived claim passes only if every step follows. A missing verdict means
  unsupported. If the call fails, show an error and publish nothing.
- **History:** resolves references only. It is never evidence.
- **Streaming:** progress only. Unverified draft text is never displayed.
- **Parameters:** low temperature and no presence or repetition penalty, which would harm exact
  quotes. Send only parameters the endpoint accepts.

## 13. Study tools

These are fixed sequences run by the worker, not model-driven tool loops.

| Job | Sequence |
|---|---|
| Quiz | Divide the count across sections, draft, check quotes, verify answer and that only one option is correct, deduplicate, top up once, save |
| Flashcards | Same, for front and back |
| Study guide | Process every passage in scope into cited bullets, verify, order and merge by bullet id without new prose, report coverage, save |

Study items follow the same rules for derived content, including the label.

Return fewer items rather than invent them. A request such as "quiz me on lectures 3-5" may use one
model call to fill a validated `{kind, source_ids, count, focus}` form, which the UI shows before
code enqueues the job. The model has no tools.

## 14. HTTP routes

| Route | Service | Phase |
|---|---|---|
| `POST /api/auth/{accept-invite,login,logout,password}` | auth | First pass |
| `GET POST PATCH DELETE /api/endpoints[/{id}]`, `POST .../test` | gateway | First pass |
| `GET POST PATCH DELETE /api/notebooks[/{id}]` | api | First pass |
| `GET POST /api/notebooks/{id}/sources` (upload returns 202) | api | First pass |
| `GET PATCH DELETE /api/sources/{id}`, `GET .../original` | api | First pass |
| `POST /api/notebooks/{id}/conversations` | api | First pass |
| `POST /api/conversations/{id}/messages` (SSE progress, then result) | api | First pass |
| `GET /api/jobs/{id}`, `GET .../events`, `POST .../cancel` | api | First pass |
| `POST /api/notebooks/{id}/study-items` (returns 202) | api | MVP |
| `POST /api/study-items/{id}/attempts` | api | MVP |
| `GET /api/study-items/{id}/export.md` | api | MVP |

Errors are `{code, message, retryable}`. An id belonging to another user returns 404, like an id
that does not exist.

## 15. Threats and limits

| Threat | Control |
|---|---|
| Reading another user's data | Token-derived RLS, composite foreign keys |
| Using another user's endpoint or local model | Owner lookup, pinned jobs, per-user private grants |
| Probing the internal network through a URL | Gateway address checks, pinned IP, no redirects |
| Instructions inside a document | No tools, fixed steps, validated output, verifier |
| Data leaking through rendered output | No raw HTML or remote images, strict CSP, self-hosted fonts |
| Malicious upload | Isolated parser, child-process limits, `nosniff` on downloads |

What this does not protect against:

- The operator can read the database and decrypt keys.
- A compromised gateway exposes endpoint keys.
- A compromised auth service can create a session for anyone.
- A compromised API can act as users who are active during the compromise.
- A compromised worker can read the notebooks of jobs it is able to claim.
- A verifier can be wrong. Citations are guaranteed real, interpretations are not.

## 16. Failures and operations

| Failure | Result |
|---|---|
| Chat endpoint offline | Chat shows a retryable error; browsing works; jobs back off up to 5 minutes |
| Worker down | Chat and browsing work; jobs wait |
| API down | Running jobs continue |
| Embedder down | Chat uses keyword search and says so; ingestion waits |
| Parser crashes | That file is retried once, then fails |
| API restarts during an answer | Nothing is published; the user retries |

- A one-shot migration container runs before the services start.
- Logs contain ids, stages, timings and token counts, never content, tokens or keys.
- Back up with `pg_dump`. Store the gateway master key separately.

## 17. Testing

CI uses real Postgres and fake model endpoints. These are release blockers:

- Every table and route, as user A against user B's ids
- No, forged, expired and revoked tokens; disabled account; pooled-connection reuse
- Each database role against everything outside its grants
- A lease against another notebook or endpoint; stale-worker writes; racing claims
- Endpoint checks: private ranges, redirects, DNS rebinding, another user's grant
- Networks: parser and embedder cannot reach the host, internet or chat model
- Host-model connectivity on Linux and Docker Desktop

Grounding evaluation uses 60 questions: 35 answerable, 10 partial, 15 absent but plausible. Tune on
40 and report on the untouched 20.

| Measure | First-pass target |
|---|---|
| Correct passage in top 8 | >= 90% |
| Absent questions refused | >= 90% |
| Answerable questions wrongly refused | <= 10% |
| Displayed claims supported, judged by hand | >= 95% |
| Quotes present in cited passage | 100% |

If the retrieval target is missed, improve chunking and keyword ranking, then consider a reranker.

## 18. Build order

| Step | Deliverable | Done when |
|---|---|---|
| 1 | Compose, networks, migrations, roles | Network and role tests pass |
| 2 | Auth and isolation | Cross-user suite passes |
| 3 | Gateway | Two users use separate fake endpoints and cannot cross |
| 4 | Queue, worker, text-PDF ingestion | Killing the worker mid-file resumes correctly |
| 5 | Retrieval and evaluation runner | Recall target met |
| 6 | Verified Q&A and basic UI | **First pass:** grounding targets met |
| 7 | Vision, Office files, study tools, export | **MVP** |
| 8 | Spaced repetition, OIDC, packaged releases, multilingual, possibly subscriptions | Later |

Audio is out of scope.

## 19. Possible later: paid subscriptions

Not in the MVP and not yet designed. The idea is a Stripe-billed subscription that includes model
access through an API, for users who don't bring their own model.

It would be a separate service run by the yournotes operator, because provider and Stripe secrets
cannot ship in a self-hosted install. To an installation it would be one more OpenAI-compatible
endpoint, so **the MVP needs no changes to allow for it.** Pricing, usage limits, provider resale
terms and privacy are to be worked out then.

## 20. Open questions

1. **Diagrams.** Should pages that have text and a diagram also go through vision? Decide at MVP.

## References

- [Docker gateway modes](https://docs.docker.com/engine/network/port-publishing/)
- [Docker host access](https://docs.docker.com/desktop/features/networking/networking-how-tos/)
- [Postgres row security](https://www.postgresql.org/docs/17/ddl-rowsecurity.html)
- [pgvector](https://github.com/pgvector/pgvector)
- [nomic-embed-text-v1.5 GGUF](https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF)
