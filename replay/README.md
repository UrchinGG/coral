# replay

The Urchin replay viewer: a Rust engine that decodes Minecraft 1.8.9 recordings in the
browser and renders them with wgpu (WebGPU, with a WebGL2 fallback). The page around it
lives in `web/sites/urchin/src/pages/replays/`.

This is its own Cargo workspace, so its wasm build and dependencies stay separate from
the coral services.

## Crates

```
crates/replay-file      opens .mcpr (ReplayMod) and URP1 archives into packets
crates/replay-protocol  decodes protocol-47 clientbound packets
crates/replay-model     turns packets into one immutable Replay (clock, world, players, events)
crates/replay-assets    baked asset tables: items, entity atlas, glyphs, and their binary codec
crates/replay-world     block models, seekable world state and the mesher
crates/replay-sim       player motion, swing timing, limb poses, particles and sound scheduling
crates/replay-render    the wgpu renderer
crates/replay-viewer    the wasm-bindgen API used by the page
recorder                the bot that records Hypixel replays: a protocol-47 client, sign-in and the replay flow
xtask                   developer commands: inspect, mesh, bake-assets, bake-sounds
```

## Commands

Run these from `replay/`:

- `cargo run -p xtask -- inspect <file>` prints what the model reads from a recording
- `cargo run --release -p xtask -- mesh <file> <assets-dir>` meshes the map and times it
- `cargo run -p xtask -- bake-assets <out-dir>` bakes textures and model tables from `assets-src/`, each with a gzipped `.gz` copy
- `cargo run -p xtask -- bake-sounds <out-dir>` downloads the 1.8.9 sounds from Mojang into `<out-dir>/sounds/`

`npm run build:viewer` in `web/` builds the wasm into `sites/urchin/src/viewer/pkg`.

`assets-src/` holds the 1.8 textures and tables from the `minecraft-assets` and
`minecraft-data` npm packages and the mctext fonts. It is not committed. Its baked output
is, in `web/sites/urchin/public/replay-assets`, so bake into that folder to change what
the site serves.

## Recorder service

`replay-recorder serve` keeps one bot per account in `recorder_accounts`, parked in Hypixel's Limbo, and
runs the Microsoft sign-ins the admin dashboard asks for. It is built on its own, from the repository
root, because it depends on `crates/database`:

```bash
docker build -f replay/recorder/Dockerfile -t coral-recorder .
```

It reads `DATABASE_URL`, `CORAL_API_URL` and `INTERNAL_API_KEY` (to look up an account's Hypixel level
and rank), and `RECORDER_TOKEN_KEY`, 64 hex characters that encrypt the stored sign-ins
(`openssl rand -hex 32`). Losing that key means every account signs in again.

It records the replays queued in `replay_recordings`, which it fills from published tag reviews and which
the API (`POST /v3/replays`) and the admin dashboard add to, and writes each one to
`$RECORDINGS_DIR/<replay id>.mcpr` (`/recordings` by default). `GET /v3/replays/{id}/download` serves
those files, so coral-api mounts the same volume read-only.

A recording is watched at `urchin.gg/replays?id=<replay id>`. Recordings from tag reviews are public; the
others are private to staff, their requester and holders of the keyed link in `watch_url`, until made public.

After each recording the service reads the file back and stores a summary of the game: its map, mode, time,
players and their kills, and the beds and final kills. Staff search those at `urchin.gg/dashboard/urchin/replays`
and in the viewer's Library; anyone else signed in finds the replays they submitted there. On start it also summarizes recordings that have none. To summarize everything
again after changing what is read, add a migration that sets `summarized_at` to `NULL`.
