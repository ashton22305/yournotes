SET ROLE app_owner;

-- Errors, mapped by src/db.rs:
--   YN001 lease lost    YN002 file too large   YN003 over quota        YN004 duplicate file
--   YN005 cited file gone   YN006 not fully ingested   YN007 not found   YN008 too many uploads
--   YN011 empty file    YN012 duplicate link   YN013 link being read   42501 no live credential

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
  SELECT held.account_id, sum(held.bytes)::bigint FROM (
    SELECT s.account_id, s.size_bytes AS bytes FROM public.source s WHERE s.status <> 'uploading'
    UNION ALL
    SELECT v.account_id, octet_length(v.body) FROM public.note_version v
  ) held GROUP BY held.account_id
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
  SELECT coalesce(sum(held.bytes), 0)::bigint FROM (
    SELECT size_bytes AS bytes FROM public.source WHERE account_id = p_account AND status <> 'uploading'
    UNION ALL
    SELECT octet_length(body) FROM public.note_version WHERE account_id = p_account
  ) held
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
  -- A link's copies are told apart by their URL, not their content.
  IF src.link_id IS NULL AND EXISTS (SELECT 1 FROM public.source
      WHERE account_id = uid AND notebook_id = src.notebook_id AND sha256 = p_sha256
        AND link_id IS NULL AND status IN ('queued', 'processing', 'ready')) THEN
    RAISE EXCEPTION 'duplicate file' USING ERRCODE = 'YN004';
  END IF;
  DELETE FROM public.source WHERE account_id = uid AND notebook_id = src.notebook_id
    AND sha256 = p_sha256 AND link_id IS NULL AND status = 'failed';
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
DECLARE uid uuid := public.caller(); book uuid; its_link uuid;
BEGIN
  -- The documented lock order: user_lock, notebook, job, source.
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  SELECT notebook_id INTO book FROM public.source WHERE id = p_source AND account_id = uid;
  IF book IS NULL THEN RAISE EXCEPTION 'no such file' USING ERRCODE = 'YN007'; END IF;
  PERFORM 1 FROM public.notebook WHERE id = book AND account_id = uid FOR KEY SHARE;
  -- Deleting a saved copy of a link deletes the link, with every copy of it.
  SELECT link_id INTO its_link FROM public.source WHERE id = p_source;
  PERFORM 1 FROM public.job WHERE account_id = uid AND source_id IN
    (SELECT id FROM public.source WHERE id = p_source OR link_id = its_link)
  ORDER BY id FOR UPDATE;
  DELETE FROM public.link WHERE id = its_link AND account_id = uid;
  IF FOUND THEN RETURN; END IF;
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

-- ---- links. A saved copy is an upload like any other, tied to its link.

-- A link whose last copy is gone, such as after a first fetch that failed, goes with it.
CREATE FUNCTION link_emptied() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  DELETE FROM public.link l WHERE l.id = OLD.link_id
    AND NOT EXISTS (SELECT 1 FROM public.source WHERE link_id = l.id);
  RETURN OLD;
END $$;
CREATE TRIGGER link_emptied AFTER DELETE ON source
  FOR EACH ROW WHEN (OLD.link_id IS NOT NULL) EXECUTE FUNCTION link_emptied();

-- A new link and the upload that will hold its first copy. The media type is set once it is fetched.
CREATE FUNCTION start_link(p_notebook uuid, p_url text, p_title text) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); created uuid; made uuid;
BEGIN
  created := public.start_upload(p_notebook, p_title, 'text/html');
  INSERT INTO public.link (account_id, notebook_id, url) VALUES (uid, p_notebook, p_url)
  ON CONFLICT (notebook_id, url) DO NOTHING RETURNING id INTO made;
  IF made IS NULL THEN RAISE EXCEPTION 'duplicate link' USING ERRCODE = 'YN012'; END IF;
  UPDATE public.source SET link_id = made WHERE id = created;
  RETURN created;
END $$;

-- The upload for the next copy of a link, which keeps the name and label of the last. Refused while
-- a copy is still being fetched or read, so only one is at a time.
CREATE FUNCTION start_refresh(p_link uuid) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); last public.source; created uuid;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  -- A copy that could not be read hands nothing on while another can.
  SELECT * INTO last FROM public.source WHERE link_id = p_link AND account_id = uid
  ORDER BY status = 'failed', created_at DESC LIMIT 1;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such link' USING ERRCODE = 'YN007'; END IF;
  IF EXISTS (SELECT 1 FROM public.source WHERE link_id = p_link
             AND status IN ('uploading', 'queued', 'processing')) THEN
    RAISE EXCEPTION 'link being read' USING ERRCODE = 'YN013';
  END IF;
  created := public.start_upload(last.notebook_id, last.title, last.media_type);
  UPDATE public.source SET link_id = p_link, label = last.label WHERE id = created;
  RETURN created;
END $$;

-- Finishes a fetched copy. When it is byte for byte the copy already read, no new version is kept:
-- the answer is that copy, and no job.
CREATE FUNCTION finish_link(p_source uuid, p_media_type text, p_sha256 bytea, p_size bigint, p_request text,
  OUT job_id uuid, OUT source_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); src public.source; last public.source;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  SELECT * INTO src FROM public.source s
  WHERE s.id = p_source AND s.account_id = uid AND s.status = 'uploading' AND s.link_id IS NOT NULL;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such upload' USING ERRCODE = 'YN007'; END IF;
  -- A copy that could not be read was never cited.
  DELETE FROM public.source s WHERE s.link_id = src.link_id AND s.status = 'failed';
  SELECT * INTO last FROM public.source s WHERE s.link_id = src.link_id AND s.id <> src.id
  ORDER BY s.created_at DESC LIMIT 1;
  IF last.status = 'ready' AND last.sha256 = p_sha256 THEN
    DELETE FROM public.source s WHERE s.id = src.id;
    source_id := last.id;
    RETURN;
  END IF;
  UPDATE public.source s SET media_type = p_media_type WHERE s.id = src.id;
  job_id := public.finish_upload(src.id, p_sha256, p_size, p_request);
  source_id := src.id;
END $$;

-- ---- notes. The lock order is the same as for files: user_lock, notebook, job, note.

-- Writes the next version, makes it current and queues its job. Jobs for versions it replaces that
-- have not started are dropped.
CREATE FUNCTION add_version(p_note uuid, p_body text, p_request text) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE n public.note; version uuid; job_id uuid;
BEGIN
  SELECT * INTO n FROM public.note WHERE id = p_note;
  IF public.used_by(n.account_id) + octet_length(p_body) > public.quota_of(n.account_id) THEN
    RAISE EXCEPTION 'over quota' USING ERRCODE = 'YN003';
  END IF;
  DELETE FROM public.job WHERE state = 'queued'
    AND note_version_id IN (SELECT id FROM public.note_version WHERE note_id = p_note);
  INSERT INTO public.note_version (account_id, notebook_id, note_id, number, body)
  SELECT n.account_id, n.notebook_id, n.id, coalesce(max(v.number), 0) + 1, p_body
  FROM public.note_version v WHERE v.note_id = n.id
  RETURNING id INTO version;
  UPDATE public.note SET current_version = version, updated_at = now() WHERE id = n.id;
  INSERT INTO public.job (account_id, notebook_id, note_version_id, request_id)
  VALUES (n.account_id, n.notebook_id, version, p_request) RETURNING id INTO job_id;
  RETURN job_id;
END $$;

CREATE FUNCTION create_note(p_notebook uuid, p_title text, p_body text, p_request text)
RETURNS TABLE (note_id uuid, job_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller();
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  PERFORM 1 FROM public.notebook WHERE id = p_notebook AND account_id = uid FOR KEY SHARE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such notebook' USING ERRCODE = 'YN007'; END IF;
  INSERT INTO public.note (account_id, notebook_id, title) VALUES (uid, p_notebook, p_title)
  RETURNING id INTO note_id;
  job_id := public.add_version(note_id, p_body, p_request);
  RETURN NEXT;
END $$;

-- A new version only when the text changed: NULL otherwise.
CREATE FUNCTION save_note(p_note uuid, p_title text, p_body text, p_request text) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); old text;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  PERFORM 1 FROM public.job WHERE account_id = uid
    AND note_version_id IN (SELECT id FROM public.note_version WHERE note_id = p_note)
  ORDER BY id FOR UPDATE;
  UPDATE public.note SET title = p_title, updated_at = now() WHERE id = p_note AND account_id = uid;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such note' USING ERRCODE = 'YN007'; END IF;
  SELECT v.body INTO old FROM public.note_version v JOIN public.note n ON n.current_version = v.id
  WHERE n.id = p_note;
  IF old = p_body THEN RETURN NULL; END IF;
  RETURN public.add_version(p_note, p_body, p_request);
END $$;

CREATE FUNCTION delete_note(p_note uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller();
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  PERFORM 1 FROM public.job WHERE account_id = uid
    AND note_version_id IN (SELECT id FROM public.note_version WHERE note_id = p_note)
  ORDER BY id FOR UPDATE;
  DELETE FROM public.note WHERE id = p_note AND account_id = uid;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such note' USING ERRCODE = 'YN007'; END IF;
END $$;

-- ---- citations: only to a ready file or a note version of this notebook, at a place it has;
-- title from here

CREATE FUNCTION location_within(cited jsonb, unit jsonb) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$
  SELECT CASE
    WHEN cited ? 'lines' THEN coalesce((cited -> 'lines' -> 0) >= (unit -> 'lines' -> 0)
      AND (cited -> 'lines' -> 1) <= (unit -> 'lines' -> 1), false)
    WHEN cited ? 'heading' THEN coalesce(cited -> 'heading' = unit -> 'heading'
      AND (cited -> 'paragraph') >= (unit -> 'paragraph'), false)
    ELSE cited = unit
  END
$$;

-- No text has more paragraphs than lines.
CREATE FUNCTION line_count(body text) RETURNS integer LANGUAGE sql IMMUTABLE AS
  $$ SELECT length(body) - length(replace(body, E'\n', '')) + 1 $$;

-- A note's text has no units stored, so a section is looked for in the text itself. A cited heading
-- is cut to the longest a location holds.
CREATE FUNCTION in_note(cited jsonb, body text, heading_chars integer) RETURNS boolean
LANGUAGE sql IMMUTABLE AS $$
  SELECT coalesce((cited ->> 'paragraph')::int <= line_count(body) AND (
    cited -> 'heading' = 'null'::jsonb OR EXISTS (
      SELECT 1 FROM regexp_split_to_table(body, E'\n') AS line
      WHERE cited ->> 'heading' IN (left(regexp_replace(line, '^\s+|\s+$', '', 'g'), heading_chars),
                                    left(regexp_replace(line, '^#+\s+|\s+$', '', 'g'), heading_chars)))), false)
$$;

CREATE FUNCTION cited_file(c citation) RETURNS text
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT s.title FROM public.source s
  WHERE s.id = c.source_id AND s.notebook_id = c.notebook_id AND s.account_id = c.account_id
    AND s.status = 'ready'
    AND EXISTS (SELECT 1 FROM public.segment g WHERE g.source_id = s.id
                AND public.location_within(c.location, g.location)
                AND coalesce((c.location ->> 'paragraph')::int
                  < (g.location ->> 'paragraph')::int + public.line_count(g.body), true))
  FOR KEY SHARE OF s
$$;

CREATE FUNCTION cited_note(c citation) RETURNS text
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT n.title FROM public.note_version v JOIN public.note n ON n.id = v.note_id
  WHERE v.id = c.note_version_id AND v.notebook_id = c.notebook_id AND v.account_id = c.account_id
    AND v.ready AND public.in_note(c.location, v.body, (SELECT heading_chars FROM public.settings))
  FOR KEY SHARE OF v
$$;

CREATE FUNCTION citation_check() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE found text;
BEGIN
  IF NEW.account_id = public.current_account() THEN
    found := coalesce(public.cited_file(NEW), public.cited_note(NEW));
  END IF;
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
  UPDATE public.note_version SET error = CASE p_reason
    WHEN public.failed_wording() THEN 'This note couldn''t be processed. Change its text and save it again.'
    ELSE p_reason END
  WHERE id = (SELECT note_version_id FROM public.job WHERE id = p_job);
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

-- A file is published once all of it is cut and embedded.
CREATE FUNCTION publish_file(p_source uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM public.chunk WHERE source_id = p_source)
     OR EXISTS (SELECT 1 FROM public.chunk WHERE source_id = p_source AND embedding IS NULL)
  THEN
    RAISE EXCEPTION 'not fully ingested' USING ERRCODE = 'YN006';
  END IF;
  UPDATE public.source SET status = 'ready' WHERE id = p_source AND status = 'processing';
  DELETE FROM public.chunk WHERE source_id IN (
    SELECT earlier.id FROM public.source done JOIN public.source earlier ON earlier.link_id = done.link_id
    WHERE done.id = p_source AND earlier.created_at < done.created_at);
END $$;

-- A note version may be empty. Only the current version is searched, so no other keeps passages,
-- including one that was replaced while it was being read. Every version's text is kept.
CREATE FUNCTION publish_version(p_version uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  IF EXISTS (SELECT 1 FROM public.chunk WHERE note_version_id = p_version AND embedding IS NULL) THEN
    RAISE EXCEPTION 'not fully ingested' USING ERRCODE = 'YN006';
  END IF;
  UPDATE public.note_version SET ready = true, error = NULL WHERE id = p_version;
  DELETE FROM public.chunk c
  USING public.note_version done, public.note n, public.note_version other
  WHERE done.id = p_version AND n.id = done.note_id AND other.note_id = n.id
    AND other.id <> n.current_version AND c.note_version_id = other.id;
END $$;

CREATE FUNCTION ingest_publish() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  IF j.source_id IS NOT NULL THEN
    PERFORM public.publish_file(j.source_id);
  ELSE
    PERFORM public.publish_version(j.note_version_id);
  END IF;
  UPDATE public.job SET state = 'done', lease_hash = NULL, lease_until = NULL WHERE id = j.id;
END $$;

CREATE FUNCTION ingest_fail(p_reason text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  PERFORM public.fail_job(j.id, p_reason);
END $$;

-- ---- maintenance (the worker role, without a lease)

-- Note versions that no saved answer cites, some days after a later one replaced them. The current
-- version has no later one.
CREATE FUNCTION sweep_versions(p_days integer) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  DELETE FROM public.note_version v
  WHERE EXISTS (SELECT 1 FROM public.note_version later WHERE later.note_id = v.note_id
                AND later.number > v.number AND later.created_at < now() - make_interval(days => p_days))
    AND NOT EXISTS (SELECT 1 FROM public.citation c WHERE c.note_version_id = v.id)
$$;

-- Copies of a link that no saved answer cites, some days after a later one replaced them.
CREATE FUNCTION sweep_copies(p_days integer) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  DELETE FROM public.source s
  WHERE EXISTS (SELECT 1 FROM public.source later WHERE later.link_id = s.link_id
                AND later.status = 'ready' AND later.created_at > s.created_at
                AND later.created_at < now() - make_interval(days => p_days))
    AND NOT EXISTS (SELECT 1 FROM public.citation c WHERE c.source_id = s.id)
$$;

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
  PERFORM public.sweep_versions(cfg.note_version_keep_days);
  PERFORM public.sweep_copies(cfg.note_version_keep_days);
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
  finish_upload(uuid, bytea, bigint, text), delete_source(uuid), delete_notebook(uuid),
  start_link(uuid, text, text), start_refresh(uuid), finish_link(uuid, text, bytea, bigint, text),
  create_note(uuid, text, text, text), save_note(uuid, text, text, text), delete_note(uuid) TO api;
GRANT EXECUTE ON FUNCTION claim_job(), hold_lease(), renew_lease(), release_job(text),
  ingest_start(), ingest_publish(), ingest_fail(text), sweep(), waiting_jobs() TO worker;

RESET ROLE;
