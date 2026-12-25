# Agent guide

Coral is the backend and websites for Urchin, a Hypixel stats and community blacklist
platform, and Starfish, its paid in-game companion. [README.md](README.md) lists the
services and [PRODUCT.md](PRODUCT.md) covers the product and its rules for the web copy.

## Map

```
crates/coral-api        axum HTTP API behind everything else; OpenAPI at its root
crates/coral-bot        main Discord bot (serenity): stats, tags, evidence, reviews
crates/coral-sync       second bot: account linking and Minecraft verification
crates/coral-admin      staff dashboard backend and MCP server; embeds web/sites/admin/dist
crates/mc-verify        1.8 Minecraft server players join to prove account ownership
crates/database         most Postgres queries, and the migration runner
crates/coral-redis      Redis: rate limits, sessions, events, call history
crates/clients          Hypixel and Mojang HTTP clients with rate limits and budgets
crates/hypixel          Hypixel response parsing and stats
crates/blacklist        tag rules, permissions and scoring
crates/reqlog           API request log: entries, partitions, rollups
crates/render           rendered image cards and skins
crates/expr             small expression evaluator over JSON values
crates/mc-proto         Minecraft protocol codec, compression, crypto
crates/starfish-crypto  Starfish tokens, unlock keys and attestation
crates/migration        one-off MongoDB to Postgres importer, not schema migrations
migrations/             Postgres schema, applied by crates/database on connect
web/                    Astro sites: urchin.gg, Starfish, admin dashboard (web/README.md)
replay/                 separate Cargo workspace: wasm replay viewer and recorder (replay/README.md)
deploy/                 production compose, Caddyfile, tunnels, rollout.sh
```

## Before you finish

Run `.github/check.sh`. It runs the checks CI runs for what you changed. Tests that need
Postgres pass without running when `DATABASE_URL` is unset; to run them,
`docker compose up -d postgres` and set
`DATABASE_URL=postgres://coral:coral@localhost:5432/coral`.

## Judgment

- A commit subject says what changes for the user, in a Conventional Commit scoped by
  area: `feat(bot): ...`.
- Pushing to master deploys every affected service to production. Work on a branch and
  open a pull request.
