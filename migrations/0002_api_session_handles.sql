-- A non-secret handle for each API session, so the website can name a
-- session (to revoke it) without putting the session key in the page.
ALTER TABLE api_sessions ADD COLUMN id BIGSERIAL;
ALTER TABLE api_sessions ADD CONSTRAINT api_sessions_id_key UNIQUE (id);
CREATE INDEX api_sessions_user_id ON api_sessions (user_id);
