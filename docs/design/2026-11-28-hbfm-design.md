# hbfm — design

Date: 2026-11-28. Status: approved by the owner, 2026-11-28.

## Intent

Last.fm has become a paid service, and every play a HiFiBerry device reports
to it is data held by a third party. hbfm is a scrobbling service HiFiBerry
hosts for its customers instead: it speaks the Last.fm web service API, so
audiocontrol — and any other Last.fm client whose server address can be
changed — scrobbles to it unchanged apart from that address. The listening
history stays with HiFiBerry, is used for nothing but showing it back to the
user, and can be exported by them; deleting an account removes everything
that identifies them.

Success for the first version: a HiFiBerry customer logs in with their
hifiberry.com account, points their device at hbfm, imports their Last.fm
history, and sees new plays appear in their history next to the imported
ones.

## Goals (first version)

1. **Scrobbling through the Last.fm 2.0 API** — the methods audiocontrol
   uses today (`crates/audiocontrol-metadata/src/lastfm.rs` in
   [hifiberry/acr](https://github.com/hifiberry/acr)):
   - `auth.getToken`, `auth.getSession` and the browser approval page those
     two imply (desktop/web auth flow)
   - `auth.getMobileSession` (username + password) — cheap to add, and what
     many third-party clients use
   - `track.scrobble` (including batches of up to 50), `track.updateNowPlaying`
   - `track.love`, `track.unlove`
   - `track.getInfo`, `artist.getInfo` — answered from hbfm's own data only
     (see *Metadata* below)
2. **Import of a user's Last.fm history**, by Last.fm username.
3. **A website showing the user's listening history**: newest first, paged,
   searchable by artist/track/album, with loved tracks marked.
4. **Export and deletion**: the user can download their full history and
   delete their account. Deletion anonymises: the plays stay, everything
   that ties them to a person goes (see *Account deletion*).

## Non-goals (first version)

- Statistics, charts, top lists, recommendations, social features. The data
  model must not prevent them; they are the "more later".
- A music catalogue: bios, images, tags, similar artists.
- The legacy Audioscrobbler 1.2 submission protocol and the ListenBrainz API.
  Either can be added later as another front end on the same store.
- Self-hosting by end users. The code is not built to prevent it, but nothing
  is done to support it (no installer, no single-user mode).
- Accounts for people without a hifiberry.com account. Any hifiberry.com
  account may use hbfm, whether or not it has bought anything (owner's
  decision), so in practice signup is open.

## Anti-goals

- Anything that undermines the privacy reason it exists: no third-party
  analytics, trackers, ads, CDNs that see user traffic, or sharing of
  listening data. Logs do not record what a user played.
- A history that silently loses or duplicates plays. A scrobble that was
  acknowledged with success must be stored; the same play submitted twice
  (client retry, or an import overlapping direct scrobbles) is stored once.
- Breaking a client because hbfm deviates from Last.fm's response format. If
  a client parses a Last.fm response, it must parse hbfm's.

## Constraints

- **Language and storage: Rust, PostgreSQL, with an in-memory cache** in the
  server process (owner's decision).
- **Accounts are hifiberry.com (WordPress/WooCommerce) accounts.** hbfm never
  stores passwords. It validates a username + password server-to-server
  against the hifiberry.com login provider, the same one HiFiBerry's support
  desk uses: a server-to-server login endpoint, protected by a shared
  secret, that returns the user id, email and display name. hbfm stores the WordPress user id, email and
  display name, keyed by the WordPress user id.
- **Wire compatibility with Last.fm 2.0**: single endpoint `/2.0/`, `method`
  parameter, GET for reads and POST (form-encoded) for writes, `api_sig` =
  MD5 of the sorted `name+value` pairs (excluding `format` and `callback`)
  followed by the shared secret, `format=json` and the default XML both
  supported, Last.fm's error codes and error body shape.
- **Hosted in the EU** (GDPR applies; a privacy policy page is required).
- **Clients ship separately from the server.** audiocontrol gains a setting
  for the API root and the auth page URL (today both are hard-coded to
  Last.fm); that change lives in acr and is not part of this repository, but
  this design's API must be what that setting points at.

## Approaches considered

| Approach | Trade-off |
|---|---|
| Python + PostgreSQL, as HiFiBerry's support desk | Same stack HiFiBerry already operates; the API is not performance-bound, so Python would suffice. A second language next to the Rust device code. |
| **Rust + PostgreSQL + in-memory cache** — *chosen* | Same language as audiocontrol; one small binary, low memory, fast. A second server stack beside the support desk, and more code for a web app with login and pages. |
| Adapt GNU FM (Libre.fm) or Maloja/Koito | GNU FM is multi-user and Last.fm-compatible but old, thinly maintained PHP; Maloja and Koito are single-user. Adding WordPress login and import would mean working inside an unfamiliar codebase for little saving. |

The owner chose Rust + PostgreSQL with in-memory caching.

## Design

### Shape

One server binary, `hbfm`, behind a TLS-terminating reverse proxy, with
PostgreSQL beside it; deployed as containers (compose) on a cloud server.
The binary serves three surfaces:

- `/2.0/` — the Last.fm-compatible API
- `/auth/`, `/` and the history pages — the website (server-rendered HTML,
  no separate frontend build)
- an internal job runner for Last.fm imports (in-process, backed by a jobs
  table, so a restart resumes rather than loses an import)

The server is built to run as a single instance. The in-memory cache is
per-process and does not need cross-instance invalidation; running several
instances is not a first-version requirement.

### Accounts and login

- **Website login**: form with hifiberry.com username + password → hbfm
  calls the WordPress endpoint → on success, find or create the local user by
  WordPress id (refreshing email/display name) → issue an HTTP-only, secure
  session cookie. Website sessions are stored in PostgreSQL and cached.
- **Last.fm desktop/web auth flow**: client calls `auth.getToken` → opens
  `https://<hbfm>/api/auth/?api_key=…&token=…` in a browser → the user logs in
  (if not already) and approves the application → client calls
  `auth.getSession` with the token → receives a session key and the user
  name. Tokens expire after 60 minutes and are single-use, as on Last.fm.
- **Mobile auth**: `auth.getMobileSession` with username + password. The
  name is passed to WordPress as given, so the hifiberry.com login name or
  email works (the provider accepts both); if it matches no
  hifiberry.com login but is an hbfm username, the matching account's
  WordPress login is used. A user whose first contact is this call gets an
  account created with the default username, as at a first website login.
- **API session keys** do not expire (Last.fm behaviour, which clients rely
  on); the user can see and revoke them on the website ("connected devices").
  A key is valid only with the `api_key` it was issued to; under any other
  key it is error 9, as on Last.fm.
- **The user name** returned to clients and shown on the site is a per-user
  hbfm username, chosen at first login (defaulting to the WordPress login
  name, made unique). It is not the email address.

### Applications (API keys)

Last.fm signs requests with an application's `api_key` and shared secret.
Third-party clients sign with their own Last.fm key, whose secret hbfm does
not know, and they must work with nothing changed but the server address
(owner's decision). So:

- **Any `api_key` is accepted.** A key hbfm has never seen is recorded in
  the applications table on first use (key, first seen, a name if the
  client sends one) so scrobbles can still be attributed to an application
  and rate-limited per key.
- **The signature is checked only for registered keys**, those an
  administrator has entered with their secret (audiocontrol's, at least,
  which ships with an hbfm key the way it ships with its Last.fm key
  today). For any other key, `api_sig` must be present but is not verified.
- **What authenticates a request is the session key**, which exists only
  after the user approved the application in the browser or gave their
  password to `auth.getMobileSession`. The signature never did much more:
  open-source clients publish their secrets.
- An administrator can block a key.

Self-service application registration is not in the first version.

### Scrobbles

- A scrobble is (user, timestamp, artist, track, album, album artist, track
  number, duration, MusicBrainz track id if given, chosen-by-user flag,
  source: `api` or `import`, application that submitted it).
- **Deduplication**: unique on (user, timestamp, normalised artist,
  normalised track), where normalised means case-folded, Unicode NFKC,
  whitespace collapsed. A duplicate submission is acknowledged as accepted,
  not reported as ignored, so a retrying client does not loop.
- **Import overlap**: a play sent by a device to both Last.fm and hbfm
  during the switch comes back from the import with Last.fm's timestamp and
  possibly autocorrected names. So an imported play is also dropped when the
  user already has an `api` scrobble within ±5 minutes whose normalised
  artist and track match, or whose MusicBrainz track id matches. Plays that
  Last.fm renamed beyond normalisation can still double up; that residue is
  accepted.
- **Validation** follows Last.fm: timestamps more than 14 days old or in the
  future are ignored with Last.fm's ignored-message codes — *except* for
  imports, which bypass that rule.
- Artists, tracks and albums are stored as plain text on the scrobble in the
  first version, with an index for search. Normalising them into entity
  tables is deferred until statistics need it; the column set must make that
  migration possible.
- **Now playing** is kept in memory only (with an expiry of the track's
  duration, or a default when unknown); it is shown on the history page and
  is not persisted.
- **Love/unlove** is stored per (user, artist, track).

### Metadata (`track.getInfo`, `artist.getInfo`)

Answered from hbfm's own data: name, the user's playcount and `userloved`
when a valid session is given, and the global playcount and listener count
across hbfm. A `username`/`user` parameter is honoured only when it names the
session's own user; without a session, or naming someone else, the
user-specific fields are left out (one user's listening is never shown to
another). Fields hbfm has no data for (bio, images, tags, similar) are
returned empty in the shape Last.fm uses, so clients parse them. An unknown
artist/track returns Last.fm error 6 ("not found"), except that a track the
session's user loved but nobody has scrobbled yet is answered from that love
(counts 0, `userloved` 1), so a client's favourite check works before the
first scrobble. audiocontrol keeps using
its other metadata sources for artist details.

### Import from Last.fm

- The user enters their Last.fm username on the website; hbfm queues a job.
- The job pages through `user.getRecentTracks` on Last.fm's public API with
  HiFiBerry's own Last.fm API key (200 tracks per page), from oldest page to
  newest, storing each play as a scrobble with `source = import`. Loved
  tracks are imported via `user.getLovedTracks`.
- Rate: no more than Last.fm's published limit (5 requests/second per key
  across all running imports); a global limiter is shared by all jobs.
- Progress (pages done / total) is stored on the job and shown on the
  website. A job survives a restart and resumes from the last completed
  page. A failed page is retried with backoff; a job that keeps failing is
  marked failed with the reason shown to the user, who can restart it.
- Deduplication makes re-running an import safe.
- Ownership of the Last.fm profile is not verified: the import reads only
  what Last.fm already publishes, and lands only in the importer's private
  history. One Last.fm username per hbfm account; changing it starts a new
  import into the same history.
- **Verified 2026-11-28**: with HiFiBerry's Last.fm API key,
  `user.getRecentTracks` and `user.getLovedTracks` still answer for public
  profiles, and the whole history is reachable (a 152,000-play profile paged
  back to 2005 at 200 per page). A page past `totalPages` comes back empty,
  not as an error.
- Private Last.fm profiles cannot be read through the public API; the user is
  told so. An upload of a Last.fm data export file is a possible later
  addition, not a first-version requirement.

### History website

- History page: plays newest first, paged (keyset pagination by timestamp,
  not offset), showing time, artist, track, album, loved marker, and the
  current now-playing track at the top.
- Search across artist/track/album for the user's own plays.
- Account page: username, connected devices (API sessions, revocable),
  import status, export (download full history as JSON and CSV), delete
  account (anonymises immediately, see below).
- Privacy policy page.
- Histories are private: a user sees only their own. Public profiles are out
  of scope.

### Account deletion

Deleting an account keeps the listening data and anonymises the user
(owner's decision). In one transaction, immediately:

- The user row keeps its internal id, so scrobbles and loves stay attached,
  but loses everything identifying: the login provider's user id, email and
  display name are cleared, and the username becomes `deleted-<random>`.
  The row is marked deleted and can never log in again.
- Every API session, website session and pending auth token of the user is
  deleted; the import job's Last.fm username is cleared.
- Logging in again with the same hifiberry.com account creates a new, empty
  hbfm account. There is no way back to the old history.

The privacy policy has to say that deletion keeps the anonymised plays. A
long listening history with exact timestamps can, in principle, still point
to a person on its own; that is the accepted cost of keeping it, and the
policy should not claim more than this.

### Following the hifiberry.com account

- A daily job looks up every hbfm user through the login provider's user
  lookup, which the login provider already exposes. A user whose
  hifiberry.com account no longer exists has their API sessions revoked at
  once and is anonymised as in *Account deletion* after a 30-day grace
  period, announced by email.
- A hifiberry.com password change cannot be seen from hbfm. API sessions
  keep working until revoked, as on Last.fm; the account page lists them so
  the user can revoke them. The page never shows a full session key: it
  shows the first 8 characters and revokes by a separate numeric handle.
- Web pages are sent with `X-Frame-Options: DENY`,
  `Content-Security-Policy: frame-ancestors 'none'` and
  `Cache-Control: no-store`.

### Caching

In process, with a bounded LRU/TTL cache (for example `moka`):

- API key → application (with secret), long TTL, invalidated on change
- API session key → user, and website session → user
- the WordPress login result is **not** cached; a password is checked every
  time it is presented
- the first page of each user's history, invalidated on that user's next
  scrobble
- now-playing state (authoritative here, see above)

The cache is an optimisation: a cold or cleared cache changes latency, never
results.

### Abuse protection

- Rate limits per API session key and per client IP on `/2.0/`, and per IP
  plus per username on login attempts, returning Last.fm error 29 ("rate
  limit exceeded") on the API.
- Request size limits; batch scrobbles capped at 50, as on Last.fm.

### Operations

- Configuration through environment variables (database URL, WordPress URL
  and shared secret, Last.fm import API key, public base URL).
- Schema migrations shipped with the binary and applied at start.
- Backups of PostgreSQL kept for 30 days; the privacy policy states that a
  deleted account's identifying data disappears from backups within that
  period. Structured
  logs without listening data; a health endpoint.
- Users are keyed on the login provider's user id, as the support desk's
  are. Whatever serves hifiberry.com logins has to keep those ids stable.

## Decided by the owner

- HiFiBerry hosts it, for its customers (not self-hosted software).
- Accounts are hifiberry.com accounts.
- First version: scrobbling, Last.fm import, history view. More later.
- Rust + PostgreSQL + in-memory caching.
- Any Last.fm client works with only the server address changed; unknown
  API keys are accepted without signature verification.
- Any hifiberry.com account may use it.
- hbfm launches against the current hifiberry.com login provider, with its
  own shared secret.
- Deleting an account anonymises the user and keeps the listening data.

## Calls made in this design (not discussed; open to correction)

- Website pages are server-rendered by the same binary.
- Imports run inside the server as a resumable job, not a separate worker.
- `track.getInfo`/`artist.getInfo` return hbfm's own counts and empty
  catalogue fields.
- Registered API keys (audiocontrol's) are issued by an administrator and
  have their signatures verified; unknown keys are recorded on first use.
- `auth.getMobileSession` is supported.
- Now playing is in memory only.
- Export as JSON and CSV; anonymisation on deletion is immediate.
- Single instance; cache per process.
- `auth.getMobileSession` accepts login name, email or hbfm username, and
  creates the account on first use.
- Import deduplication adds a ±5-minute, normalised-name match against
  direct scrobbles; renamed plays may still double up.
- Last.fm profile ownership is not verified for import.
- Deleted hifiberry.com accounts are followed by a daily check and
  anonymised after a 30-day grace period; backups are kept 30 days.
- hbfm gets its own shared secret for the login endpoint rather than
  reusing the support desk's (needs a small change on the provider side so
  it accepts more than one secret).

## Left to the builder

- Web framework, database library, templating, cache crate.
- Exact schema and migration tooling, within the constraints above.
- Container and compose layout, reverse proxy choice.
- XML and JSON response rendering details, as long as they match Last.fm's.
- Test approach (test-driven, per the shared conventions), including a
  compatibility test suite that replays requests in the shape audiocontrol
  sends.
