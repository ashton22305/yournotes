SET ROLE app_owner;

CREATE FUNCTION current_lease() RETURNS job
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT j.* FROM public.job j JOIN public.account a ON a.id = j.user_id
  WHERE j.lease_hash = sha256(convert_to(nullif(current_setting('app.lease', true), ''), 'UTF8'))
    AND j.state = 'running' AND j.lease_until > now() AND NOT a.disabled
$$;

CREATE FUNCTION current_user_id() RETURNS uuid
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $$
  SELECT CASE
    WHEN coalesce(current_setting('app.lease', true), '') <> ''
      THEN (SELECT user_id FROM public.current_lease())
    ELSE (
      SELECT s.user_id FROM public.session s JOIN public.account a ON a.id = s.user_id
      WHERE s.token_hash =
              sha256(convert_to(nullif(current_setting('app.session', true), ''), 'UTF8'))
        AND s.expires_at > now() AND NOT a.disabled)
  END
$$;

GRANT EXECUTE ON FUNCTION current_lease(), current_user_id() TO api, worker, gateway;

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['private_endpoint_grant','endpoint','notebook','source','source_blob',
    'segment','chunk','conversation','message','study_item','attempt','citation','job']
  LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY own ON %I USING (user_id = (SELECT current_user_id()))', t);
  END LOOP;

  -- A lease reaches one notebook, not all of that user's notebooks.
  FOREACH t IN ARRAY ARRAY['source','source_blob','segment','chunk','conversation','message',
    'study_item','attempt','citation']
  LOOP
    EXECUTE format($p$CREATE POLICY lease_notebook ON %I AS RESTRICTIVE
      USING (coalesce(current_setting('app.lease', true), '') = ''
             OR notebook_id = (SELECT notebook_id FROM current_lease()))$p$, t);
  END LOOP;
END $$;

CREATE POLICY lease_notebook ON notebook AS RESTRICTIVE
  USING (coalesce(current_setting('app.lease', true), '') = ''
         OR id = (SELECT notebook_id FROM current_lease()));

CREATE POLICY lease_endpoint ON endpoint AS RESTRICTIVE
  USING (coalesce(current_setting('app.lease', true), '') = ''
         OR id = (SELECT endpoint_id FROM current_lease()));

RESET ROLE;
