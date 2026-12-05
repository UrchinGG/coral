#!/bin/sh
set -eu

USAGE="usage: MULLVAD_ACCOUNT=<account number> register.sh <config-dir> [entry-server-or-country]"
API="https://api.mullvad.net"
SOCKS_RANGE="10.64.0.0/10"
WIREGUARD_PORT=51820
IMAGE="coral-mullvad"

directory="${1:?$USAGE}"
entry_choice="${2:-us}"
account="${MULLVAD_ACCOUNT:?$USAGE}"
key="$directory/private.key"
config="$directory/wg0.conf"

umask 077
mkdir -p "$directory"
docker build -q -t "$IMAGE" "$(dirname "$0")" >/dev/null
[ -s "$key" ] || docker run --rm "$IMAGE" wg genkey >"$key"
public_key="$(docker run --rm -i "$IMAGE" wg pubkey <"$key")"

addresses="$(curl -fsS "$API/wg/" -d account="$account" --data-urlencode pubkey="$public_key")"
address="${addresses%%,*}"
case "$address" in
    10.*/32) ;;
    *) echo "Mullvad did not hand out an address: $addresses" >&2; exit 1 ;;
esac

entry="$(curl -fsS "$API/www/relays/wireguard/" | python3 -c '
import json, sys
relays = [relay for relay in json.load(sys.stdin) if relay["active"] and sys.argv[1] in (relay["hostname"], relay["country_code"])]
if not relays:
    sys.exit("no active Mullvad server matches that name or country")
relay = sorted(relays, key=lambda relay: (not relay["owned"], relay["hostname"]))[0]
print(relay["hostname"], relay["pubkey"], relay["ipv4_addr_in"])
' "$entry_choice")"
set -- $entry

cat >"$config" <<CONFIG
[Interface]
PrivateKey = $(cat "$key")
Address = $address

[Peer]
PublicKey = $2
AllowedIPs = $SOCKS_RANGE
Endpoint = $3:$WIREGUARD_PORT
PersistentKeepalive = 25
CONFIG

echo "Registered this device with Mullvad as $address, entering at $1."
echo "Wrote $config"
