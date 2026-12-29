# web

The Urchin websites: urchin.gg (the API docs and the replay viewer) and
urchin.gg/starfish. starfish.urchin.gg redirects there.

Both are static sites built with [Astro](https://astro.build). Working on them needs
only Node 22; no Rust, database or Docker. Docs and patch notes come from the live
api.urchin.gg.

## Development

Run these from `web/`:

- `npm install` installs dependencies
- `npm run dev` starts urchin.gg on http://localhost:4321
- `npm run dev:starfish` starts urchin.gg/starfish on http://localhost:4322/starfish
- `npm run build` type-checks and builds both sites to `sites/*/dist/`
- `npm run check` type-checks both sites and checks formatting
- `npm run format` formats everything with Prettier

`CORAL_API_URL`, `URCHIN_URL` and `STARFISH_URL` override the default addresses.

Every pull request from a branch in this repository gets preview links,
`pr-<number>.urchin.gg` and `pr-<number>.urchin.gg/starfish`, which update on each push.
Merging to master publishes both sites.

## Replay viewer

`/replays` needs the viewer's wasm, which is built from [`replay/`](../replay/README.md)
and not committed. CI builds it for every deploy. Without it the page loads but says the
viewer could not start. To run it locally, build the wasm with `npm run build:viewer`.
The baked textures and sounds are in `sites/urchin/public/replay-assets`.

Staff (Helper and up) can also make clips there: pick a player and a time range, or one of
the bridges the viewer found, and the browser renders a watermarked video frame by frame with
WebCodecs. Nothing is uploaded.

## Layout

```
shared/astro.ts         Astro config shared by both sites
shared/styles/          design tokens, reset and base styles
shared/layouts/         page shell (head, header, footer)
shared/components/      UI used by both sites
sites/urchin/           urchin.gg: pages, OpenAPI docs and the replay viewer
sites/starfish/         urchin.gg/starfish: pages and plugin docs
sites/*/public/         each site's logos and static files
```
