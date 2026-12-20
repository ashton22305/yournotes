-- Shared model use is written down before a call and corrected after it. Writing it first means
-- questions sent together cannot all pass the limit; correcting it by id means the count does not
-- depend on the person still being signed in when the reply arrives.
SET ROLE app_owner;

ALTER TABLE shared_usage ADD COLUMN id uuid NOT NULL DEFAULT gen_random_uuid() UNIQUE;

CREATE FUNCTION settle_usage(p_id uuid, p_tokens integer) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  UPDATE public.shared_usage SET tokens = p_tokens WHERE id = p_id
$$;
REVOKE ALL ON FUNCTION settle_usage(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION settle_usage(uuid, integer) TO gateway;

RESET ROLE;

-- ---- the shared model's limits, checked and reserved in the database
-- The gateway cannot take the per-user lock itself (no service can), so these functions do. The
-- limits are the gateway's configuration, passed in.
SET ROLE app_owner;

-- When the caller may next use the shared model, or NULL if they may now. With both limits
-- reached, the later of the two times is the true one.
CREATE FUNCTION usage_free_at(p_limit_5h bigint, p_limit_day bigint) RETURNS timestamptz
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); latest timestamptz; w record; free timestamptz;
BEGIN
  FOR w IN SELECT * FROM (VALUES (5, p_limit_5h), (24, p_limit_day)) AS t(hours, lim) LOOP
    -- The moment enough of the oldest use leaves the window to drop below the limit.
    SELECT u.used_at + make_interval(hours => w.hours) INTO free FROM (
      SELECT used_at, sum(tokens) OVER (ORDER BY used_at DESC) AS newer FROM public.shared_usage
      WHERE account_id = uid AND used_at > now() - make_interval(hours => w.hours)) u
    WHERE u.newer >= w.lim ORDER BY u.used_at DESC LIMIT 1;
    IF free IS NOT NULL AND (latest IS NULL OR free > latest) THEN latest := free; END IF;
  END LOOP;
  RETURN latest;
END $$;

-- Checks the limits and writes down the most the call should use, one question at a time per
-- person, so that questions sent together cannot all pass. Gives the record to correct afterwards,
-- or when the limit frees up.
CREATE FUNCTION reserve_usage(p_tokens integer, p_limit_5h bigint, p_limit_day bigint)
RETURNS TABLE (id uuid, retry_at timestamptz)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
DECLARE uid uuid := public.caller(); at timestamptz;
BEGIN
  PERFORM 1 FROM public.user_lock WHERE account_id = uid FOR UPDATE;
  at := public.usage_free_at(p_limit_5h, p_limit_day);
  IF at IS NOT NULL THEN
    retry_at := at;
    RETURN NEXT;
    RETURN;
  END IF;
  INSERT INTO public.shared_usage (account_id, tokens) VALUES (uid, p_tokens) RETURNING shared_usage.id INTO id;
  RETURN NEXT;
END $$;

REVOKE ALL ON FUNCTION usage_free_at(bigint, bigint), reserve_usage(integer, bigint, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION usage_free_at(bigint, bigint), reserve_usage(integer, bigint, bigint) TO gateway;

RESET ROLE;
