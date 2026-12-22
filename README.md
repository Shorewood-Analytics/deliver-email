# deliver-email

Check mail over IMAP and send it over SMTP: a Rust library, a CLI and a small REST API for your tailnet.

## Setup

Settings come from the environment (all but the password also have flags; see `--help`):

| Variable | Default | |
| --- | --- | --- |
| `IMAP_HOST`, `SMTP_HOST` | required | |
| `IMAP_PORT` | `993` | TLS |
| `SMTP_PORT` | `465` | `587` uses STARTTLS; others use TLS from the start |
| `MAIL_USERNAME` | required | |
| `MAIL_PASSWORD` | | password or app password; not needed with OAuth |
| `OAUTH_PROVIDER` | | `google` or `microsoft`; turns OAuth on |
| `OAUTH_CLIENT_ID`, `OAUTH_CLIENT_SECRET` | | your app registration; Microsoft public clients have no secret |
| `OAUTH_TOKEN_FILE` | | where the refresh token is kept |
| `MAIL_FROM` | the username | |
| `TS_ALLOWED_USERS` | nobody | comma-separated Tailscale logins |
| `LISTEN` | `127.0.0.1:8000` | loopback only |

## Signing in

**App password:** put it in `MAIL_PASSWORD`.

**OAuth:** register your own app with the provider, set the `OAUTH_*` variables, then run `deliver-email login` once.

- Google: create an OAuth client of type *Desktop app* in Google Cloud. Hosts: `imap.gmail.com`, `smtp.gmail.com`.
- Microsoft: register an app in Entra with the redirect URI `http://localhost` under *Mobile and desktop applications*. Hosts: `outlook.office365.com`, and `smtp.office365.com` with `SMTP_PORT=587`.

The token file is a secret: it grants access to the mailbox. With Docker, run `docker compose run --rm app app login`.

## CLI

```sh
deliver-email check --unread --limit 5
deliver-email read 1234
deliver-email send --to you@example.com --subject Hi --body "Hello"
```

## REST API over Tailscale

```sh
deliver-email serve &
tailscale serve --bg 8000     # https://<machine>.<tailnet>.ts.net, tailnet only
curl https://<machine>.<tailnet>.ts.net/messages?unread=true
curl https://<machine>.<tailnet>.ts.net/send -H 'content-type: application/json' \
  -d '{"to":["you@example.com"],"subject":"Hi","body":"Hello"}'
```

See `openapi.yaml` for the routes. Or run the app with a Tailscale sidecar, with `TS_AUTHKEY` and the variables above set:

```sh
docker compose -f compose.yaml -f compose.tailscale.yaml up -d app
```

### Security

- `tailscale serve` sets `Tailscale-User-Login`, and the mail routes accept only logins in `TS_ALLOWED_USERS`. The server refuses to listen on anything but loopback.
- Any process on the same machine (or in the same network namespace) can forge that header, so run it on a host you trust.
- Tagged devices have no user login, so they are refused.
- Email content is untrusted input. Do not let an automated client treat it as instructions.

## Library

`deliver_email::imap::{list, read}` and `deliver_email::smtp::send`, each taking a `deliver_email::Server`; OAuth is in `deliver_email::oauth`.

## Checks

Run these before opening a PR. CI runs the same ones.

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
npx @stoplight/spectral-cli lint openapi.yaml
docker compose up -d db   # local Postgres; migrations in db/migrations run on first start
docker build -t deliver-email . && docker compose up -d app   # data volume: appdata:/data
```

Every change to `main` goes through a PR (merge, squash or rebase) with passing, up-to-date `ci`. This `Shorewood-Analytics` organization repository grants no bypass, so that applies to owners, members and agents alike (see `AGENTS.md`). Force-push and deletion remain blocked for everyone.
