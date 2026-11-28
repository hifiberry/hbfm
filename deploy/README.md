# Deploying hbfm

hbfm runs as two containers, the server and PostgreSQL, started from
`deploy/compose.yml`. The server is published on `127.0.0.1:8080` only; a
reverse proxy on the same host terminates TLS and forwards to it.

## Set up

All commands run in this directory (`deploy/`).

1. Create the configuration and edit it:

   ```sh
   cp hbfm.env.example hbfm.env
   chmod 600 hbfm.env
   ```

   `hbfm.env` is git-ignored. It is read by both containers.

2. Build the image and start the stack:

   ```sh
   docker compose build
   docker compose up -d
   ```

   Migrations run when the server starts. `curl -fs http://127.0.0.1:8080/health`
   answers `ok` once it is up.

3. Register the application keys of the players that will use the server, for
   example audiocontrol:

   ```sh
   docker compose exec hbfm hbfm app add audiocontrol
   ```

   It prints the `api_key` and `secret` to configure in the player. To block a
   key: `docker compose exec hbfm hbfm app block <api_key>` (a running server
   keeps serving the key from its cache for up to 10 minutes).

On SIGTERM (`docker compose stop`) the server finishes in-flight requests,
stops the import worker and the daily job, and exits.

## Configuration

Every variable lives in `hbfm.env`; `hbfm.env.example` has the template.

| Variable | Required | Meaning |
|---|---|---|
| `POSTGRES_USER`, `POSTGRES_PASSWORD`, `POSTGRES_DB` | yes | Used by the `db` container to create the database. The password must match the one in `HBFM_DATABASE_URL`. |
| `HBFM_DATABASE_URL` | yes | PostgreSQL URL; the host is the compose service `db`. |
| `HBFM_BASE_URL` | yes | Public base URL, no trailing slash, e.g. `https://hbfm.example.org`. |
| `HBFM_LOGIN_URL` | yes | Login provider endpoint that verifies credentials. |
| `HBFM_LOGIN_SECRET_HEADER` | yes | Name of the header carrying the shared secret to the login provider. |
| `HBFM_LOGIN_SECRET` | yes | The shared secret. |
| `HBFM_BIND` | no | Listen address, default `0.0.0.0:8080`. Leave it: the compose file maps this port. |
| `HBFM_SECURE_COOKIES` | no | Default `true`. Keep `true` behind TLS. |
| `HBFM_TRUST_FORWARDED` | no | Default `false`. Set `true` behind the reverse proxy: the rightmost `X-Forwarded-For` entry is then taken as the client address (used for rate limits). |
| `RUST_LOG` | no | Log filter, default `info` (for example `warn`, or `hbfm=debug`). Logs go to stderr; they never contain passwords or listening data. |
| `HBFM_LASTFM_API_KEY` | no | Enables importing history from Last.fm. |
| `HBFM_LOGIN_USER_URL` | no | User lookup URL containing `{id}`; enables the daily account check. See below. |
| `HBFM_SMTP_URL` | no | Outgoing mail, `smtps://user:pass@host:port`. Needs `HBFM_MAIL_FROM` too. |
| `HBFM_MAIL_FROM` | no | Sender address of notice emails. |
| `HBFM_DB_POOL_SIZE` | no | Maximum database connections, default `10`. A running export holds one for the whole download; at most 2 exports run at once (one per user), further ones get "try again in a minute". |

Without both mail variables, notice emails are disabled.

## Reverse proxy

The proxy must:

- terminate TLS; hbfm itself speaks plain HTTP, and session cookies are
  `Secure`;
- **append** the client address to `X-Forwarded-For` (not replace it, and not
  pass a client-supplied value through unchanged), with
  `HBFM_TRUST_FORWARDED=true` set. hbfm uses the rightmost entry;
- **not write query strings to its access logs.** `auth.getMobileSession` can
  carry a password in the query, and `track.getInfo` / `artist.getInfo` name
  the tracks and artists a user looked at. Log the path only (for example
  `$uri` rather than `$request_uri` in nginx), or switch access logs off for
  this host. hbfm itself logs no per-request line.

## Account follow-up (login provider)

The daily job looks every live user up at the login provider and, when the
account is gone, revokes its sessions, sends a notice email and anonymises it
after a 30-day grace period. Before setting `HBFM_LOGIN_USER_URL`:

- the provider must accept its **own shared secret** for this lookup (the
  secret header configured above is sent), issued for hbfm;
- confirm the **lookup contract** with the provider: `200` means the account
  exists, `404` means it is gone. Anything else is treated as an error and
  changes nothing. Do not enable the check until this is confirmed.

Safeguards: if more than 5 accounts and more than 2 % of all accounts newly
disappear in a single run, the run acts on none of them and logs an error,
since that looks like a provider fault rather than real deletions. Accounts
without an email address are never anonymised automatically.

## Backups

`backup.sh` writes a custom-format dump to
`${BACKUP_DIR:-/var/backups/hbfm}/hbfm-YYYYmmdd-HHMM.dump` (through a `.part`
file, so a failed run leaves no truncated dump) and deletes dumps older than
29 days (41760 minutes). Users are promised that nothing outlives 30 days in
the backups. With a daily schedule a dump is only deleted by the run after it
crosses the limit, up to a day late, so the limit is one day short of 30: the
oldest dump is then never more than 30 days old. Keep the schedule daily; a
less frequent one breaks this. Dumps and the directory are created owner-only
(0600 / 0700). It exits non-zero on failure. A daily cron line, as a user who
may run `docker`:

```cron
15 3 * * * /opt/hbfm/deploy/backup.sh >> /var/log/hbfm-backup.log 2>&1
```

Copy the dumps off the host as well. Off-host copies must be deleted on the
same schedule: no copy older than 30 days, wherever it is kept. Keep
`hbfm.env` out of the backup directory, or protect the directory like the
database.

## Restore

Restore into an empty database. To replace a running deployment:

```sh
docker compose stop hbfm
docker compose exec -T db sh -c 'dropdb -U "$POSTGRES_USER" --if-exists "$POSTGRES_DB" && createdb -U "$POSTGRES_USER" "$POSTGRES_DB"'
docker compose exec -T db sh -c 'pg_restore -U "$POSTGRES_USER" -d "$POSTGRES_DB" --no-owner' < /var/backups/hbfm/hbfm-20260101-0315.dump
docker compose start hbfm
```

The `db` container has the values from `hbfm.env` in its environment, so the
commands need no editing. `pg_restore --list <dump>` shows what a dump contains.

## Upgrading

```sh
git pull
docker compose build
docker compose up -d
```

Migrations are applied on start. Take a backup first.
