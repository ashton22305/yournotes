SET ROLE app_owner;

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
  created_at timestamptz NOT NULL DEFAULT now(),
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
  created_at timestamptz NOT NULL DEFAULT now(),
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
  created_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (notebook_id, user_id) REFERENCES notebook (id, user_id) ON DELETE CASCADE,
  UNIQUE (id, notebook_id, user_id)
);

CREATE TABLE message (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL,
  notebook_id uuid NOT NULL,
  conversation_id uuid NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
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

RESET ROLE;
