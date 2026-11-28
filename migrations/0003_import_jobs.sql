CREATE TABLE import_jobs (
  id              BIGSERIAL PRIMARY KEY,
  user_id         BIGINT NOT NULL UNIQUE REFERENCES users(id),
  lastfm_username TEXT,                       -- NULL once anonymised
  status          TEXT NOT NULL CHECK (status IN ('queued','running','done','failed','cancelled')),
  phase           TEXT NOT NULL DEFAULT 'recent' CHECK (phase IN ('recent','loved')),
  until_uts       BIGINT,                     -- `to` pinned at job start
  total_pages     INT,
  next_page       INT,                        -- next page to fetch; counts down in 'recent', up in 'loved'
  pages_done      INT NOT NULL DEFAULT 0,
  imported        INT NOT NULL DEFAULT 0,
  attempts        INT NOT NULL DEFAULT 0,     -- consecutive failures of the current page
  retry_at        TIMESTAMPTZ,
  error           TEXT,
  created_at      TIMESTAMPTZ NOT NULL,
  updated_at      TIMESTAMPTZ NOT NULL
);
