SET ROLE app_owner;

-- Errors, mapped by src/db.rs:
--   YN001 lease lost    YN002 file too large   YN003 over quota        YN004 duplicate file
--   YN005 cited file gone   YN006 not fully ingested   YN007 not found   YN008 too many uploads
--   YN011 empty file    42501 no live credential

CREATE FUNCTION caller() RETURNS uuid
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE id uuid := public.current_account();
BEGIN
  IF id IS NULL THEN RAISE EXCEPTION 'no live credential' USING ERRCODE = '42501'; END IF;
  RETURN id;
END $$;

-- ---- accounts

CREATE FUNCTION account_added() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  INSERT INTO public.user_lock VALUES (NEW.id);
  RETURN NEW;
END $$;
CREATE TRIGGER account_added AFTER INSERT ON account
  FOR EACH ROW EXECUTE FUNCTION account_added();

-- Disabling or deleting takes effect at once: sessions end and running jobs lose their leases.
CREATE FUNCTION account_blocked() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  DELETE FROM public.session WHERE account_id = NEW.id;
  UPDATE public.job SET state = 'queued', lease_hash = NULL, lease_until = NULL
  WHERE account_id = NEW.id AND state = 'running';
  RETURN NEW;
END $$;
CREATE TRIGGER account_blocked AFTER UPDATE OF blocked_at, deleted_at ON account
  FOR EACH ROW WHEN (NEW.blocked_at IS NOT NULL OR NEW.deleted_at IS NOT NULL)
  EXECUTE FUNCTION account_blocked();

-- Totals only: the admin dashboard never reads content.
CREATE FUNCTION storage_used() RETURNS TABLE (account_id uuid, bytes bigint)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT s.account_id, sum(s.size_bytes)::bigint FROM public.source s
  WHERE s.status <> 'uploading' GROUP BY s.account_id
$$;

-- ---- files

CREATE FUNCTION source_deleted() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  INSERT INTO public.file_cleanup (source_id) VALUES (OLD.id) ON CONFLICT DO NOTHING;
  RETURN OLD;
END $$;
CREATE TRIGGER source_deleted AFTER DELETE ON source
  FOR EACH ROW EXECUTE FUNCTION source_deleted();

CREATE FUNCTION quota_of(p_account uuid) RETURNS bigint
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT coalesce(a.quota_bytes, s.default_quota_bytes)
  FROM public.account a, public.settings s WHERE a.id = p_account
$$;

CREATE FUNCTION used_by(p_account uuid) RETURNS bigint
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT coalesce(sum(size_bytes), 0)::bigint FROM public.source
  WHERE account_id = p_account AND status <> 'uploading'
$$;

CREATE FUNCTION start_upload(p_notebook uuid, p_title text, p_media_type text) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); created uuid;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  PERFORM 1 FROM public.notebook WHERE id = p_notebook AND account_id = uid FOR KEY SHARE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such notebook' USING ERRCODE = 'YN007'; END IF;
  IF (SELECT count(*) FROM public.source WHERE account_id = uid AND status = 'uploading')
     >= (SELECT uploads_per_user FROM public.settings) THEN
    RAISE EXCEPTION 'too many uploads' USING ERRCODE = 'YN008';
  END IF;
  IF public.used_by(uid) >= public.quota_of(uid) THEN
    RAISE EXCEPTION 'over quota' USING ERRCODE = 'YN003';
  END IF;
  INSERT INTO public.source (account_id, notebook_id, title, media_type)
  VALUES (uid, p_notebook, p_title, p_media_type) RETURNING id INTO created;
  RETURN created;
END $$;

-- Duplicate rule (a live copy refuses, failed copies are replaced), size, quota, and the job.
CREATE FUNCTION finish_upload(p_source uuid, p_sha256 bytea, p_size bigint, p_request text)
RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); src public.source; job_id uuid;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  SELECT * INTO src FROM public.source
  WHERE id = p_source AND account_id = uid AND status = 'uploading' FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such upload' USING ERRCODE = 'YN007'; END IF;
  IF p_size <= 0 THEN RAISE EXCEPTION 'empty file' USING ERRCODE = 'YN011'; END IF;
  IF p_size > (SELECT max_file_bytes FROM public.settings) THEN
    RAISE EXCEPTION 'too large' USING ERRCODE = 'YN002';
  END IF;
  IF EXISTS (SELECT 1 FROM public.source WHERE account_id = uid AND notebook_id = src.notebook_id
             AND sha256 = p_sha256 AND status IN ('queued', 'processing', 'ready')) THEN
    RAISE EXCEPTION 'duplicate file' USING ERRCODE = 'YN004';
  END IF;
  DELETE FROM public.source WHERE account_id = uid AND notebook_id = src.notebook_id
    AND sha256 = p_sha256 AND status = 'failed';
  IF public.used_by(uid) + p_size > public.quota_of(uid) THEN
    RAISE EXCEPTION 'over quota' USING ERRCODE = 'YN003';
  END IF;
  UPDATE public.source SET sha256 = p_sha256, size_bytes = p_size, status = 'queued'
  WHERE id = p_source;
  INSERT INTO public.job (account_id, notebook_id, source_id, request_id)
  VALUES (uid, src.notebook_id, p_source, p_request) RETURNING id INTO job_id;
  RETURN job_id;
END $$;

-- Deletes lock jobs before what they reach, the same order as the worker, so they cannot deadlock.
CREATE FUNCTION delete_source(p_source uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); book uuid;
BEGIN
  -- The documented lock order: user_lock, notebook, job, source.
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  SELECT notebook_id INTO book FROM public.source WHERE id = p_source AND account_id = uid;
  IF book IS NULL THEN RAISE EXCEPTION 'no such file' USING ERRCODE = 'YN007'; END IF;
  PERFORM 1 FROM public.notebook WHERE id = book AND account_id = uid FOR KEY SHARE;
  PERFORM 1 FROM public.job WHERE source_id = p_source AND account_id = uid ORDER BY id FOR UPDATE;
  DELETE FROM public.source WHERE id = p_source AND account_id = uid;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such file' USING ERRCODE = 'YN007'; END IF;
END $$;

CREATE FUNCTION delete_notebook(p_notebook uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller();
BEGIN
  -- Holding the notebook stops new uploads and jobs in it.
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  PERFORM 1 FROM public.notebook WHERE id = p_notebook AND account_id = uid FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such notebook' USING ERRCODE = 'YN007'; END IF;
  PERFORM 1 FROM public.job WHERE notebook_id = p_notebook ORDER BY id FOR UPDATE;
  DELETE FROM public.notebook WHERE id = p_notebook;
END $$;

-- ---- citations: only to a ready file of this notebook, at a page it has; title from here

CREATE FUNCTION citation_check() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE found text;
BEGIN
  SELECT s.title INTO found FROM public.source s
  WHERE s.id = NEW.source_id AND s.notebook_id = NEW.notebook_id
    AND s.account_id = NEW.account_id AND s.account_id = public.current_account()
    AND s.status = 'ready' AND NEW.page BETWEEN 1 AND s.pages
  FOR KEY SHARE;
  IF found IS NULL THEN
    RAISE EXCEPTION 'cited file is gone or out of scope' USING ERRCODE = 'YN005';
  END IF;
  NEW.source_title := found;
  RETURN NEW;
END $$;
CREATE TRIGGER citation_check BEFORE INSERT ON citation
  FOR EACH ROW EXECUTE FUNCTION citation_check();

-- ---- queue

CREATE FUNCTION failed_wording() RETURNS text LANGUAGE sql IMMUTABLE AS
  $$ SELECT 'This file couldn''t be processed. Try uploading it again.' $$;

CREATE FUNCTION backoff(n integer) RETURNS interval
LANGUAGE sql STABLE SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT make_interval(secs => least(s.backoff_base_seconds * power(2, least(greatest(n, 0), 16)),
                                     s.backoff_max_seconds))
  FROM public.settings s
$$;

CREATE FUNCTION fail_job(p_job uuid, p_reason text) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  UPDATE public.source SET status = 'failed', error = p_reason
  WHERE id = (SELECT source_id FROM public.job WHERE id = p_job)
    AND status IN ('queued', 'processing');
  UPDATE public.job SET state = 'failed', error = p_reason, lease_hash = NULL, lease_until = NULL
  WHERE id = p_job;
$$;

-- Fair by user (fewest running first), at most jobs_per_user each. A job whose worker stopped
-- counts as a failure.
CREATE FUNCTION claim_job() RETURNS TABLE (lease text, job_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE cand record; j public.job; token text; cfg public.settings;
BEGIN
  SELECT * INTO cfg FROM public.settings;
  FOR cand IN
    SELECT c.id, c.account_id FROM public.job c JOIN public.account a ON a.id = c.account_id
    WHERE a.blocked_at IS NULL AND a.deleted_at IS NULL
      AND ((c.state = 'queued' AND c.run_after <= now())
        OR (c.state = 'running' AND c.lease_until <= now()))
    ORDER BY (SELECT count(*) FROM public.job r WHERE r.account_id = c.account_id
              AND r.state = 'running' AND r.lease_until > now()), c.run_after, c.id
    LIMIT cfg.claim_candidates
  LOOP
    PERFORM 1 FROM public.user_lock WHERE account_id = cand.account_id FOR UPDATE SKIP LOCKED;
    CONTINUE WHEN NOT FOUND;
    SELECT * INTO j FROM public.job WHERE id = cand.id
      AND ((state = 'queued' AND run_after <= now())
        OR (state = 'running' AND lease_until <= now()))
    FOR UPDATE SKIP LOCKED;
    CONTINUE WHEN NOT FOUND;
    IF j.state = 'running' AND j.failures + 1 >= cfg.max_job_failures THEN
      PERFORM public.fail_job(j.id, public.failed_wording());
      CONTINUE;
    END IF;
    CONTINUE WHEN (SELECT count(*) FROM public.job r WHERE r.account_id = j.account_id
                   AND r.id <> j.id AND r.state = 'running' AND r.lease_until > now())
                  >= cfg.jobs_per_user;
    token := replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', '');
    UPDATE public.job SET failures = failures + (state = 'running')::int, state = 'running',
      lease_hash = sha256(convert_to(token, 'UTF8')),
      lease_until = now() + make_interval(secs => cfg.lease_seconds)
    WHERE id = j.id;
    lease := token;
    job_id := j.id;
    RETURN NEXT;
    RETURN;
  END LOOP;
END $$;

-- Locks the leased job until the transaction ends, so it cannot be taken over or deleted while
-- the worker writes under it.
CREATE FUNCTION hold_lease() RETURNS job
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job;
BEGIN
  SELECT * INTO j FROM public.job
  WHERE session_user = 'worker' AND lease_hash = public.token_hash('app.lease')
    AND state = 'running' AND lease_until > clock_timestamp()
  FOR NO KEY UPDATE;
  IF j.id IS NULL THEN RAISE EXCEPTION 'lease is not live' USING ERRCODE = 'YN001'; END IF;
  RETURN j;
END $$;

CREATE FUNCTION renew_lease() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  UPDATE public.job SET lease_until = clock_timestamp()
    + make_interval(secs => (SELECT lease_seconds FROM public.settings))
  WHERE id = j.id;
END $$;

-- 'waiting': a dependency is offline, never fails the job. 'failed': counts. 'shutdown': free.
CREATE FUNCTION release_job(p_why text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  IF p_why = 'failed' AND j.failures + 1 >= (SELECT max_job_failures FROM public.settings) THEN
    PERFORM public.fail_job(j.id, public.failed_wording());
    RETURN;
  END IF;
  UPDATE public.job SET state = 'queued', lease_hash = NULL, lease_until = NULL,
    failures = failures + (p_why = 'failed')::int,
    waits = waits + (p_why = 'waiting')::int,
    run_after = clock_timestamp() + CASE p_why
      WHEN 'waiting' THEN public.backoff(j.waits)
      WHEN 'failed' THEN public.backoff(j.failures)
      ELSE interval '0' END
  WHERE id = j.id;
END $$;

CREATE FUNCTION ingest_start() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  UPDATE public.source SET status = 'processing'
  WHERE id = j.source_id AND status IN ('queued', 'processing');
END $$;

CREATE FUNCTION ingest_publish() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  IF NOT EXISTS (SELECT 1 FROM public.chunk WHERE source_id = j.source_id)
     OR EXISTS (SELECT 1 FROM public.chunk WHERE source_id = j.source_id AND embedding IS NULL)
  THEN
    RAISE EXCEPTION 'not fully ingested' USING ERRCODE = 'YN006';
  END IF;
  UPDATE public.source SET status = 'ready' WHERE id = j.source_id AND status = 'processing';
  UPDATE public.job SET state = 'done', lease_hash = NULL, lease_until = NULL WHERE id = j.id;
END $$;

CREATE FUNCTION ingest_fail(p_reason text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  PERFORM public.fail_job(j.id, p_reason);
END $$;

-- ---- maintenance (the worker role, without a lease)

-- Uploads with no activity for a while, accounts deleted long enough ago, expired sessions and
-- old usage records. How long is in settings.
CREATE FUNCTION sweep() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE cfg public.settings;
BEGIN
  IF session_user <> 'worker' THEN RAISE EXCEPTION 'worker only' USING ERRCODE = '42501'; END IF;
  SELECT * INTO cfg FROM public.settings;
  DELETE FROM public.source WHERE status = 'uploading'
    AND touched_at < now() - make_interval(secs => cfg.upload_abandon_seconds);
  DELETE FROM public.account WHERE deleted_at < now() - make_interval(days => cfg.deletion_days);
  DELETE FROM public.session WHERE expires_at < now();
  DELETE FROM public.shared_usage WHERE used_at < now() - make_interval(days => cfg.usage_keep_days);
END $$;

-- Jobs whose queue message may have been lost.
CREATE FUNCTION waiting_jobs() RETURNS SETOF uuid
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT id FROM public.job WHERE session_user = 'worker'
    AND ((state = 'queued' AND run_after <= now()) OR (state = 'running' AND lease_until <= now()))
$$;

GRANT EXECUTE ON FUNCTION caller() TO api, worker, gateway;
GRANT EXECUTE ON FUNCTION storage_used() TO admin;
GRANT EXECUTE ON FUNCTION start_upload(uuid, text, text),
  finish_upload(uuid, bytea, bigint, text), delete_source(uuid), delete_notebook(uuid) TO api;
GRANT EXECUTE ON FUNCTION claim_job(), hold_lease(), renew_lease(), release_job(text),
  ingest_start(), ingest_publish(), ingest_fail(text), sweep(), waiting_jobs() TO worker;

RESET ROLE;
