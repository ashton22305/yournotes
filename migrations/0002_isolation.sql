SET ROLE app_owner;

-- Who the caller is comes only from the credential set for the transaction (crates/pg begin()),
-- and which credential counts depends on the login role, which a service cannot change:
--   api: session only. worker: lease only. gateway: the lease if one is set, else the session.
--   auth and every other role: nobody.

CREATE FUNCTION lease_set() RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
  SELECT coalesce(current_setting('app.lease', true), '') <> ''
$$;

-- The job behind a live lease of an enabled account, for the roles that hold leases.
CREATE FUNCTION current_lease() RETURNS job
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT j.* FROM public.job j JOIN public.account a ON a.id = j.user_id
  WHERE session_user IN ('worker', 'gateway')
    AND j.lease_hash = sha256(convert_to(nullif(current_setting('app.lease', true), ''), 'UTF8'))
    AND j.state = 'running' AND j.lease_until > now() AND NOT a.disabled
$$;

CREATE FUNCTION current_user_id() RETURNS uuid
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT CASE
    WHEN session_user = 'worker' OR (session_user = 'gateway' AND public.lease_set())
      THEN (SELECT user_id FROM public.current_lease())
    WHEN session_user IN ('api', 'gateway') THEN (
      SELECT s.user_id FROM public.session s JOIN public.account a ON a.id = s.user_id
      WHERE s.token_hash =
              sha256(convert_to(nullif(current_setting('app.session', true), ''), 'UTF8'))
        AND s.expires_at > now() AND NOT a.disabled)
  END
$$;

-- Locks the leased job row until the transaction ends, so the job cannot be reclaimed, cancelled
-- or deleted while a worker writes under it. Raises YN001 when the lease is not live.
-- The notebook is held (KEY SHARE) before the job, keeping the lock order: Postgres re-checks a
-- foreign key when a row this transaction already changed is updated again, so a worker can
-- take the notebook lock late, and must never do so while holding the job.
CREATE FUNCTION assert_lease() RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid; nb uuid;
BEGIN
  SELECT j.id, j.notebook_id INTO held, nb
  FROM public.job j JOIN public.account a ON a.id = j.user_id
  WHERE session_user = 'worker'
    AND j.lease_hash = sha256(convert_to(nullif(current_setting('app.lease', true), ''), 'UTF8'))
    AND j.state = 'running' AND NOT a.disabled;
  IF held IS NOT NULL THEN
    PERFORM 1 FROM public.notebook WHERE id = nb FOR KEY SHARE;
    SELECT j.id INTO held FROM public.job j
    WHERE j.id = held AND j.state = 'running' AND j.lease_until > clock_timestamp()
      AND j.lease_hash = sha256(convert_to(current_setting('app.lease', true), 'UTF8'))
    FOR NO KEY UPDATE;
  END IF;
  IF held IS NULL THEN RAISE EXCEPTION 'lease is not live' USING ERRCODE = 'YN001'; END IF;
  RETURN held;
END $$;

-- ---- row-level security

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['private_endpoint_grant','endpoint','notebook','source','source_blob',
    'segment','chunk','conversation','message','study_item','attempt','citation','job']
  LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY own ON %I USING (user_id = (SELECT current_user_id()))', t);
  END LOOP;

  -- A lease reaches its own job's source and nothing else of that user's content.
  FOREACH t IN ARRAY ARRAY['source_blob','segment','chunk']
  LOOP
    EXECUTE format($p$CREATE POLICY lease_scope ON %I AS RESTRICTIVE
      USING (NOT lease_set() OR source_id = (SELECT source_id FROM current_lease()))$p$, t);
  END LOOP;
  FOREACH t IN ARRAY ARRAY['conversation','message','study_item','attempt','citation']
  LOOP
    EXECUTE format('CREATE POLICY lease_scope ON %I AS RESTRICTIVE USING (NOT lease_set())', t);
  END LOOP;
END $$;

CREATE POLICY lease_scope ON source AS RESTRICTIVE
  USING (NOT lease_set() OR id = (SELECT source_id FROM current_lease()));
CREATE POLICY lease_scope ON notebook AS RESTRICTIVE
  USING (NOT lease_set() OR id = (SELECT notebook_id FROM current_lease()));
CREATE POLICY lease_scope ON job AS RESTRICTIVE
  USING (NOT lease_set() OR id = (SELECT id FROM current_lease()));
CREATE POLICY lease_scope ON endpoint AS RESTRICTIVE
  USING (NOT lease_set() OR id = (SELECT endpoint_id FROM current_lease()));

-- ---- enforcement triggers

-- Every direct write by the worker role holds its job row (assert_lease) from the first
-- statement to commit: a worker that lost its lease cannot write, and one that holds it cannot
-- be overtaken. The queue functions run as their owner and assert the lease themselves.
CREATE FUNCTION fence() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  IF current_user = 'worker' THEN PERFORM public.assert_lease(); END IF;
  RETURN NULL;
END $$;

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['source','source_blob','segment','chunk'] LOOP
    EXECUTE format('CREATE TRIGGER fence BEFORE INSERT OR UPDATE OR DELETE ON %I
      FOR EACH STATEMENT EXECUTE FUNCTION fence()', t);
  END LOOP;
END $$;

-- An upload part goes only into the caller's own source while it is still uploading, and the
-- running size is kept by the database (YN002 past MAX_FILE_BYTES, YN007 once finished or gone).
CREATE FUNCTION source_blob_append() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE total bigint;
BEGIN
  IF session_user <> 'api' THEN RETURN NEW; END IF;   -- the admin seeds tests and restores
  IF NEW.user_id IS DISTINCT FROM public.current_user_id() THEN
    RAISE EXCEPTION 'not your upload' USING ERRCODE = '42501';
  END IF;
  UPDATE public.source
  SET size_bytes = size_bytes + octet_length(NEW.data), touched_at = now()
  WHERE id = NEW.source_id AND notebook_id = NEW.notebook_id AND user_id = NEW.user_id
    AND status = 'uploading' AND size_bytes + octet_length(NEW.data) <= 104857600
  RETURNING size_bytes INTO total;
  IF total IS NULL THEN
    IF EXISTS (SELECT 1 FROM public.source WHERE id = NEW.source_id AND user_id = NEW.user_id
               AND status = 'uploading') THEN
      RAISE EXCEPTION 'file too large' USING ERRCODE = 'YN002';
    END IF;
    RAISE EXCEPTION 'upload is not open' USING ERRCODE = 'YN007';
  END IF;
  RETURN NEW;
END $$;

CREATE TRIGGER source_blob_append BEFORE INSERT ON source_blob
  FOR EACH ROW EXECUTE FUNCTION source_blob_append();

-- A saved citation must point at a chunk of a ready source in the conversation's current
-- selection, and its quote must be in that chunk (grounding::is_saved_quote: a substring with at
-- least three letters or digits). The title and locator are copied from the database, never
-- taken from the caller. YN005: the file is gone or out of scope. 23514: the quote is not there.
CREATE FUNCTION citation_check() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE c record;
BEGIN
  IF session_user <> 'api' THEN RETURN NEW; END IF;
  IF NEW.user_id IS DISTINCT FROM public.current_user_id() THEN
    RAISE EXCEPTION 'not your message' USING ERRCODE = '42501';
  END IF;
  IF NEW.message_id IS NULL THEN
    RAISE EXCEPTION 'study item citations are not written yet' USING ERRCODE = '42501';
  END IF;
  -- Source before chunk, as everywhere (delete_source holds the source, then its chunks).
  PERFORM 1 FROM public.source
  WHERE id = (SELECT source_id FROM public.chunk WHERE id = NEW.chunk_id)
  FOR KEY SHARE;
  SELECT ch.body, ch.locator, s.id AS source_id, s.title, s.status, cv.source_ids INTO c
  FROM public.message m
  JOIN public.conversation cv ON cv.id = m.conversation_id
  JOIN public.chunk ch ON ch.id = NEW.chunk_id AND ch.notebook_id = m.notebook_id
                      AND ch.user_id = m.user_id
  JOIN public.source s ON s.id = ch.source_id
  WHERE m.id = NEW.message_id AND m.user_id = NEW.user_id AND m.notebook_id = NEW.notebook_id
    AND m.role = 'assistant'
  FOR KEY SHARE OF ch;
  IF NOT FOUND OR c.status <> 'ready'
     OR (c.source_ids IS NOT NULL AND NOT c.source_id = ANY (c.source_ids)) THEN
    RAISE EXCEPTION 'cited file is gone or out of scope' USING ERRCODE = 'YN005';
  END IF;
  IF strpos(c.body, NEW.quote) = 0
     OR length(regexp_replace(NEW.quote, '[^[:alnum:]]', '', 'g')) < 3 THEN
    RAISE EXCEPTION 'quote is not in the cited passage' USING ERRCODE = '23514';
  END IF;
  NEW.source_id := c.source_id;
  NEW.source_title := c.title;
  NEW.locator := c.locator;
  RETURN NEW;
END $$;

CREATE TRIGGER citation_check BEFORE INSERT ON citation
  FOR EACH ROW EXECUTE FUNCTION citation_check();

RESET ROLE;
