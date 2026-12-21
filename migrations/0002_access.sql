SET ROLE app_owner;

-- ---- who is asking
-- Set per transaction: app.session (a session token) or app.lease (a job lease). Which one counts
-- depends on the login role, which a service cannot change.

CREATE FUNCTION token_hash(name text) RETURNS bytea
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
  SELECT sha256(convert_to(nullif(current_setting(name, true), ''), 'UTF8'))
$$;

CREATE FUNCTION live_session() RETURNS session
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT s.* FROM public.session s JOIN public.account a ON a.id = s.account_id
  WHERE session_user IN ('api', 'gateway', 'admin', 'auth')
    AND s.token_hash = public.token_hash('app.session')
    AND s.expires_at > now() AND a.blocked_at IS NULL AND a.deleted_at IS NULL
$$;

CREATE FUNCTION live_lease() RETURNS job
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT j.* FROM public.job j JOIN public.account a ON a.id = j.account_id
  WHERE session_user IN ('worker', 'gateway') AND j.lease_hash = public.token_hash('app.lease')
    AND j.state = 'running' AND j.lease_until > now()
    AND a.blocked_at IS NULL AND a.deleted_at IS NULL
$$;

CREATE FUNCTION current_account() RETURNS uuid
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT CASE session_user
    WHEN 'worker' THEN (SELECT account_id FROM public.live_lease())
    WHEN 'gateway' THEN coalesce((SELECT account_id FROM public.live_session()),
                                 (SELECT account_id FROM public.live_lease()))
    ELSE (SELECT account_id FROM public.live_session())
  END
$$;

-- An admin whose sign-in, which is when the role was read, is recent enough (a setting).
CREATE FUNCTION is_recent_admin() RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT coalesce((SELECT is_admin AND signed_in_at
                     > now() - make_interval(secs => (SELECT admin_recent_seconds FROM public.settings))
                   FROM public.live_session()), false)
$$;

-- ---- row-level security

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['notebook', 'source', 'segment', 'chunk', 'conversation', 'message',
                           'citation', 'job', 'shared_usage', 'private_grant', 'endpoint',
                           'note', 'note_version', 'link', 'quiz', 'quiz_material', 'quiz_question',
                           'quiz_citation', 'quiz_attempt', 'quiz_response', 'picture']
  LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
  END LOOP;
  FOREACH t IN ARRAY ARRAY['notebook', 'source', 'segment', 'chunk', 'conversation', 'message',
                           'citation', 'job', 'shared_usage', 'note', 'note_version', 'link', 'quiz',
                           'quiz_material', 'quiz_question', 'quiz_citation', 'quiz_attempt',
                           'quiz_response', 'picture']
  LOOP
    EXECUTE format('CREATE POLICY own ON %I USING (account_id = (SELECT current_account()))', t);
  END LOOP;
END $$;
-- A lease reaches its own job's file or note version and nothing else.
CREATE POLICY one_file ON segment AS RESTRICTIVE TO worker
  USING (source_id = (SELECT source_id FROM live_lease()));
CREATE POLICY one_file ON chunk AS RESTRICTIVE TO worker
  USING (source_id = (SELECT source_id FROM live_lease())
         OR note_version_id = (SELECT note_version_id FROM live_lease()));
CREATE POLICY one_file ON picture AS RESTRICTIVE TO worker
  USING (source_id = (SELECT source_id FROM live_lease()));
CREATE POLICY one_version ON note_version AS RESTRICTIVE TO worker
  USING (id = (SELECT note_version_id FROM live_lease()));
CREATE POLICY one_file ON source AS RESTRICTIVE TO worker
  USING (id = (SELECT source_id FROM live_lease()));
-- ...and its progress is written on its own job only, not on the account's others.
CREATE POLICY one_job ON job AS RESTRICTIVE TO worker
  USING (id = (SELECT id FROM live_lease()));

CREATE POLICY own ON private_grant TO gateway
  USING (account_id = (SELECT current_account())
         OR (account_id IS NULL AND (SELECT current_account()) IS NOT NULL));

CREATE POLICY own ON endpoint TO gateway, api
  USING (account_id = (SELECT current_account()));
CREATE POLICY shared_read ON endpoint FOR SELECT TO gateway, api
  USING (account_id IS NULL AND (SELECT current_account()) IS NOT NULL);
CREATE POLICY shared_write ON endpoint TO gateway
  USING (account_id IS NULL AND (SELECT is_recent_admin()))
  WITH CHECK (account_id IS NULL AND (SELECT is_recent_admin()));
-- A job's lease, which the worker sends in place of a session, reaches the one model the job was
-- queued with.
CREATE POLICY one_model ON endpoint AS RESTRICTIVE TO gateway
  USING ((SELECT (live_session()).account_id) IS NOT NULL OR id = (SELECT (live_lease()).endpoint_id));

-- ---- grants: what is not here goes through a function below

GRANT SELECT ON settings TO auth, admin, api, worker, gateway;

GRANT SELECT, INSERT (entra_oid, email), UPDATE (email) ON account TO auth;
GRANT SELECT, INSERT (token_hash, account_id, is_admin, expires_at), DELETE ON session TO auth;

GRANT SELECT (id, entra_oid, email, quota_bytes, blocked_at, deleted_at, created_at),
  INSERT (entra_oid, email, quota_bytes), UPDATE (quota_bytes, blocked_at, deleted_at)
  ON account TO admin;
GRANT INSERT, SELECT ON audit TO admin;

GRANT SELECT (id, email) ON account TO api;
GRANT SELECT, INSERT (account_id, name), UPDATE (name) ON notebook TO api;
GRANT SELECT, UPDATE (title, label, touched_at) ON source TO api;
GRANT SELECT (source_id, parsed, chunks_total, chunks_embedded, error) ON job TO api;
-- An upload that failed part way; finished files go through delete_source.
GRANT DELETE ON source TO api;
CREATE POLICY only_uploads ON source AS RESTRICTIVE FOR DELETE TO api USING (status = 'uploading');
GRANT SELECT ON segment, chunk, picture TO api;
-- Links and notes are written through functions below.
GRANT SELECT ON link TO api;
GRANT SELECT ON note, note_version TO api;
GRANT SELECT ON note_version TO worker;
GRANT SELECT, INSERT (account_id, notebook_id, title), UPDATE (title, next_seq), DELETE
  ON conversation TO api;
GRANT SELECT, INSERT (account_id, notebook_id, conversation_id, seq, role, outcome, body)
  ON message TO api;
GRANT SELECT, INSERT (account_id, notebook_id, message_id, number, source_id, note_version_id,
                      source_title, location, picture_id)
  ON citation TO api;
GRANT SELECT (id, account_id, context_tokens) ON endpoint TO api;

-- Quizzes are made and published through functions below; the worker touches no quiz table.
GRANT SELECT ON quiz, quiz_question, quiz_citation, quiz_attempt, quiz_response TO api;
GRANT INSERT (account_id, notebook_id, quiz_id) ON quiz_attempt TO api;
GRANT INSERT (account_id, notebook_id, quiz_id, attempt_id, question_id, choice) ON quiz_response TO api;

GRANT SELECT, UPDATE (pages, media_type, notice) ON source TO worker;
GRANT SELECT, INSERT, DELETE ON segment TO worker;
GRANT SELECT, DELETE, INSERT (id, account_id, notebook_id, source_id, unit, location, media_type, size_bytes,
  state), UPDATE (state, timeouts, refusals) ON picture TO worker;
GRANT SELECT, DELETE, INSERT (account_id, notebook_id, source_id, note_version_id, seq, location, body, kind),
  UPDATE (embedding, embedding_model) ON chunk TO worker;
GRANT SELECT (id, account_id, notebook_id, source_id, note_version_id, quiz_id, failures, request_id, lease_hash, state,
              parsed, chunks_total, chunks_embedded)
  ON job TO worker;
GRANT UPDATE (parsed, chunks_total, chunks_embedded, waits) ON job TO worker;
GRANT SELECT, DELETE ON file_cleanup TO worker;

GRANT SELECT (id, model_choice, chosen_endpoint), UPDATE (model_choice, chosen_endpoint)
  ON account TO gateway;
GRANT SELECT ON private_grant TO gateway;
GRANT SELECT, DELETE,
  INSERT (id, account_id, name, base_url, model, context_tokens, vision, reasoning, key_cipher,
          key_version),
  UPDATE (name, base_url, model, context_tokens, vision, reasoning, key_cipher, key_version,
          revision)
  ON endpoint TO gateway;
GRANT SELECT, INSERT (account_id, tokens) ON shared_usage TO gateway;

-- account is shared by several roles; rows are limited per role.
ALTER TABLE account ENABLE ROW LEVEL SECURITY;
CREATE POLICY all_rows ON account TO auth, admin USING (true);
CREATE POLICY own ON account TO api, gateway USING (id = (SELECT current_account()));

GRANT EXECUTE ON FUNCTION token_hash(text), live_session(), current_account(), is_recent_admin()
  TO auth, admin, api, worker, gateway;
GRANT EXECUTE ON FUNCTION live_lease() TO worker, gateway;
-- Check constraints run as whoever writes the row.
GRANT EXECUTE ON FUNCTION is_count(jsonb), is_location(jsonb) TO api, worker;

RESET ROLE;
