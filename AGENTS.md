# deliver-email

- Agents must work on a branch and open a PR (`gh pr create --fill`); never push directly to `main` or use the owner's bypass, even when authenticated as the owner.
- The `ci` check must pass for every change. This organization repository has no direct-push exception for anyone.
- Never commit secrets, `.env` files, databases or `.DS_Store` (see `.gitignore`; CI rejects them).
- Before committing, run:

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
npx @stoplight/spectral-cli lint openapi.yaml
docker compose up -d db   # local Postgres; migrations in db/migrations run on first start
docker build -t deliver-email . && docker compose up -d app   # data volume: appdata:/data
```
