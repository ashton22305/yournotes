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
