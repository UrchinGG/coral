import { el, row } from "@/lib/dom";
import { FORMATS } from "@/lib/format";
import type { Labels } from "@/lib/members";
import { refLink, type Ref } from "@/lib/refs";

export interface ReasonCharges {
  reason: string;
  charges: number;
}

export interface ClientCharges {
  route: string | null;
  user_agent: string | null;
  charges: number;
}

export interface PlayerCharges {
  player: Ref;
  charges: number;
}

export interface Charges {
  days: number;
  total: number;
  reasons: ReasonCharges[];
  clients: ClientCharges[];
  players: PlayerCharges[];
  distinct_players: number;
}

export const NO_CHARGES: Charges = {
  days: 0,
  total: 0,
  reasons: [],
  clients: [],
  players: [],
  distinct_players: 0,
};

export const REASONS: Record<string, string> = {
  lookup: "Lookups",
  refresh: "Background refreshes",
  unknown: "Unknown to Hypixel",
};

export const REASON_NOTES: Record<string, string> = {
  lookup: "a lookup called Hypixel for an offline player that hadn't changed",
  refresh:
    "a lookup started a background refresh of an offline player that hadn't changed",
  unknown: "a background refresh asked Hypixel for a player it doesn't know",
};

const NO_LABELS: Labels = { discord: {}, minecraft: {} };
const SHOWN_PLAYERS = 5;

export function clientText(client: {
  route: string | null;
  user_agent: string | null;
}) {
  return `${client.route ?? "Unknown route"} · ${client.user_agent ?? "No user agent"}`;
}

export function reasonsText(reasons: ReasonCharges[]) {
  return reasons
    .map(
      ({ reason, charges }) =>
        `${REASONS[reason] ?? reason} ${FORMATS.number(charges)}`,
    )
    .join(" · ");
}

export function playersNode(players: PlayerCharges[], limit = SHOWN_PLAYERS) {
  const shown = players.slice(0, limit);
  return el(
    "span",
    {},
    ...shown.flatMap((player, index) => [
      ...(index ? [", "] : []),
      refLink(player.player, NO_LABELS),
      el("span", {
        className: "dim",
        textContent: ` ×${FORMATS.number(player.charges)}`,
      }),
    ]),
  );
}

export function chargeRows(charges: Charges, period: string) {
  if (!charges.total) return [row("Waste charges", `None ${period}`)];
  const top = charges.clients[0];
  return [
    row(
      "Waste charges",
      `${FORMATS.number(charges.total)} ${period}`,
      el("span", {
        className: "dim",
        textContent: reasonsText(charges.reasons),
      }),
    ),
    ...(top
      ? [
          row(
            "Charged client",
            el("span", {
              className: "mono",
              title: clientText(top),
              textContent: clientText(top),
            }),
            el("span", {
              className: "dim",
              textContent: `${FORMATS.number(top.charges)} charges${charges.clients.length > 1 ? `, ${charges.clients.length - 1} other clients` : ""}`,
            }),
          ),
        ]
      : []),
    row(
      "Charged players",
      playersNode(charges.players),
      el("span", {
        className: "dim",
        textContent: `${FORMATS.number(charges.distinct_players)} players in all`,
      }),
    ),
  ];
}
