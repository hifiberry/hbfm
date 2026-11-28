# TODO

## Verify Last.fm's free API still serves user history

The import design (docs/design/2026-11-28-hbfm-design.md, *Import
from Last.fm*) assumes `user.getRecentTracks` and `user.getLovedTracks` are
still free to call with HiFiBerry's API key. Check with one request before
the import is planned in detail.

## Plan 2: import, export, anonymisation, account following, operations

The core server (plan 1, `docs/plans/2026-11-28-hbfm-core.md`) is built. Still
to plan and build, per the design (`docs/design/2026-11-28-hbfm-design.md`):
the Last.fm import job (with the ±5-minute overlap dedup), export as JSON and
CSV, account anonymisation, the daily check against the login provider,
rate limits (error 29), the privacy policy page, and deployment (containers,
backups kept 30 days). Things the code already expects of it:

- Anonymisation clears `provider_user_id` in the same transaction that sets
  `deleted_at`, and calls `forget_user_sessions` for the user.
- The importer calls `forget_history_head` after storing plays.
- The reverse proxy must not log query strings (`auth.getMobileSession`
  accepts GET, so a password can be in one).
- Expired `auth_tokens` and unused `applications` rows need cleanup.

Resume by writing plan 2 from the design's deferred sections.

## Small follow-ups from the core review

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
