-- Run once as a superuser before the migrations. Idempotent.
-- Passwords are set separately from secrets and are never in this file.
CREATE EXTENSION IF NOT EXISTS vector;

DO $$
DECLARE r text;
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'app_owner') THEN
    CREATE ROLE app_owner NOLOGIN BYPASSRLS;
  END IF;
  FOREACH r IN ARRAY ARRAY['auth', 'api', 'worker', 'gateway'] LOOP
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = r) THEN
      EXECUTE format('CREATE ROLE %I LOGIN', r);
    END IF;
  END LOOP;
END $$;

GRANT USAGE, CREATE ON SCHEMA public TO app_owner;

-- Nothing but app_owner creates objects: no schema objects, temporary tables or large objects.
-- Without TEMP, a service cannot shadow a table through pg_temp in its own search_path. A role can
-- still ALTER ROLE ... SET its own parameters (Postgres allows it); with nothing to create and
-- every SECURITY DEFINER function pinning search_path, that changes only its own sessions, and
-- begin() sets app.session and app.lease for every transaction. See DESIGN 15.
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
DO $$
BEGIN
  EXECUTE format('REVOKE TEMPORARY ON DATABASE %I FROM PUBLIC', current_database());
END $$;
REVOKE EXECUTE ON FUNCTION lo_create(oid), lo_creat(integer), lo_from_bytea(oid, bytea),
  lo_import(text), lo_import(text, oid) FROM PUBLIC;
