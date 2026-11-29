# TODO

## Before launch

Plan 2 is built (`docs/plans/2026-11-28-hbfm-plan2.md`). Still needed before
the service goes live:

- **Login provider:** give hbfm its own shared secret on the hifiberry.com
  login endpoint, and confirm the user-lookup contract (200 = exists,
  404 = gone) before setting `HBFM_LOGIN_USER_URL`.
- **Privacy page:** legal review, then remove the Draft banner.
- **Mail:** send one real notice through the chosen SMTP service (never
  tested against a real server).
- **Host:** an EU server, a TLS reverse proxy that appends X-Forwarded-For
  and logs no query strings, and a daily cron for `deploy/backup.sh`. Steps
  are in `deploy/README.md`.
- **audiocontrol:** the server setting (`api_root`, `auth_url` in
  services.lastfm) is merged in hifiberry/acr#57 and ships with the next acr
  release. Still open: register its key (`hbfm app add audiocontrol`), put that key in the
  `action_plugins` lastfm entry or the built-in secrets, and decide whether
  HiFiBerry OS ships with hbfm as the default server.
- **Owner decisions:** the per-username login limit lets anyone lock a known
  user out for 15 minutes (devices included); rate limits key IPv6 per /128.

## Small follow-ups from the reviews

None of these block anything; pick them up when touching the code nearby.

- `auth.getMobileSession` creates a new session row on every call; reuse the
  live one for the same user and application.
- If the web session expires before Approve is pressed, the user lands on `/`
  and has to restart the device link; carry the token through login.
- `/2.0/` responses carrying a session key have no `Cache-Control: no-store`.
- An empty `username=` next to a valid `sk` hides the user fields; treat it
  as absent.
- Negative `trackNumber`/`duration` are stored; keep only values > 0.
- `history_head` ignores the requested limit (one caller today).
- One global cache epoch: any scrobble discards concurrent cache fills.
- Tests: `album=""` → NULL, a successful lookup by `user=`, the web half of
  the rename invalidation, web-session expiry on cache hits.
- `HBFM_DB_POOL_SIZE` accepts 1 or 2, which two exports can exhaust; require
  more than the export cap (2) or document a minimum.
- A newly gone account is marked missing from the row read at the start of
  the daily run; a login in between gets its new session revoked once.
- The export cap is per process; a stalled reader keeps its slot until the
  connection drops.
