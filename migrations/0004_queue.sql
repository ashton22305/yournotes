SET ROLE app_owner;

CREATE FUNCTION claim_job() RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE
  picked uuid;
  token text := gen_random_uuid()::text || gen_random_uuid()::text;
BEGIN
  PERFORM pg_advisory_xact_lock(hashtext('yournotes.claim_job'));

  UPDATE public.job SET state = 'failed', error = 'worker stopped 5 times', lease_hash = NULL
  WHERE id IN (SELECT id FROM public.job
               WHERE state = 'running' AND lease_until <= now() AND attempts >= 4
               FOR UPDATE SKIP LOCKED);

  SELECT j.id INTO picked
  FROM public.job j JOIN public.account a ON a.id = j.user_id
  WHERE NOT a.disabled
    AND ((j.state = 'queued' AND j.run_after <= now())
      OR (j.state = 'running' AND j.lease_until <= now() AND j.attempts < 4))
    AND (SELECT count(*) FROM public.job r
         WHERE r.user_id = j.user_id AND r.state = 'running' AND r.lease_until > now()) < 2
  ORDER BY (SELECT count(*) FROM public.job r
            WHERE r.user_id = j.user_id AND r.state = 'running' AND r.lease_until > now()),
           j.created_at
  LIMIT 1
  FOR UPDATE OF j SKIP LOCKED;

  IF picked IS NULL THEN RETURN NULL; END IF;

  UPDATE public.job
  SET attempts = attempts + (state = 'running')::int,
      state = 'running', error = NULL,
      lease_hash = sha256(convert_to(token, 'UTF8')),
      lease_until = now() + interval '2 minutes'
  WHERE id = picked;
  RETURN token;
END $$;

CREATE FUNCTION assert_lease() RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid;
BEGIN
  SELECT j.id INTO held
  FROM public.job j JOIN public.account a ON a.id = j.user_id
  WHERE j.lease_hash = sha256(convert_to(nullif(current_setting('app.lease', true), ''), 'UTF8'))
    AND j.state = 'running' AND j.lease_until > clock_timestamp() AND NOT a.disabled
  FOR NO KEY UPDATE OF j;
  IF held IS NULL THEN RAISE EXCEPTION 'lease is not live' USING ERRCODE = 'YN001'; END IF;
  RETURN held;
END $$;

CREATE FUNCTION renew_lease() RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  UPDATE public.job SET lease_until = clock_timestamp() + interval '2 minutes' WHERE id = held;
END $$;

CREATE FUNCTION save_checkpoint(progress jsonb) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  UPDATE public.job SET checkpoint = progress WHERE id = held;
END $$;

CREATE FUNCTION release_job(delay interval, reason text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  UPDATE public.job SET state = 'queued', run_after = now() + delay, error = reason,
    lease_hash = NULL, lease_until = NULL
  WHERE id = held;
END $$;

CREATE FUNCTION finish_job(outcome text, reason text DEFAULT NULL) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE held uuid := public.assert_lease();
BEGIN
  IF outcome IS NULL OR outcome NOT IN ('done', 'failed') THEN
    RAISE EXCEPTION 'invalid outcome';
  END IF;
  UPDATE public.job SET state = outcome, error = reason, lease_hash = NULL, lease_until = NULL
  WHERE id = held;
END $$;

CREATE FUNCTION cancel_job(target uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
BEGIN
  UPDATE public.job SET state = 'cancelled', lease_hash = NULL, lease_until = NULL
  WHERE id = target AND user_id = public.current_user_id() AND state IN ('queued', 'running');
  RETURN FOUND;
END $$;

GRANT EXECUTE ON FUNCTION claim_job(), assert_lease(), renew_lease(), save_checkpoint(jsonb),
  release_job(interval, text), finish_job(text, text) TO worker;
GRANT EXECUTE ON FUNCTION cancel_job(uuid) TO api;

RESET ROLE;
