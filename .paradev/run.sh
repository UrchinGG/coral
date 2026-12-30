#!/usr/bin/env bash
# Starts urchin.gg and Starfish on the first free pair of ports from 4321, so parallel
# workspaces don't collide, and points Starfish's links at the local urchin.gg.
set -euo pipefail
cd "$(dirname "$0")/../web"

# Astro listens on localhost, which can be ::1 alone, so probe both stacks.
port_in_use() { { : >"/dev/tcp/127.0.0.1/$1" || : >"/dev/tcp/::1/$1"; } 2>/dev/null; }

urchin_port=4321
while port_in_use "$urchin_port" || port_in_use $((urchin_port + 1)); do
  urchin_port=$((urchin_port + 2))
done
starfish_port=$((urchin_port + 1))

# Only download links use STARFISH_URL, and the local site doesn't serve them.
export URCHIN_URL="http://localhost:$urchin_port" STARFISH_URL="https://starfish.urchin.gg"
trap 'kill $(jobs -p) 2>/dev/null' EXIT
# npm 12 runs scripts in their own session and orphans them on stop, so call astro
# directly. --ignore-lock stops Astro 7 from detaching itself when an agent runs this.
astro=node_modules/.bin/astro
"$astro" dev --root sites/urchin --port "$urchin_port" --ignore-lock &
"$astro" dev --root sites/starfish --port "$starfish_port" --ignore-lock &
wait -n
