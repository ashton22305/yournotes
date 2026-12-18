SET ROLE app_owner;

GRANT SELECT, INSERT, UPDATE (password_hash) ON account TO auth;
GRANT SELECT, UPDATE (used_at) ON invite TO auth;
GRANT SELECT, INSERT, DELETE ON session TO auth;

GRANT SELECT (id, user_id, name, base_url, model, context_tokens, capabilities) ON endpoint TO api;
GRANT SELECT, INSERT, UPDATE, DELETE ON notebook, source, conversation, message, attempt,
  study_item, citation TO api;
GRANT SELECT, INSERT ON source_blob TO api;
GRANT SELECT ON segment, chunk TO api;
GRANT SELECT (id, user_id, notebook_id, endpoint_id, kind, payload, checkpoint, state, attempts,
  run_after, created_at, error) ON job TO api;
GRANT INSERT (user_id, notebook_id, endpoint_id, kind, payload) ON job TO api;

GRANT SELECT ON notebook, source, source_blob TO worker;
GRANT UPDATE (status) ON source TO worker;
GRANT SELECT, INSERT, UPDATE, DELETE ON segment, chunk TO worker;
GRANT SELECT, INSERT ON study_item, citation TO worker;

GRANT SELECT ON private_endpoint_grant TO gateway;
GRANT SELECT, INSERT, UPDATE, DELETE ON endpoint TO gateway;

RESET ROLE;
