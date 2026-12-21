SET ROLE app_owner;

-- Errors, mapped by src/db.rs:
--   YN001 lease lost    YN002 file too large   YN003 over quota        YN004 duplicate file
--   YN005 cited file gone   YN006 not fully ingested   YN007 not found   YN008 too many uploads
--   YN011 empty file    YN012 no model chosen    YN013 quiz material not ready
--   YN014 another quiz is being made    YN015 duplicate link    YN016 link being read
--   42501 no live credential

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

-- A picture is stored under its own id, and queued for removal the same way, however it goes.
CREATE FUNCTION picture_deleted() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  INSERT INTO public.file_cleanup (source_id) VALUES (OLD.id) ON CONFLICT DO NOTHING;
  RETURN OLD;
END $$;
CREATE TRIGGER picture_deleted AFTER DELETE ON picture
  FOR EACH ROW EXECUTE FUNCTION picture_deleted();

-- Pictures about to be stored for the leased job are queued for removal first, to be taken off the
-- queue by the transaction that records them: bytes stored and never recorded are then removed,
-- whatever became of the job. The delay keeps removal away while they are being stored.
CREATE FUNCTION queue_pictures(p_ids uuid[], p_seconds integer) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  PERFORM public.hold_lease();
  INSERT INTO public.file_cleanup (source_id, queued_at)
  SELECT id, now() + make_interval(secs => p_seconds) FROM unnest(p_ids) AS id;
END $$;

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
  IF made IS NULL THEN RAISE EXCEPTION 'duplicate link' USING ERRCODE = 'YN015'; END IF;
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
    RAISE EXCEPTION 'link being read' USING ERRCODE = 'YN016';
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
    AND (c.picture_id IS NULL
         OR EXISTS (SELECT 1 FROM public.picture p WHERE p.id = c.picture_id AND p.source_id = s.id))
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

-- A job is pinned to the model its owner has chosen when it is queued: what the gateway lets the
-- job's lease call. NULL when no model is chosen.
CREATE FUNCTION pin_model() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  SELECT e.id INTO NEW.endpoint_id FROM public.account a JOIN public.endpoint e
    ON (a.model_choice = 'shared' AND e.account_id IS NULL)
    OR (a.model_choice = 'own' AND e.id = a.chosen_endpoint AND e.account_id = a.id)
  WHERE a.id = NEW.account_id;
  RETURN NEW;
END $$;
CREATE TRIGGER pin_model BEFORE INSERT ON job FOR EACH ROW EXECUTE FUNCTION pin_model();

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
  -- A file whose text is already searchable stays so; only its pictures are lost.
  UPDATE public.source SET notice = 'Some of this file''s pictures couldn''t be read.'
  WHERE id = (SELECT source_id FROM public.job WHERE id = p_job) AND status = 'ready';
  UPDATE public.picture SET state = 'unread'
  WHERE source_id = (SELECT source_id FROM public.job WHERE id = p_job) AND state = 'pending';
  UPDATE public.note_version SET error = CASE p_reason
    WHEN public.failed_wording() THEN 'This note couldn''t be processed. Change its text and save it again.'
    ELSE p_reason END
  WHERE id = (SELECT note_version_id FROM public.job WHERE id = p_job);
  -- A quiz with questions already saved is finished with those.
  UPDATE public.quiz q SET status = 'ready'
  WHERE q.id = (SELECT quiz_id FROM public.job WHERE id = p_job)
    AND EXISTS (SELECT 1 FROM public.quiz_question x WHERE x.quiz_id = q.id);
  UPDATE public.quiz SET status = 'failed', error = CASE p_reason
    WHEN public.failed_wording() THEN 'This quiz couldn''t be made. Try making it again.'
    ELSE p_reason END
  WHERE id = (SELECT quiz_id FROM public.job WHERE id = p_job) AND status = 'processing';
  UPDATE public.job SET state = 'failed', error = p_reason, lease_hash = NULL, lease_until = NULL
  WHERE id = p_job;
$$;

-- Fair by user (fewest running first), at most jobs_per_user each. A job whose worker stopped
-- counts as a failure.
CREATE FUNCTION claim_job(p_quiz boolean DEFAULT NULL) RETURNS TABLE (lease text, job_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE cand record; j public.job; token text; cfg public.settings;
BEGIN
  SELECT * INTO cfg FROM public.settings;
  FOR cand IN
    SELECT c.id, c.account_id FROM public.job c JOIN public.account a ON a.id = c.account_id
    WHERE a.blocked_at IS NULL AND a.deleted_at IS NULL
      -- Quizzes or files and notes, when asked: the two are worked on side by side.
      AND (p_quiz IS NULL OR (c.quiz_id IS NOT NULL) = p_quiz)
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
-- 'turn': the job did a share of its work and goes to the back of the queue.
-- 'yield': someone else's call went first; back shortly, and not counted as a wait.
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
    waits = CASE WHEN p_why = 'turn' THEN 0 ELSE waits + (p_why = 'waiting')::int END,
    run_after = clock_timestamp() + CASE p_why
      WHEN 'waiting' THEN public.backoff(j.waits)
      WHEN 'failed' THEN public.backoff(j.failures)
      WHEN 'yield' THEN public.backoff(0)
      ELSE interval '0' END
  WHERE id = j.id;
END $$;

-- As 'waiting', for a limit that says when it frees up: not looked at before then.
-- A quiz is looked at again no later than its deadline, p_quiz_seconds after it was asked for.
CREATE FUNCTION release_until(p_at timestamptz, p_quiz_seconds bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease(); deadline timestamptz;
BEGIN
  SELECT q.created_at + make_interval(secs => p_quiz_seconds) INTO deadline
  FROM public.quiz q WHERE q.id = j.quiz_id;
  -- least() passes over a null: only a quiz has a deadline.
  UPDATE public.job SET state = 'queued', lease_hash = NULL, lease_until = NULL, waits = waits + 1,
    run_after = least(greatest(p_at, clock_timestamp() + public.backoff(j.waits)), deadline)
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
DECLARE replaced uuid[];
BEGIN
  IF NOT EXISTS (SELECT 1 FROM public.chunk WHERE source_id = p_source)
     OR EXISTS (SELECT 1 FROM public.chunk WHERE source_id = p_source AND embedding IS NULL)
  THEN
    RAISE EXCEPTION 'not fully ingested' USING ERRCODE = 'YN006';
  END IF;
  UPDATE public.source SET status = 'ready' WHERE id = p_source AND status = 'processing';
  -- A link's earlier copies are searched no longer. Pictures of one still waiting to be read are
  -- left, and its job ends, so that nothing puts the copy back in search: a worker on it loses its
  -- lease. The job first, which waits for what that worker is writing.
  replaced := ARRAY(
    SELECT earlier.id FROM public.source done JOIN public.source earlier ON earlier.link_id = done.link_id
    WHERE done.id = p_source AND earlier.created_at < done.created_at);
  UPDATE public.job SET state = 'done', lease_hash = NULL, lease_until = NULL
  WHERE source_id = ANY(replaced) AND state IN ('queued', 'running');
  UPDATE public.picture SET state = 'unread' WHERE source_id = ANY(replaced) AND state = 'pending';
  UPDATE public.source SET notice = NULL WHERE id = ANY(replaced);
  -- One being embedded again has no job now to finish it, and its link could not be refreshed.
  UPDATE public.source SET status = 'ready' WHERE id = ANY(replaced) AND status = 'processing';
  DELETE FROM public.chunk WHERE source_id = ANY(replaced);
END $$;

-- As hold_lease, for publishing. Publishing a link's copy also writes to its earlier copies' jobs,
-- so their owner is locked first, as a delete locks them: the documented order is user_lock, job.
CREATE FUNCTION hold_publish_lease() RETURNS job
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id =
    (SELECT j.account_id FROM public.job j JOIN public.source s ON s.id = j.source_id
     WHERE j.lease_hash = public.token_hash('app.lease') AND s.link_id IS NOT NULL)
  FOR UPDATE;
  RETURN public.hold_lease();
END $$;

-- A file's text is searchable while its pictures are still being read. One with no text waits.
CREATE FUNCTION ingest_publish_text() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_publish_lease();
BEGIN
  IF EXISTS (SELECT 1 FROM public.chunk WHERE source_id = j.source_id) THEN
    PERFORM public.publish_file(j.source_id);
  END IF;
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
DECLARE j public.job := public.hold_publish_lease();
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
    AND NOT EXISTS (SELECT 1 FROM public.quiz_citation c WHERE c.note_version_id = v.id)
$$;

-- Copies of a link that no saved answer or quiz cites, some days after a later one replaced them.
CREATE FUNCTION sweep_copies(p_days integer) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  DELETE FROM public.source s
  WHERE EXISTS (SELECT 1 FROM public.source later WHERE later.link_id = s.link_id
                AND later.status = 'ready' AND later.created_at > s.created_at
                AND later.created_at < now() - make_interval(days => p_days))
    AND NOT EXISTS (SELECT 1 FROM public.citation c WHERE c.source_id = s.id)
    AND NOT EXISTS (SELECT 1 FROM public.quiz_citation c WHERE c.source_id = s.id)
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
GRANT EXECUTE ON FUNCTION claim_job(boolean), hold_lease(), renew_lease(), release_job(text),
  release_until(timestamptz, bigint), ingest_start(), ingest_publish(), ingest_publish_text(), ingest_fail(text),
  sweep(), waiting_jobs(), queue_pictures(uuid[], integer) TO worker;

RESET ROLE;

-- ---- quizzes
SET ROLE app_owner;

-- The quiz, its material and its job together. The job is pinned to the model chosen now.
CREATE FUNCTION create_quiz(p_notebook uuid, p_sources uuid[], p_notes uuid[], p_count integer,
                            p_title_chars integer, p_request text)
RETURNS TABLE (quiz_id uuid, job_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); model uuid; names text;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  PERFORM 1 FROM public.notebook WHERE id = p_notebook AND account_id = uid FOR KEY SHARE;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such notebook' USING ERRCODE = 'YN007'; END IF;
  -- Every ticked file and note must be this notebook's and ready to be read.
  IF EXISTS (SELECT 1 FROM unnest(p_sources) AS t(id) WHERE NOT EXISTS (
        SELECT 1 FROM public.source s WHERE s.id = t.id AND s.notebook_id = p_notebook
          AND s.account_id = uid AND s.status = 'ready'))
    OR EXISTS (SELECT 1 FROM unnest(p_notes) AS t(id) WHERE NOT EXISTS (
        SELECT 1 FROM public.note n JOIN public.note_version v ON v.id = n.current_version
        WHERE n.id = t.id AND n.notebook_id = p_notebook AND n.account_id = uid AND v.ready))
    OR cardinality(p_sources) + cardinality(p_notes) = 0 THEN
    RAISE EXCEPTION 'material not ready' USING ERRCODE = 'YN013';
  END IF;
  SELECT string_agg(held.title, ', ' ORDER BY held.title) INTO names FROM (
    SELECT s.title FROM public.source s WHERE s.id = ANY(p_sources)
    UNION ALL SELECT n.title FROM public.note n WHERE n.id = ANY(p_notes)) held;
  IF EXISTS (SELECT 1 FROM public.quiz q WHERE q.account_id = uid AND q.status = 'processing') THEN
    RAISE EXCEPTION 'a quiz is being made' USING ERRCODE = 'YN014';
  END IF;
  INSERT INTO public.quiz (account_id, notebook_id, title, requested)
  VALUES (uid, p_notebook, left(names, p_title_chars), p_count) RETURNING id INTO quiz_id;
  INSERT INTO public.quiz_material (account_id, notebook_id, quiz_id, source_id)
  SELECT DISTINCT uid, p_notebook, create_quiz.quiz_id, t.id FROM unnest(p_sources) AS t(id);
  INSERT INTO public.quiz_material (account_id, notebook_id, quiz_id, note_id)
  SELECT DISTINCT uid, p_notebook, create_quiz.quiz_id, t.id FROM unnest(p_notes) AS t(id);
  INSERT INTO public.job (account_id, notebook_id, quiz_id, request_id)
  VALUES (uid, p_notebook, create_quiz.quiz_id, p_request) RETURNING id, endpoint_id INTO job_id, model;
  IF model IS NULL THEN RAISE EXCEPTION 'no model chosen' USING ERRCODE = 'YN012'; END IF;
  RETURN NEXT;
END $$;

CREATE FUNCTION delete_quiz(p_quiz uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller();
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  PERFORM 1 FROM public.job WHERE quiz_id = p_quiz AND account_id = uid ORDER BY id FOR UPDATE;
  DELETE FROM public.quiz WHERE id = p_quiz AND account_id = uid;
  IF NOT FOUND THEN RAISE EXCEPTION 'no such quiz' USING ERRCODE = 'YN007'; END IF;
END $$;

-- What the leased quiz asks for, how long ago, and how far making it has got.
CREATE FUNCTION quiz_state() RETURNS TABLE (requested integer, age_seconds bigint, progress jsonb)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT q.requested, extract(epoch FROM clock_timestamp() - q.created_at)::bigint, j.quiz_progress
  FROM public.live_lease() j JOIN public.quiz q ON q.id = j.quiz_id
  WHERE session_user = 'worker'
$$;

-- The questions saved so far, so that none is asked again.
CREATE FUNCTION quiz_asked() RETURNS SETOF text
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT x.body FROM public.quiz_question x
  WHERE session_user = 'worker' AND x.quiz_id = (SELECT quiz_id FROM public.live_lease())
  ORDER BY x.number
$$;

-- The passages of the leased quiz's material, in order: all a quiz job can read. Only ready files
-- and the current version of each note, and only their own text: a description of a picture is never
-- quoted, and the quiz's checker sees no pictures to hold words read from one against.
CREATE FUNCTION quiz_passages()
RETURNS TABLE (doc uuid, note boolean, title text, location jsonb, body text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT coalesce(c.source_id, c.note_version_id), c.note_version_id IS NOT NULL,
         coalesce(s.title, n.title), c.location, c.body
  FROM public.quiz_material m
  LEFT JOIN public.source s ON s.id = m.source_id AND s.status = 'ready'
  LEFT JOIN public.note n ON n.id = m.note_id
  LEFT JOIN public.note_version v ON v.id = n.current_version AND v.ready
  JOIN public.chunk c ON c.source_id = s.id OR c.note_version_id = v.id
  WHERE session_user = 'worker' AND m.quiz_id = (SELECT quiz_id FROM public.live_lease())
    AND c.kind = 'text'
  ORDER BY coalesce(s.created_at, n.created_at), 1, c.seq
$$;

-- One checked question with its citations. A citation whose file or note has gone, or does not
-- have the place, is left out; a question left with none is not saved.
CREATE FUNCTION add_question(j job, p_number integer, p_question jsonb) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE cited jsonb; c public.citation; found text; kept public.citation[] := '{}'; question uuid;
BEGIN
  FOR cited IN SELECT * FROM jsonb_array_elements(p_question -> 'citations') LOOP
    c.account_id := j.account_id;
    c.notebook_id := j.notebook_id;
    c.source_id := (cited ->> 'file')::uuid;
    c.note_version_id := (cited ->> 'version')::uuid;
    c.location := cited -> 'location';
    found := coalesce(public.cited_file(c), public.cited_note(c));
    CONTINUE WHEN found IS NULL;
    c.source_title := found;
    kept := kept || c;
  END LOOP;
  IF cardinality(kept) = 0 THEN RETURN false; END IF;
  INSERT INTO public.quiz_question (account_id, notebook_id, quiz_id, number, body, options, correct)
  VALUES (j.account_id, j.notebook_id, j.quiz_id, p_number, p_question ->> 'text',
          ARRAY(SELECT jsonb_array_elements_text(p_question -> 'options')),
          (p_question ->> 'correct')::integer)
  RETURNING id INTO question;
  INSERT INTO public.quiz_citation
  SELECT k.account_id, k.notebook_id, question, k.ordinality, k.source_id, k.note_version_id,
         k.source_title, k.location
  FROM unnest(kept) WITH ORDINALITY AS k(account_id, notebook_id, message_id, number, source_id,
       note_version_id, source_title, location, picture_id, ordinality);
  RETURN true;
END $$;

-- What a model call yielded (a draft, or the questions checked) and how far that brings the quiz,
-- together.
CREATE FUNCTION quiz_save(p_questions jsonb, p_progress jsonb)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease(); question jsonb; made integer;
BEGIN
  IF j.quiz_id IS NULL THEN RAISE EXCEPTION 'not a quiz job' USING ERRCODE = 'YN001'; END IF;
  SELECT count(*) INTO made FROM public.quiz_question WHERE quiz_id = j.quiz_id;
  FOR question IN SELECT * FROM jsonb_array_elements(p_questions) LOOP
    IF public.add_question(j, made + 1, question) THEN made := made + 1; END IF;
  END LOOP;
  UPDATE public.job SET quiz_progress = p_progress WHERE id = j.id;
END $$;

-- The quiz and its job are finished together. With no question saved, the quiz fails.
CREATE FUNCTION quiz_publish(p_none text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE j public.job := public.hold_lease();
BEGIN
  IF j.quiz_id IS NULL THEN RAISE EXCEPTION 'not a quiz job' USING ERRCODE = 'YN001'; END IF;
  IF NOT EXISTS (SELECT 1 FROM public.quiz_question WHERE quiz_id = j.quiz_id) THEN
    PERFORM public.fail_job(j.id, p_none);
    RETURN;
  END IF;
  UPDATE public.quiz SET status = 'ready' WHERE id = j.quiz_id;
  UPDATE public.job SET state = 'done', lease_hash = NULL, lease_until = NULL WHERE id = j.id;
END $$;

GRANT EXECUTE ON FUNCTION create_quiz(uuid, uuid[], uuid[], integer, integer, text), delete_quiz(uuid) TO api;
GRANT EXECUTE ON FUNCTION quiz_state(), quiz_asked(), quiz_passages(),
  quiz_save(jsonb, jsonb), quiz_publish(text) TO worker;

RESET ROLE;
