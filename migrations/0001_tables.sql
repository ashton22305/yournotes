SET ROLE app_owner;

ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;

-- Lock order. A transaction that locks rows of more than one of these takes them in this order:
--   user_lock, notebook, job, source, conversation, chunk / segment / source_blob, message, citation
-- and endpoint before job. Anything that locks a job or a source first holds its notebook (KEY
-- SHARE): assert_lease does so for every worker write, because Postgres re-checks foreign keys
-- (locking the notebook) when a row already changed in the transaction is updated again.
-- The functions in 0004 follow it; docs/contracts.md explains it, and
-- crates/pg/tests/races.rs shows that racing deletes, uploads, claims and saves never deadlock.

CREATE TABLE account (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  login text NOT NULL UNIQUE CHECK (login ~ '^[a-z0-9][a-z0-9._-]{2,63}$'),
  password_hash text NOT NULL,
  disabled boolean NOT NULL DEFAULT false,
  quota_bytes bigint NOT NULL DEFAULT 2147483648 CHECK (quota_bytes >= 0),
  created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE invite (                   -- written only by the admin CLI, consumed by auth
  token_hash bytea PRIMARY KEY,
  expires_at timestamptz NOT NULL,
  used_at timestamptz
);

CREATE TABLE password_reset (           -- written only by the admin CLI, consumed by auth
  token_hash bytea PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  expires_at timestamptz NOT NULL,
  used_at timestamptz
);
CREATE INDEX password_reset_user ON password_reset (user_id);

CREATE TABLE session (
  token_hash bytea PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  expires_at timestamptz NOT NULL
);
CREATE INDEX session_owner ON session (user_id);

CREATE TABLE private_endpoint_grant (   -- written only by the admin CLI
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  host text NOT NULL CHECK (host = lower(host) AND host <> ''),
  port integer NOT NULL CHECK (port BETWEEN 1 AND 65535),
  PRIMARY KEY (user_id, host, port)
);

CREATE TABLE endpoint (
  id uuid PRIMARY KEY,                  -- the gateway generates it before encrypting
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  name text NOT NULL,
  base_url text NOT NULL,
  model text NOT NULL,
  context_tokens integer NOT NULL CHECK (context_tokens BETWEEN 4096 AND 2000000),
  capabilities jsonb NOT NULL DEFAULT '{}',
  key_ciphertext bytea,                 -- NULL for endpoints without a key
  key_version integer,
  revision integer NOT NULL DEFAULT 1,  -- incremented by trigger on every update
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK ((key_ciphertext IS NULL) = (key_version IS NULL)),
  UNIQUE (id, user_id)
);
CREATE INDEX endpoint_user ON endpoint (user_id, created_at);

CREATE TABLE notebook (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL REFERENCES account ON DELETE CASCADE,
  name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (id, user_id)
);
CREATE INDEX notebook_user ON notebook (user_id, created_at);

-- `uploading` rows are not files yet: nothing lists, searches or ingests them.
CREATE TABLE source (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 200),
  label text CHECK (char_length(label) BETWEEN 1 AND 100),
  media_type text NOT NULL,
  size_bytes bigint NOT NULL DEFAULT 0 CHECK (size_bytes BETWEEN 0 AND 104857600),
  sha256 bytea,
  status text NOT NULL DEFAULT 'uploading'
    CHECK (status IN ('uploading','queued','processing','ready','failed')),
  error text,                           -- in a student's words; only when failed
  pages integer NOT NULL DEFAULT 0,
  flagged_pages integer NOT NULL DEFAULT 0,
  created_at timestamptz NOT NULL DEFAULT now(),
  touched_at timestamptz NOT NULL DEFAULT now(),   -- last upload activity
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  CHECK ((status = 'uploading') = (sha256 IS NULL)),
  CHECK ((status = 'failed') = (error IS NOT NULL)),
  UNIQUE (id, notebook_id, user_id)
);
-- A failed copy may sit beside its replacement for the length of one transaction only.
CREATE UNIQUE INDEX source_live_file ON source (user_id, notebook_id, sha256)
  WHERE status IN ('queued','processing','ready');
CREATE INDEX source_notebook ON source (user_id, notebook_id, created_at);
CREATE INDEX source_uploading ON source (touched_at) WHERE status = 'uploading';

CREATE TABLE source_blob (
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid NOT NULL,
  seq integer NOT NULL CHECK (seq >= 0),
  data bytea NOT NULL CHECK (octet_length(data) BETWEEN 1 AND 1048576),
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
  method text NOT NULL CHECK (method IN ('text','flagged')),
  producer text NOT NULL,               -- parser or model, with version
  body text NOT NULL DEFAULT '',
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
  body text NOT NULL CHECK (body <> ''),
  search tsvector GENERATED ALWAYS AS
    (to_tsvector('english'::regconfig, heading_path || ' ' || body)) STORED,
  embedding vector(768),
  embedding_model text,
  FOREIGN KEY (source_id, notebook_id, user_id)
    REFERENCES source (id, notebook_id, user_id) ON DELETE CASCADE,
  CHECK ((embedding IS NULL) = (embedding_model IS NULL)),
  UNIQUE (user_id, notebook_id, source_id, seq),
  UNIQUE (id, notebook_id, user_id)
);

CREATE TABLE conversation (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_ids uuid[] CHECK (cardinality(source_ids) > 0),   -- NULL: every ready source
  title text,
  next_seq integer NOT NULL DEFAULT 0,
  created_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, user_id)
);
CREATE INDEX conversation_notebook ON conversation (user_id, notebook_id, created_at);

CREATE TABLE message (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  conversation_id uuid NOT NULL,
  seq integer NOT NULL,                 -- question 2n, its answer 2n+1
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  role text NOT NULL CHECK (role IN ('user','assistant')),
  outcome text CHECK (outcome IN ('answered','partial','not_in_material')),
  body jsonb NOT NULL,
  FOREIGN KEY (conversation_id, notebook_id, user_id)
    REFERENCES conversation (id, notebook_id, user_id) ON DELETE CASCADE,
  CHECK ((role = 'assistant') = (outcome IS NOT NULL)),
  CHECK (seq >= 0 AND (seq % 2 = 0) = (role = 'user')),
  UNIQUE (conversation_id, seq),
  UNIQUE (id, notebook_id, user_id)
);

CREATE TABLE study_item (               -- written from step 7
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  kind text NOT NULL CHECK (kind IN ('quiz','deck','guide')),
  source_ids uuid[] NOT NULL,
  body jsonb NOT NULL,
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, user_id)
);
CREATE INDEX study_item_notebook ON study_item (user_id, notebook_id);

CREATE TABLE attempt (                  -- written from step 7
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  study_item_id uuid NOT NULL,
  responses jsonb NOT NULL,
  score real,
  FOREIGN KEY (study_item_id, notebook_id, user_id)
    REFERENCES study_item (id, notebook_id, user_id) ON DELETE CASCADE
);
CREATE INDEX attempt_study_item ON attempt (study_item_id);

CREATE TABLE citation (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  message_id uuid,
  study_item_id uuid,
  seq integer NOT NULL,                 -- order within the message or study item
  part text NOT NULL,                   -- claim, question or card id within body
  chunk_id uuid,                        -- NULL once the source is deleted
  source_id uuid,                       -- NULL once the source is deleted
  source_title text NOT NULL,
  locator jsonb NOT NULL,
  quote text NOT NULL,
  CHECK (num_nonnulls(message_id, study_item_id) = 1),
  FOREIGN KEY (message_id, notebook_id, user_id)
    REFERENCES message (id, notebook_id, user_id) ON DELETE CASCADE,
  FOREIGN KEY (study_item_id, notebook_id, user_id)
    REFERENCES study_item (id, notebook_id, user_id) ON DELETE CASCADE,
  FOREIGN KEY (chunk_id, notebook_id, user_id)
    REFERENCES chunk (id, notebook_id, user_id) ON DELETE SET NULL (chunk_id),
  FOREIGN KEY (source_id, notebook_id, user_id)
    REFERENCES source (id, notebook_id, user_id) ON DELETE SET NULL (source_id)
);
CREATE UNIQUE INDEX citation_message ON citation (message_id, seq) WHERE message_id IS NOT NULL;
CREATE INDEX citation_chunk ON citation (chunk_id, notebook_id, user_id) WHERE chunk_id IS NOT NULL;
CREATE INDEX citation_source ON citation (source_id, notebook_id, user_id) WHERE source_id IS NOT NULL;
CREATE INDEX citation_study_item ON citation (study_item_id, seq) WHERE study_item_id IS NOT NULL;

CREATE TABLE job (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  source_id uuid,                       -- the ingest job's source
  endpoint_id uuid,                     -- not needed for text-only ingestion
  kind text NOT NULL CHECK (kind IN ('ingest')),
  checkpoint jsonb NOT NULL DEFAULT '{}',
  state text NOT NULL DEFAULT 'queued'
    CHECK (state IN ('queued','running','done','failed','cancelled')),
  failures integer NOT NULL DEFAULT 0,  -- stopped workers plus failed attempts
  waits integer NOT NULL DEFAULT 0,     -- times it waited for an offline dependency
  run_after timestamptz NOT NULL DEFAULT now(),
  created_at timestamptz NOT NULL DEFAULT now(),
  lease_hash bytea UNIQUE,
  lease_until timestamptz,
  error text,                           -- in a student's words
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  FOREIGN KEY (source_id, notebook_id, user_id)
    REFERENCES source (id, notebook_id, user_id) ON DELETE CASCADE,
  FOREIGN KEY (endpoint_id, user_id)
    REFERENCES endpoint (id, user_id) ON DELETE SET NULL (endpoint_id),
  CHECK ((kind = 'ingest') = (source_id IS NOT NULL)),
  CHECK ((state = 'running') = (lease_hash IS NOT NULL AND lease_until IS NOT NULL))
);
CREATE INDEX job_due ON job (run_after) WHERE state = 'queued';
CREATE INDEX job_expiring ON job (lease_until) WHERE state = 'running';
CREATE INDEX job_running_user ON job (user_id) WHERE state = 'running';
CREATE INDEX job_notebook ON job (notebook_id);
CREATE INDEX job_source ON job (source_id) WHERE source_id IS NOT NULL;
CREATE INDEX job_endpoint ON job (endpoint_id) WHERE endpoint_id IS NOT NULL;

-- One row per user, locked by the queue and upload functions to serialize per-user limits.
-- No service role has any privilege on it, so no service can hold these locks.
CREATE TABLE user_lock (
  user_id uuid PRIMARY KEY REFERENCES account ON DELETE CASCADE
);

-- ---- triggers that keep account invariants whatever the caller

CREATE FUNCTION account_user_lock() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  INSERT INTO public.user_lock VALUES (NEW.id);
  RETURN NEW;
END $$;

CREATE TRIGGER account_user_lock AFTER INSERT ON account
  FOR EACH ROW EXECUTE FUNCTION account_user_lock();

CREATE FUNCTION account_revoke_sessions() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  DELETE FROM public.session WHERE user_id = NEW.id;
  RETURN NEW;
END $$;

-- Disabling an account or changing its password deletes every session (DESIGN 6).
CREATE TRIGGER account_revoke_sessions AFTER UPDATE OF disabled, password_hash ON account
  FOR EACH ROW WHEN ((NEW.disabled AND NOT OLD.disabled) OR NEW.password_hash IS DISTINCT FROM OLD.password_hash)
  EXECUTE FUNCTION account_revoke_sessions();

CREATE FUNCTION endpoint_bump_revision() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  NEW.revision := OLD.revision + 1;
  RETURN NEW;
END $$;

CREATE TRIGGER endpoint_bump_revision BEFORE UPDATE ON endpoint
  FOR EACH ROW EXECUTE FUNCTION endpoint_bump_revision();

RESET ROLE;
