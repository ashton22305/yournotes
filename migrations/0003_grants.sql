SET ROLE app_owner;

-- Least privilege by column and operation. What is not granted here is done through the
-- functions in 0004, which check the caller and keep the lock order. Saved messages and
-- citations are immutable to every service. Nothing chooses a primary key except the gateway,
-- which generates endpoint ids itself, so no unique key answers questions about another user.

GRANT SELECT, INSERT (login, password_hash), UPDATE (password_hash) ON account TO auth;
GRANT SELECT, UPDATE (used_at) ON invite, password_reset TO auth;
GRANT SELECT, INSERT, DELETE ON session TO auth;

GRANT SELECT (id, user_id, name, base_url, model, context_tokens, capabilities, revision,
  created_at) ON endpoint TO api;
GRANT SELECT, INSERT (user_id, name), UPDATE (name) ON notebook TO api;
GRANT SELECT, UPDATE (title, label) ON source TO api;
GRANT SELECT, INSERT ON source_blob TO api;
GRANT SELECT ON segment, chunk, study_item, attempt TO api;
GRANT SELECT, INSERT (user_id, notebook_id, source_ids, title), UPDATE (title)
  ON conversation TO api;
GRANT SELECT, INSERT (user_id, notebook_id, conversation_id, seq, role, outcome, body)
  ON message TO api;
GRANT SELECT, INSERT (user_id, notebook_id, message_id, seq, part, chunk_id, quote)
  ON citation TO api;
GRANT SELECT (id, user_id, notebook_id, source_id, endpoint_id, kind, checkpoint, state,
  failures, waits, run_after, created_at, error) ON job TO api;

GRANT SELECT, UPDATE (pages, flagged_pages) ON source TO worker;
GRANT SELECT ON source_blob TO worker;
GRANT SELECT, DELETE, INSERT (user_id, notebook_id, source_id, seq, locator, method, producer,
  body) ON segment TO worker;
GRANT SELECT, DELETE, INSERT (user_id, notebook_id, source_id, seq, locator, heading_path, body),
  UPDATE (embedding, embedding_model) ON chunk TO worker;
GRANT SELECT (id, user_id, notebook_id, source_id, endpoint_id, kind, checkpoint, state,
  failures, waits) ON job TO worker;

GRANT SELECT ON private_endpoint_grant TO gateway;
GRANT SELECT, DELETE,
  INSERT (id, user_id, name, base_url, model, context_tokens, capabilities, key_ciphertext,
    key_version),
  UPDATE (name, base_url, model, context_tokens, capabilities, key_ciphertext, key_version)
  ON endpoint TO gateway;

-- current_lease() appears in the row policies, so every role that reads content runs it; it
-- returns nothing to the api, whose credential is never a lease.
GRANT EXECUTE ON FUNCTION lease_set(), current_user_id(), current_lease() TO api, worker, gateway;
GRANT EXECUTE ON FUNCTION assert_lease(), fence() TO worker;

RESET ROLE;
