CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE TABLE users (
  id               BIGSERIAL PRIMARY KEY,
  provider_user_id BIGINT UNIQUE,            -- NULL once anonymised (plan 2)
  username         TEXT NOT NULL UNIQUE,
  email            TEXT,
  display_name     TEXT,
  created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
  deleted_at       TIMESTAMPTZ
);
CREATE TABLE applications (
  id         BIGSERIAL PRIMARY KEY,
  api_key    TEXT NOT NULL UNIQUE,
  secret     TEXT,                           -- NULL: unregistered, sig not verified
  name       TEXT,
  blocked    BOOLEAN NOT NULL DEFAULT false,
  first_seen TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE auth_tokens (
  token          TEXT PRIMARY KEY,
  application_id BIGINT NOT NULL REFERENCES applications(id),
  user_id        BIGINT REFERENCES users(id),   -- set on approval
  created_at     TIMESTAMPTZ NOT NULL
);
CREATE TABLE api_sessions (
  session_key    TEXT PRIMARY KEY,
  user_id        BIGINT NOT NULL REFERENCES users(id),
  application_id BIGINT NOT NULL REFERENCES applications(id),
  created_at     TIMESTAMPTZ NOT NULL,
  last_used_at   TIMESTAMPTZ
);
CREATE TABLE web_sessions (
  id         TEXT PRIMARY KEY,
  user_id    BIGINT NOT NULL REFERENCES users(id),
  expires_at TIMESTAMPTZ NOT NULL
);
CREATE TABLE scrobbles (
  id             BIGSERIAL PRIMARY KEY,
  user_id        BIGINT NOT NULL REFERENCES users(id),
  played_at      TIMESTAMPTZ NOT NULL,
  artist         TEXT NOT NULL,
  track          TEXT NOT NULL,
  album          TEXT,
  album_artist   TEXT,
  track_number   INT,
  duration_secs  INT,
  mbid           TEXT,
  chosen_by_user BOOLEAN NOT NULL DEFAULT true,
  source         TEXT NOT NULL CHECK (source IN ('api','import')),
  application_id BIGINT REFERENCES applications(id),
  artist_norm    TEXT NOT NULL,
  track_norm     TEXT NOT NULL,
  UNIQUE (user_id, played_at, artist_norm, track_norm)
);
CREATE INDEX scrobbles_history ON scrobbles (user_id, played_at DESC, id DESC);
CREATE INDEX scrobbles_artist_norm ON scrobbles (artist_norm, track_norm);
CREATE INDEX scrobbles_search ON scrobbles
  USING gin ((artist || ' ' || track || ' ' || coalesce(album,'')) gin_trgm_ops);
CREATE TABLE loves (
  user_id     BIGINT NOT NULL REFERENCES users(id),
  artist_norm TEXT NOT NULL,
  track_norm  TEXT NOT NULL,
  artist      TEXT NOT NULL,
  track       TEXT NOT NULL,
  loved_at    TIMESTAMPTZ NOT NULL,
  PRIMARY KEY (user_id, artist_norm, track_norm)
);
