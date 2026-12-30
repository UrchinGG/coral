# Coral

Coral is a Hypixel stats and player-blacklist platform.

## Services

- `coral-api` — axum HTTP API backing everything else, serving OpenAPI docs at its root
- `coral-bot` — main Discord bot: stats, blacklist tags, evidence, reviews
- `coral-sync` — second bot handling account linking and Minecraft verification
- `coral-admin` — internal admin panel (Discord OAuth, audit log)
- `mc-verify` — 1.8 Minecraft server players join to prove ownership of an account
- `web` — the urchin.gg, Starfish and admin dashboard sites (Astro); see [web/README.md](web/README.md)
- `replay` — the Rust and wasm replay viewer behind urchin.gg/replays; see [replay/README.md](replay/README.md)

## Stack

Rust (tokio, axum, sqlx, serenity), Postgres, Redis, Astro.

## Deployment

Every push to master runs CI on the self-hosted runners, which builds and deploys only
the services the change affects. Production's compose file, Caddyfile and tunnel routes
live in `deploy/`; secrets and private hosts stay in the server's `.env`.

## Licence

Source code is licensed under the GNU Affero General Public License, version 3.0 only (AGPL-3.0-only); see [LICENSE](LICENSE).

Additional Section 7 notices:
1. Preservation of Notices (Section 7(b)): Appropriate Legal Notices,
   copyright statements, attribution to the Urchin/Coral project, and links to
   the applicable source code must be preserved in modified works.
2. Origin & Modification Marking (Section 7(c)): You may not misrepresent
   the origin of this software. Modified versions must be marked in
   reasonable ways as distinct from the official Coral service, website,
   API, or Discord bot.
3. No Trademark Grant (Section 7(e)): This licence does not grant rights
   under trademark law to use the trade names, trademarks, service marks,
   or logos of "Urchin", "Coral", or "Starfish".

Excluded Materials:
- Brand and visual identity assets are Copyright (c) 2026 Urchin,
  All Rights Reserved, and are not licensed under AGPL-3.0.
  Forks and derivative deployments must remove or replace these assets
  unless granted written permission.
- Third-party fonts, icons, and dependencies remain under their respective
  licences.
- Production blacklist datasets and access to Urchin's live Coral API
  are not licensed by this repository and remain governed by
  https://urchin.gg/terms.

