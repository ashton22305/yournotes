-- Run by the `migrate` program as a superuser. Services log in as the roles below, which own
-- nothing and are bound by row-level security.
CREATE EXTENSION IF NOT EXISTS vector;

DO $$
DECLARE r text;
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'app_owner') THEN
    CREATE ROLE app_owner NOLOGIN BYPASSRLS;
  END IF;
  FOREACH r IN ARRAY ARRAY['auth', 'admin', 'api', 'worker', 'gateway'] LOOP
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = r) THEN
      EXECUTE format('CREATE ROLE %I LOGIN', r);
    END IF;
  END LOOP;
  EXECUTE format('REVOKE TEMPORARY ON DATABASE %I FROM PUBLIC', current_database());
END $$;

REVOKE CREATE ON SCHEMA public FROM PUBLIC;
GRANT USAGE, CREATE ON SCHEMA public TO app_owner;
SET ROLE app_owner;
ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;

-- Limits the database enforces. `migrate` copies them from the configuration file.
CREATE TABLE settings (
  one boolean PRIMARY KEY DEFAULT true CHECK (one),
  default_quota_bytes bigint NOT NULL,
  max_file_bytes bigint NOT NULL,
  uploads_per_user integer NOT NULL,
  jobs_per_user integer NOT NULL,
  lease_seconds integer NOT NULL,
  max_job_failures integer NOT NULL,
  admin_recent_seconds integer NOT NULL,
  backoff_base_seconds integer NOT NULL,
  backoff_max_seconds integer NOT NULL,
  claim_candidates integer NOT NULL,
  upload_abandon_seconds integer NOT NULL,
  deletion_days integer NOT NULL,
  usage_keep_days integer NOT NULL,
  note_version_keep_days integer NOT NULL,
  heading_chars integer NOT NULL
);
-- Placeholders: `migrate` replaces every value from the configuration file.
INSERT INTO settings VALUES (true, 2147483648, 104857600, 2, 2, 120, 5, 3600, 5, 300, 32, 3600, 30, 2, 30, 200);

-- ---- accounts and models

CREATE TABLE account (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  entra_oid text NOT NULL UNIQUE,
  email text NOT NULL,
  quota_bytes bigint CHECK (quota_bytes >= 0),   -- NULL: the default
  blocked_at timestamptz,
  deleted_at timestamptz,
  -- 'own' with no chosen endpoint means the chosen model was deleted: the user picks again.
  model_choice text NOT NULL DEFAULT 'shared' CHECK (model_choice IN ('shared', 'own')),
  chosen_endpoint uuid,
  created_at timestamptz NOT NULL DEFAULT now()
);

-- Locked to serialize per-user limits. No service role can touch it.
CREATE TABLE user_lock (account_id uuid PRIMARY KEY REFERENCES account ON DELETE CASCADE);

CREATE TABLE session (
  token_hash bytea PRIMARY KEY,
  account_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  is_admin boolean NOT NULL,
  signed_in_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL
);
CREATE INDEX session_account ON session (account_id);

CREATE TABLE private_grant (             -- written only by the operator's command
  account_id uuid REFERENCES account ON DELETE CASCADE,   -- NULL: for the shared model
  host text NOT NULL CHECK (host = lower(host) AND host <> ''),
  port integer NOT NULL CHECK (port BETWEEN 1 AND 65535),
  UNIQUE NULLS NOT DISTINCT (account_id, host, port)
);

CREATE TABLE endpoint (
  id uuid PRIMARY KEY,                   -- chosen by the gateway, which encrypts the key to it
  account_id uuid REFERENCES account ON DELETE CASCADE,   -- NULL: the shared model
  name text NOT NULL CHECK (name <> ''),
  base_url text NOT NULL,
  model text NOT NULL CHECK (model <> ''),
  context_tokens integer NOT NULL CHECK (context_tokens > 0),
  -- Set by the person adding the model, not detected.
  vision boolean NOT NULL,
  reasoning boolean NOT NULL,
  key_cipher bytea,
  key_version integer,
  revision integer NOT NULL DEFAULT 1,
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK ((key_cipher IS NULL) = (key_version IS NULL))
);
CREATE UNIQUE INDEX endpoint_one_shared ON endpoint ((true)) WHERE account_id IS NULL;
CREATE INDEX endpoint_account ON endpoint (account_id);
ALTER TABLE account ADD FOREIGN KEY (chosen_endpoint) REFERENCES endpoint ON DELETE SET NULL;

CREATE TABLE shared_usage (              -- tokens spent on the shared model
  account_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  used_at timestamptz NOT NULL DEFAULT now(),
  tokens integer NOT NULL CHECK (tokens >= 0)
);
CREATE INDEX shared_usage_recent ON shared_usage (account_id, used_at);

CREATE TABLE audit (                     -- no foreign keys: records outlive accounts
  at timestamptz NOT NULL DEFAULT now(),
  admin_id uuid NOT NULL,
  action text NOT NULL,
  target_id uuid NOT NULL
);

-- ---- content. Every row carries its owner and notebook, and composite foreign keys stop a row
-- pointing into someone else's data (foreign-key checks bypass row-level security).

CREATE TABLE notebook (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  name text NOT NULL CHECK (name <> ''),
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (id, account_id)
);
CREATE INDEX notebook_account ON notebook (account_id, created_at);

-- A page or file on the web. Each saved copy of it is a `source`, so a citation opens the copy it used.
CREATE TABLE link (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  url text NOT NULL CHECK (url <> ''),
  created_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (notebook_id, account_id) REFERENCES notebook (id, account_id) ON DELETE CASCADE,
  UNIQUE (notebook_id, url),
  UNIQUE (id, notebook_id, account_id)
);

CREATE TABLE source (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),   -- also the file store key
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  title text NOT NULL CHECK (title <> ''),
  label text CHECK (label <> ''),
  media_type text NOT NULL,
  size_bytes bigint NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
  sha256 bytea,
  status text NOT NULL DEFAULT 'uploading'
    CHECK (status IN ('uploading', 'queued', 'processing', 'ready', 'failed')),
  error text,
  -- What the student should know of a file that is otherwise usable: pictures not read, and why.
  notice text,
  pages integer NOT NULL DEFAULT 0,
  created_at timestamptz NOT NULL DEFAULT now(),
  -- Last sign of life of an upload, so only an idle one is swept.
  touched_at timestamptz NOT NULL DEFAULT now(),
  link_id uuid,                          -- set for a saved copy of a link
  FOREIGN KEY (link_id, notebook_id, account_id)
    REFERENCES link (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (notebook_id, account_id) REFERENCES notebook (id, account_id) ON DELETE CASCADE,
  CHECK ((status = 'uploading') = (sha256 IS NULL)),
  CHECK ((status = 'failed') = (error IS NOT NULL)),
  UNIQUE (id, notebook_id, account_id)
);
CREATE UNIQUE INDEX source_live_file ON source (account_id, notebook_id, sha256)
  WHERE status IN ('queued', 'processing', 'ready') AND link_id IS NULL;
CREATE INDEX source_link ON source (link_id) WHERE link_id IS NOT NULL;
CREATE INDEX source_notebook ON source (account_id, notebook_id, created_at);

-- Stored files whose records are gone. Filled by trigger, so every kind of delete is covered.
CREATE TABLE file_cleanup (
  source_id uuid PRIMARY KEY,
  queued_at timestamptz NOT NULL DEFAULT now()
);

-- A location has exactly one of the shapes in docs/contracts.md.
CREATE FUNCTION is_count(n jsonb) RETURNS boolean LANGUAGE sql IMMUTABLE AS
  $$ SELECT coalesce(jsonb_typeof(n) = 'number' AND n::text ~ '^[1-9][0-9]{0,8}$', false) $$;

CREATE FUNCTION is_location(l jsonb) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$
  SELECT CASE
    WHEN jsonb_typeof(l) <> 'object' THEN false
    WHEN l ? 'page' THEN l - 'page' = '{}' AND is_count(l -> 'page')
    WHEN l ? 'slide' THEN l - 'slide' = '{}' AND is_count(l -> 'slide')
    WHEN l ? 'heading' THEN l - 'heading' - 'paragraph' = '{}'
      AND jsonb_typeof(l -> 'heading') IN ('string', 'null') AND is_count(l -> 'paragraph')
    WHEN jsonb_typeof(l -> 'lines') = 'array' THEN l - 'lines' = '{}'
      AND jsonb_array_length(l -> 'lines') = 2 AND is_count(l -> 'lines' -> 0)
      AND is_count(l -> 'lines' -> 1) AND (l -> 'lines' -> 0) <= (l -> 'lines' -> 1)
    ELSE false
  END
$$;

-- Notes are versioned: saving writes a version, and a citation names the one it used.
CREATE TABLE note (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  title text NOT NULL CHECK (title <> ''),
  current_version uuid,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (notebook_id, account_id) REFERENCES notebook (id, account_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, account_id)
);
CREATE INDEX note_notebook ON note (account_id, notebook_id, created_at);

CREATE TABLE note_version (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  note_id uuid NOT NULL,
  number integer NOT NULL CHECK (number > 0),
  body text NOT NULL,
  -- Cut and embedded, so it can be searched.
  ready boolean NOT NULL DEFAULT false,
  error text,
  created_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (note_id, notebook_id, account_id)
    REFERENCES note (id, notebook_id, account_id) ON DELETE CASCADE,
  UNIQUE (note_id, number),
  UNIQUE (id, notebook_id, account_id)
);
ALTER TABLE note ADD FOREIGN KEY (current_version) REFERENCES note_version DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE segment (                   -- what was read from each unit of a file
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid NOT NULL,
  unit integer NOT NULL CHECK (unit > 0),          -- its order within the file
  location jsonb NOT NULL CHECK (is_location(location)),
  method text NOT NULL CHECK (method IN ('text', 'flagged')),
  producer text NOT NULL,
  body text NOT NULL,
  PRIMARY KEY (account_id, notebook_id, source_id, unit),
  FOREIGN KEY (source_id, notebook_id, account_id)
    REFERENCES source (id, notebook_id, account_id) ON DELETE CASCADE
);

-- The picture of a page, or an uploaded image, kept in the file store under its id.
CREATE TABLE picture (
  id uuid PRIMARY KEY,
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid NOT NULL,
  unit integer NOT NULL CHECK (unit > 0),
  location jsonb NOT NULL CHECK (is_location(location)),
  -- Both NULL for a picture that was wanted but never drawn: it has no stored bytes.
  media_type text CHECK (media_type IN ('image/png', 'image/jpeg')),
  size_bytes bigint CHECK (size_bytes > 0),
  -- Calls to read it that ran out of time.
  timeouts integer NOT NULL DEFAULT 0,
  -- Times it was refused or answered unusably while none of its file's pictures had been read.
  refusals integer NOT NULL DEFAULT 0,
  -- 'unread': no model that reads images has read it, so search knows nothing of it.
  state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'read', 'unread')),
  CHECK ((media_type IS NULL) = (size_bytes IS NULL)),
  CHECK (media_type IS NOT NULL OR state = 'unread'),
  UNIQUE (source_id, unit),
  UNIQUE (id, notebook_id, account_id),
  FOREIGN KEY (source_id, notebook_id, account_id)
    REFERENCES source (id, notebook_id, account_id) ON DELETE CASCADE
);

CREATE TABLE chunk (                     -- how that text is cut for search
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid,                        -- a passage is from a file or from a note version
  note_version_id uuid,
  seq integer NOT NULL,
  location jsonb NOT NULL CHECK (is_location(location)),
  body text NOT NULL CHECK (body <> ''),
  -- 'transcription' is text read from a picture and quoted like any text; a 'description' of a
  -- picture is only searched.
  kind text NOT NULL DEFAULT 'text' CHECK (kind IN ('text', 'transcription', 'description')),
  search tsvector GENERATED ALWAYS AS (to_tsvector('english'::regconfig, body)) STORED,
  embedding vector,                      -- any size; only same-model vectors are compared
  embedding_model text,
  FOREIGN KEY (source_id, notebook_id, account_id)
    REFERENCES source (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (note_version_id, notebook_id, account_id)
    REFERENCES note_version (id, notebook_id, account_id) ON DELETE CASCADE,
  CHECK (num_nonnulls(source_id, note_version_id) = 1),
  CHECK ((embedding IS NULL) = (embedding_model IS NULL)),
  UNIQUE (account_id, notebook_id, source_id, seq),
  UNIQUE (note_version_id, seq)
);

CREATE TABLE conversation (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  title text CHECK (title <> ''),
  next_seq integer NOT NULL DEFAULT 0,
  created_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (notebook_id, account_id) REFERENCES notebook (id, account_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, account_id)
);
CREATE INDEX conversation_notebook ON conversation (account_id, notebook_id, created_at);

CREATE TABLE message (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  conversation_id uuid NOT NULL,
  seq integer NOT NULL,                  -- question 2n, its answer 2n+1
  role text NOT NULL CHECK (role IN ('user', 'assistant')),
  outcome text CHECK (outcome IN ('answered', 'partial', 'not_in_material')),
  body jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  FOREIGN KEY (conversation_id, notebook_id, account_id)
    REFERENCES conversation (id, notebook_id, account_id) ON DELETE CASCADE,
  CHECK ((role = 'assistant') = (outcome IS NOT NULL)),
  CHECK ((seq % 2 = 0) = (role = 'user')),
  UNIQUE (conversation_id, seq),
  UNIQUE (id, notebook_id, account_id)
);

CREATE TABLE citation (
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  message_id uuid NOT NULL,
  number integer NOT NULL CHECK (number > 0),
  source_id uuid,                        -- NULL once the file is deleted
  note_version_id uuid,                  -- NULL once the note is deleted
  source_title text NOT NULL,
  location jsonb NOT NULL CHECK (is_location(location)),
  picture_id uuid,                       -- set when the citation is of, or read from, a picture
  CHECK (num_nonnulls(source_id, note_version_id) <= 1),
  CHECK (picture_id IS NULL OR note_version_id IS NULL),
  FOREIGN KEY (picture_id, notebook_id, account_id)
    REFERENCES picture (id, notebook_id, account_id) ON DELETE SET NULL (picture_id),
  PRIMARY KEY (message_id, number),
  FOREIGN KEY (message_id, notebook_id, account_id)
    REFERENCES message (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (source_id, notebook_id, account_id)
    REFERENCES source (id, notebook_id, account_id) ON DELETE SET NULL (source_id),
  FOREIGN KEY (note_version_id, notebook_id, account_id)
    REFERENCES note_version (id, notebook_id, account_id) ON DELETE SET NULL (note_version_id)
);
CREATE INDEX citation_source ON citation (source_id) WHERE source_id IS NOT NULL;
CREATE INDEX citation_note ON citation (note_version_id) WHERE note_version_id IS NOT NULL;

-- ---- quizzes. Made by the worker from the files and notes the student ticked.

CREATE TABLE quiz (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  title text NOT NULL CHECK (title <> ''),
  requested integer NOT NULL CHECK (requested > 0),
  status text NOT NULL DEFAULT 'processing' CHECK (status IN ('processing', 'ready', 'failed')),
  error text,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  FOREIGN KEY (notebook_id, account_id) REFERENCES notebook (id, account_id) ON DELETE CASCADE,
  CHECK ((status = 'failed') = (error IS NOT NULL)),
  UNIQUE (id, notebook_id, account_id)
);
CREATE INDEX quiz_notebook ON quiz (account_id, notebook_id, created_at);
CREATE UNIQUE INDEX quiz_one_processing ON quiz (account_id) WHERE status = 'processing';

CREATE TABLE quiz_material (             -- what a quiz is to be made from
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  quiz_id uuid NOT NULL,
  source_id uuid,
  note_id uuid,
  FOREIGN KEY (quiz_id, notebook_id, account_id)
    REFERENCES quiz (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (source_id, notebook_id, account_id)
    REFERENCES source (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (note_id, notebook_id, account_id)
    REFERENCES note (id, notebook_id, account_id) ON DELETE CASCADE,
  CHECK (num_nonnulls(source_id, note_id) = 1),
  UNIQUE NULLS NOT DISTINCT (quiz_id, source_id, note_id)
);
CREATE INDEX quiz_material_source ON quiz_material (source_id) WHERE source_id IS NOT NULL;
CREATE INDEX quiz_material_note ON quiz_material (note_id) WHERE note_id IS NOT NULL;

CREATE TABLE quiz_question (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  quiz_id uuid NOT NULL,
  number integer NOT NULL CHECK (number > 0),
  body text NOT NULL CHECK (body <> ''),
  options text[] NOT NULL CHECK (cardinality(options) > 1),
  correct integer NOT NULL,              -- counted from 0: the answer key
  FOREIGN KEY (quiz_id, notebook_id, account_id)
    REFERENCES quiz (id, notebook_id, account_id) ON DELETE CASCADE,
  CHECK (correct >= 0 AND correct < cardinality(options)),
  UNIQUE (quiz_id, number),
  UNIQUE (id, quiz_id),
  UNIQUE (id, notebook_id, account_id)
);

CREATE TABLE quiz_citation (             -- as `citation`: it outlives what it names
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  question_id uuid NOT NULL,
  number integer NOT NULL CHECK (number > 0),
  source_id uuid,
  note_version_id uuid,
  source_title text NOT NULL,
  location jsonb NOT NULL CHECK (is_location(location)),
  CHECK (num_nonnulls(source_id, note_version_id) <= 1),
  PRIMARY KEY (question_id, number),
  FOREIGN KEY (question_id, notebook_id, account_id)
    REFERENCES quiz_question (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (source_id, notebook_id, account_id)
    REFERENCES source (id, notebook_id, account_id) ON DELETE SET NULL (source_id),
  FOREIGN KEY (note_version_id, notebook_id, account_id)
    REFERENCES note_version (id, notebook_id, account_id) ON DELETE SET NULL (note_version_id)
);
CREATE INDEX quiz_citation_source ON quiz_citation (source_id) WHERE source_id IS NOT NULL;
CREATE INDEX quiz_citation_note ON quiz_citation (note_version_id) WHERE note_version_id IS NOT NULL;

CREATE TABLE quiz_attempt (              -- one sitting; every one is kept
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  quiz_id uuid NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  FOREIGN KEY (quiz_id, notebook_id, account_id)
    REFERENCES quiz (id, notebook_id, account_id) ON DELETE CASCADE,
  UNIQUE (id, quiz_id, notebook_id, account_id)
);
CREATE INDEX quiz_attempt_quiz ON quiz_attempt (quiz_id, created_at);

CREATE TABLE quiz_response (             -- the choice made for one question, once
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  quiz_id uuid NOT NULL,
  attempt_id uuid NOT NULL,
  question_id uuid NOT NULL,
  choice integer NOT NULL CHECK (choice >= 0),
  PRIMARY KEY (attempt_id, question_id),
  FOREIGN KEY (attempt_id, quiz_id, notebook_id, account_id)
    REFERENCES quiz_attempt (id, quiz_id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (question_id, quiz_id) REFERENCES quiz_question (id, quiz_id) ON DELETE CASCADE
);

CREATE TABLE job (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid,                        -- a job reads a file or a note version, or makes a quiz
  note_version_id uuid,
  quiz_id uuid,
  endpoint_id uuid REFERENCES endpoint ON DELETE SET NULL,   -- the model the job was queued with
  state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'done', 'failed')),
  failures integer NOT NULL DEFAULT 0,
  waits integer NOT NULL DEFAULT 0,
  run_after timestamptz NOT NULL DEFAULT now(),
  lease_hash bytea UNIQUE,
  lease_until timestamptz,
  request_id text NOT NULL DEFAULT '',
  -- Progress, which the browser sees through the file.
  parsed boolean NOT NULL DEFAULT false,
  chunks_total integer NOT NULL DEFAULT 0,
  chunks_embedded integer NOT NULL DEFAULT 0,
  -- How far a quiz job has got, so that one that stops resumes. It holds a draft with its key, so
  -- the api role is not granted it.
  quiz_progress jsonb,
  error text,
  FOREIGN KEY (source_id, notebook_id, account_id)
    REFERENCES source (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (note_version_id, notebook_id, account_id)
    REFERENCES note_version (id, notebook_id, account_id) ON DELETE CASCADE,
  FOREIGN KEY (quiz_id, notebook_id, account_id)
    REFERENCES quiz (id, notebook_id, account_id) ON DELETE CASCADE,
  CHECK (num_nonnulls(source_id, note_version_id, quiz_id) = 1),
  CHECK ((state = 'running') = (lease_hash IS NOT NULL AND lease_until IS NOT NULL))
);
CREATE INDEX job_note ON job (note_version_id) WHERE note_version_id IS NOT NULL;
CREATE INDEX job_source ON job (source_id);
CREATE INDEX job_quiz ON job (quiz_id) WHERE quiz_id IS NOT NULL;
CREATE INDEX job_open ON job (run_after) WHERE state IN ('queued', 'running');

RESET ROLE;
