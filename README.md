# hbfm

A Last.fm-compatible scrobbling service, hosted by HiFiBerry for its
customers: it records what was played, and when, from HiFiBerry devices and
other players. The code can be run locally for development.

hbfm speaks the Last.fm 2.0 API, so existing players and scrobblers can point
at it unchanged. It supports `auth.getToken`, `auth.getSession`,
`auth.getMobileSession`, `track.scrobble`, `track.updateNowPlaying`,
`track.love`, `track.unlove`, `track.getInfo` and `artist.getInfo`, in JSON and
XML. It also serves a small website where you sign in, approve player
connections and browse your listening history.

Accounts are not created here: sign-in goes through an external login
provider (the hifiberry.com account), and a user's account is created on
first login. The design is in
[docs/design/2026-11-28-hbfm-design.md](docs/design/2026-11-28-hbfm-design.md).

## Running locally

You need a recent Rust toolchain and Docker.

1. Start PostgreSQL:

   ```sh
   docker compose -f compose.dev.yml up -d
   ```

2. Copy the example configuration and edit it:

   ```sh
   cp .env.example .env
   ```

   `.env.example` documents every `HBFM_*` variable: the database URL, the
   public base URL, the login provider endpoint and its shared secret, the
   bind address, and `HBFM_SECURE_COOKIES` (set it to `false` for plain-HTTP
   local development). Migrations run when the server starts.

3. Run the server:

   ```sh
   cargo run
   ```

   It listens on `HBFM_BIND` (default `0.0.0.0:8080`).

Run the tests with `cargo test`; they use the database from step 1.

## Registering an application key

Any API key is accepted, but only keys registered with a secret have their
request signatures verified. Register one with:

```sh
cargo run -- app add "My Player"
```

It prints the `api_key` and `secret` to configure in the player. To block a
key: `cargo run -- app block <api_key>`.

## Pointing a Last.fm client at hbfm

With `<base_url>` set to the value of `HBFM_BASE_URL`:

- API root: `<base_url>/2.0/`
- Authorisation page: `<base_url>/api/auth/`

A client asks `auth.getToken`, sends the user to
`<base_url>/api/auth/?api_key=<key>&token=<token>`, where they sign in and
approve the connection, and then calls `auth.getSession` to obtain its
session key.

## Deployment

A container image, a compose file with PostgreSQL, a backup script and the
reverse proxy requirements are described in [deploy/README.md](deploy/README.md).
