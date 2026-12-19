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
