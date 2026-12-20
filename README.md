# deliver-email

deliver-email

## Checks

Run these before opening a PR. CI runs the same ones.

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
npx @stoplight/spectral-cli lint openapi.yaml
docker compose up -d db   # local Postgres; migrations in db/migrations run on first start
docker build -t deliver-email . && docker compose up -d app   # data volume: appdata:/data
```

Every change to `main` goes through a PR (merge, squash or rebase) with passing, up-to-date `ci`. This `Shorewood-Analytics` organization repository grants no bypass, so that applies to owners, members and agents alike (see `AGENTS.md`). Force-push and deletion remain blocked for everyone.
