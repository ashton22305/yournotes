SET ROLE app_owner;

-- Errors raised here, mapped by crates/pg db_error:
--   YN001 lease lost        YN002 file too large     YN003 over quota      YN004 duplicate file
--   YN005 cited file gone   YN006 not fully ingested YN007 not found       YN008 too many uploads
--   YN009 already finished  YN011 empty file         42501 no live credential
-- Every function here takes locks in the order 0001 documents.

CREATE FUNCTION caller() RETURNS uuid
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.current_user_id();
BEGIN
  IF uid IS NULL THEN RAISE EXCEPTION 'no live credential' USING ERRCODE = '42501'; END IF;
  RETURN uid;
END $$;

-- limits::backoff
CREATE FUNCTION job_backoff(n integer) RETURNS interval
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
  SELECT make_interval(secs => least(5 * power(2, least(greatest(n, 0), 16)), 300))
$$;

CREATE FUNCTION failed_wording() RETURNS text
LANGUAGE sql IMMUTABLE AS $$ SELECT 'This file couldn''t be processed. Try uploading it again.' $$;

-- ---- uploads (api)

CREATE FUNCTION start_upload(p_notebook uuid, p_title text, p_media_type text) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); created uuid;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE user_id = uid FOR UPDATE;
  PERFORM 1 FROM public.notebook WHERE id = p_notebook AND user_id = uid FOR KEY SHARE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such notebook' USING ERRCODE = 'YN007'; END IF;
  IF (SELECT count(*) FROM public.source WHERE user_id = uid AND status = 'uploading') >= 2 THEN
    RAISE EXCEPTION 'too many uploads' USING ERRCODE = 'YN008';
  END IF;
  IF (SELECT coalesce(sum(size_bytes), 0) FROM public.source
      WHERE user_id = uid AND status <> 'uploading')
     >= (SELECT quota_bytes FROM public.account WHERE id = uid) THEN
    RAISE EXCEPTION 'over quota' USING ERRCODE = 'YN003';
  END IF;
  INSERT INTO public.source (user_id, notebook_id, title, media_type)
  VALUES (uid, p_notebook, p_title, p_media_type)
  RETURNING id INTO created;
  RETURN created;
END $$;

-- Hash computed by the caller as the parts went in. Applies the duplicate rule (a live copy in
-- the notebook refuses, failed copies are replaced) and the quota, both serialized per user, then
-- queues the ingest job. Returns the job id.
CREATE FUNCTION finish_upload(p_source uuid, p_sha256 bytea) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
  uid uuid := public.caller();
  nb uuid;
  src public.source;
  parts integer;
  last integer;
  job_id uuid;
BEGIN
  IF p_sha256 IS NULL OR octet_length(p_sha256) <> 32 THEN
    RAISE EXCEPTION 'sha256 must be 32 bytes';
  END IF;
  SELECT notebook_id INTO nb FROM public.source WHERE id = p_source AND user_id = uid;
  IF nb IS NULL THEN RAISE EXCEPTION 'no such upload' USING ERRCODE = 'YN007'; END IF;

  PERFORM 1 FROM public.user_lock WHERE user_id = uid FOR UPDATE;
  PERFORM 1 FROM public.notebook WHERE id = nb FOR KEY SHARE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such upload' USING ERRCODE = 'YN007'; END IF;
  PERFORM 1 FROM public.job
  WHERE source_id IN (SELECT id FROM public.source WHERE user_id = uid AND notebook_id = nb
                      AND sha256 = p_sha256 AND status = 'failed')
  ORDER BY id FOR UPDATE;
  SELECT * INTO src FROM public.source
  WHERE id = p_source AND user_id = uid AND status = 'uploading' FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such upload' USING ERRCODE = 'YN007'; END IF;

  IF src.size_bytes = 0 THEN RAISE EXCEPTION 'empty file' USING ERRCODE = 'YN011'; END IF;
  SELECT count(*), max(seq) INTO parts, last FROM public.source_blob
  WHERE user_id = uid AND notebook_id = nb AND source_id = p_source;
  IF last IS DISTINCT FROM parts - 1 THEN RAISE EXCEPTION 'upload parts are not contiguous'; END IF;

  IF EXISTS (SELECT 1 FROM public.source WHERE user_id = uid AND notebook_id = nb
             AND sha256 = p_sha256 AND status IN ('queued', 'processing', 'ready')) THEN
    RAISE EXCEPTION 'duplicate file' USING ERRCODE = 'YN004';
  END IF;
  DELETE FROM public.source
  WHERE user_id = uid AND notebook_id = nb AND sha256 = p_sha256 AND status = 'failed';
  IF (SELECT coalesce(sum(size_bytes), 0) FROM public.source
      WHERE user_id = uid AND status <> 'uploading') + src.size_bytes
     > (SELECT quota_bytes FROM public.account WHERE id = uid) THEN
    RAISE EXCEPTION 'over quota' USING ERRCODE = 'YN003';
  END IF;

  UPDATE public.source SET sha256 = p_sha256, status = 'queued', touched_at = now()
  WHERE id = p_source;
  INSERT INTO public.job (user_id, notebook_id, source_id, kind)
  VALUES (uid, nb, p_source, 'ingest')
  RETURNING id INTO job_id;
  RETURN job_id;
END $$;

-- ---- deletes and cancel (api): jobs are locked before what they reach

CREATE FUNCTION delete_source(p_source uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); st text; nb uuid;
BEGIN
  SELECT status, notebook_id INTO st, nb FROM public.source WHERE id = p_source AND user_id = uid;
  IF st IS NULL THEN RAISE EXCEPTION 'no such source' USING ERRCODE = 'YN007'; END IF;
  -- Waits out a notebook delete rather than racing its cascade over the same rows.
  PERFORM 1 FROM public.notebook WHERE id = nb FOR KEY SHARE;
  -- An upload has no job, and cannot gain one while this holds its row.
  IF st = 'uploading' THEN
    DELETE FROM public.source WHERE id = p_source AND user_id = uid AND status = 'uploading';
    IF FOUND THEN RETURN; END IF;
  END IF;
  -- Past uploading, a source never gains a job, so these are all of them.
  PERFORM 1 FROM public.job WHERE source_id = p_source AND user_id = uid ORDER BY id FOR UPDATE;
  DELETE FROM public.source WHERE id = p_source AND user_id = uid;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such source' USING ERRCODE = 'YN007'; END IF;
END $$;

CREATE FUNCTION delete_notebook(p_notebook uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller();
BEGIN
  -- Holding the notebook stops new uploads, jobs and exchanges in it.
  PERFORM 1 FROM public.notebook WHERE id = p_notebook AND user_id = uid FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such notebook' USING ERRCODE = 'YN007'; END IF;
  PERFORM 1 FROM public.job WHERE notebook_id = p_notebook ORDER BY id FOR UPDATE;
  DELETE FROM public.notebook WHERE id = p_notebook;
END $$;

CREATE FUNCTION cancel_job(p_job uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); j public.job;
BEGIN
  PERFORM 1 FROM public.notebook
  WHERE id = (SELECT notebook_id FROM public.job WHERE id = p_job AND user_id = uid)
  FOR KEY SHARE;
  SELECT * INTO j FROM public.job WHERE id = p_job AND user_id = uid FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such job' USING ERRCODE = 'YN007'; END IF;
  IF j.state NOT IN ('queued', 'running') THEN
    RAISE EXCEPTION 'job already finished' USING ERRCODE = 'YN009';
  END IF;
  UPDATE public.job SET state = 'cancelled', error = 'Cancelled.', lease_hash = NULL,
    lease_until = NULL
  WHERE id = p_job;
  UPDATE public.source SET status = 'failed', error = 'Cancelled.'
  WHERE id = j.source_id AND status IN ('queued', 'processing');
END $$;

-- ---- conversations (api)

-- Reserves the next question and answer numbers (returns the question's; the answer is +1),
-- holding the conversation so exchanges never interleave.
CREATE FUNCTION next_exchange(p_conversation uuid) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); nb uuid; seq integer;
BEGIN
  SELECT notebook_id INTO nb FROM public.conversation WHERE id = p_conversation AND user_id = uid;
  IF nb IS NULL THEN RAISE EXCEPTION 'no such conversation' USING ERRCODE = 'YN007'; END IF;
  PERFORM 1 FROM public.notebook WHERE id = nb FOR KEY SHARE;
  UPDATE public.conversation SET next_seq = next_seq + 2
  WHERE id = p_conversation
  RETURNING next_seq - 2 INTO seq;
  IF seq IS NULL THEN RAISE EXCEPTION 'no such conversation' USING ERRCODE = 'YN007'; END IF;
  RETURN seq;
END $$;

-- ---- queue (worker)

-- Fair by user (fewest running first), at most 2 running per user, serialized per user by
-- user_lock rather than any lock a service could take. A job whose worker stopped is counted as
-- a failure; at MAX_JOB_FAILURES it fails with its source. No rows: nothing to do.
CREATE FUNCTION claim_job() RETURNS TABLE (lease text, kind text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
  cand record;
  j public.job;
  token text;
BEGIN
  FOR cand IN
    SELECT c.id, c.user_id FROM public.job c JOIN public.account a ON a.id = c.user_id
    WHERE NOT a.disabled
      AND ((c.state = 'queued' AND c.run_after <= now())
        OR (c.state = 'running' AND c.lease_until <= now()))
    ORDER BY (SELECT count(*) FROM public.job r
              WHERE r.user_id = c.user_id AND r.state = 'running' AND r.lease_until > now()),
             c.run_after, c.id
    LIMIT 32
  LOOP
    PERFORM 1 FROM public.user_lock WHERE user_id = cand.user_id FOR UPDATE SKIP LOCKED;
    CONTINUE WHEN NOT FOUND;
    SELECT * INTO j FROM public.job
    WHERE id = cand.id
      AND ((state = 'queued' AND run_after <= now()) OR (state = 'running' AND lease_until <= now()))
    FOR UPDATE SKIP LOCKED;
    CONTINUE WHEN NOT FOUND;

    IF j.state = 'running' AND j.failures + 1 >= 5 THEN
      UPDATE public.job SET state = 'failed', failures = failures + 1,
        error = public.failed_wording(), lease_hash = NULL, lease_until = NULL
      WHERE id = j.id;
      UPDATE public.source SET status = 'failed', error = public.failed_wording()
      WHERE id = j.source_id AND status IN ('queued', 'processing');
      CONTINUE;
    END IF;
    CONTINUE WHEN (SELECT count(*) FROM public.job r
                   WHERE r.user_id = j.user_id AND r.id <> j.id AND r.state = 'running'
                     AND r.lease_until > now()) >= 2;

    token := replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', '');
    UPDATE public.job
    SET failures = failures + (state = 'running')::int, state = 'running',
        lease_hash = sha256(convert_to(token, 'UTF8')), lease_until = now() + interval '120 s'
    WHERE id = j.id;
    lease := token;
    kind := j.kind;
    RETURN NEXT;
    RETURN;
  END LOOP;
END $$;

CREATE FUNCTION renew_lease() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  UPDATE public.job SET lease_until = clock_timestamp() + interval '120 s' WHERE id = held;
END $$;

CREATE FUNCTION save_checkpoint(p_progress jsonb) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  UPDATE public.job SET checkpoint = p_progress WHERE id = held;
END $$;

-- p_why: 'waiting' (a dependency is offline: backs off, indefinitely), 'failed' (counts toward
-- MAX_JOB_FAILURES, then the job fails with its source), 'shutdown' (claimable now, counts nothing).
CREATE FUNCTION release_job(p_why text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease(); j public.job;
BEGIN
  SELECT * INTO j FROM public.job WHERE id = held;
  IF p_why = 'shutdown' THEN
    UPDATE public.job SET state = 'queued', run_after = now(), lease_hash = NULL,
      lease_until = NULL
    WHERE id = held;
  ELSIF p_why = 'waiting' THEN
    UPDATE public.job SET state = 'queued', waits = waits + 1,
      run_after = clock_timestamp() + public.job_backoff(j.waits),
      lease_hash = NULL, lease_until = NULL
    WHERE id = held;
  ELSIF p_why = 'failed' AND j.failures + 1 >= 5 THEN
    UPDATE public.job SET state = 'failed', failures = failures + 1,
      error = public.failed_wording(), lease_hash = NULL, lease_until = NULL
    WHERE id = held;
    UPDATE public.source SET status = 'failed', error = public.failed_wording()
    WHERE id = j.source_id AND status IN ('queued', 'processing');
  ELSIF p_why = 'failed' THEN
    UPDATE public.job SET state = 'queued', failures = failures + 1,
      run_after = clock_timestamp() + public.job_backoff(j.failures),
      lease_hash = NULL, lease_until = NULL
    WHERE id = held;
  ELSE
    RAISE EXCEPTION 'unknown release reason';
  END IF;
END $$;

-- Deletes uploads idle for longer than UPLOAD_ABANDONED_AFTER. They have no jobs.
CREATE FUNCTION sweep_uploads() RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE swept bigint;
BEGIN
  IF session_user <> 'worker' THEN RAISE EXCEPTION 'worker only' USING ERRCODE = '42501'; END IF;
  DELETE FROM public.source WHERE status = 'uploading' AND touched_at < now() - interval '1 hour';
  GET DIAGNOSTICS swept = ROW_COUNT;
  RETURN swept;
END $$;

-- ---- ingest (worker): the source's status moves only through these

CREATE FUNCTION ingest_start() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  UPDATE public.source SET status = 'processing'
  WHERE id = (SELECT source_id FROM public.job WHERE id = held)
    AND status IN ('queued', 'processing');
  IF NOT FOUND THEN RAISE EXCEPTION 'source is gone' USING ERRCODE = 'YN001'; END IF;
END $$;

CREATE FUNCTION ingest_publish() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease(); sid uuid;
BEGIN
  SELECT source_id INTO sid FROM public.job WHERE id = held;
  IF NOT EXISTS (SELECT 1 FROM public.chunk WHERE source_id = sid)
     OR EXISTS (SELECT 1 FROM public.chunk WHERE source_id = sid AND embedding IS NULL) THEN
    RAISE EXCEPTION 'source is not fully ingested' USING ERRCODE = 'YN006';
  END IF;
  UPDATE public.source SET status = 'ready', error = NULL
  WHERE id = sid AND status IN ('queued', 'processing');
  IF NOT FOUND THEN RAISE EXCEPTION 'source is gone' USING ERRCODE = 'YN001'; END IF;
  UPDATE public.job SET state = 'done', error = NULL, lease_hash = NULL, lease_until = NULL
  WHERE id = held;
END $$;

-- p_reason is shown to the student.
CREATE FUNCTION ingest_fail(p_reason text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  IF coalesce(p_reason, '') = '' OR char_length(p_reason) > 300 THEN
    RAISE EXCEPTION 'reason must be 1 to 300 characters';
  END IF;
  UPDATE public.source SET status = 'failed', error = p_reason
  WHERE id = (SELECT source_id FROM public.job WHERE id = held)
    AND status IN ('queued', 'processing');
  UPDATE public.job SET state = 'failed', error = p_reason, lease_hash = NULL, lease_until = NULL
  WHERE id = held;
END $$;

GRANT EXECUTE ON FUNCTION caller() TO api, worker, gateway;
GRANT EXECUTE ON FUNCTION start_upload(uuid, text, text), finish_upload(uuid, bytea),
  delete_source(uuid), delete_notebook(uuid), cancel_job(uuid), next_exchange(uuid) TO api;
GRANT EXECUTE ON FUNCTION claim_job(), renew_lease(), save_checkpoint(jsonb), release_job(text),
  sweep_uploads(), ingest_start(), ingest_publish(), ingest_fail(text) TO worker;

RESET ROLE;
