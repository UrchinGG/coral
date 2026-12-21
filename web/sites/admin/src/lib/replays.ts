import { teamOrder, teamTextColor } from "@shared/teams";

import { call } from "@/lib/api";
import { el } from "@/lib/dom";
import { FORMATS, MISSING, titleCase } from "@/lib/format";
import type { Labels } from "@/lib/members";
import { head } from "@/lib/minecraft";
import { refLink } from "@/lib/refs";
import { tagPill } from "@/lib/tags";
import { ago, moment } from "@/lib/time";

export interface TagLabel {
  tag_type: string;
  display_name: string;
}

interface ReplayPlayer {
  uuid: string;
  username: string | null;
  team: string | null;
  real_name: string | null;
  unidentified: boolean;
  kills: number;
  finals: number;
  beds: number;
  tags: TagLabel[];
}

type ReplayMoment = { at_ms: number; by: string | null } & (
  { kind: "bed"; team: string } | { kind: "final"; victim: string }
);

export interface Replay {
  replay_id: string;
  /** Only given to staff. */
  requested_by: string | null;
  reviewed: boolean;
  public: boolean;
  watch_url: string;
  state: "queued" | "recording" | "ready" | "failed";
  state_detail: string;
  game: string | null;
  mode: string | null;
  map: string | null;
  played_at: string;
  duration_ms: number | null;
  size_bytes: number | null;
  players: ReplayPlayer[];
  moments: ReplayMoment[];
}

/** Urchin's own services request replays under this ID. */
export const URCHIN = "0";

const HEAD_PIXELS = 18;
const LEAD_MS = 3000;
const COPIED_MS = 1500;
const UNKNOWN_NAME = "Unknown";
const OPEN_QUESTION =
  "Let anyone watch this replay? Only staff can make it private again.";
const SCORES = [
  ["K", "Kills", "kills"],
  ["F", "Final kills", "finals"],
  ["B", "Beds broken", "beds"],
] as const;

export const clock = (ms: number) =>
  `${Math.floor(ms / 60_000)}:${String(Math.floor(ms / 1000) % 60).padStart(2, "0")}`;

const text = (content: string, className = "") =>
  el("span", { className, textContent: content });

function inTeamColor(content: string, team: string | null) {
  const name = text(content);
  name.style.color = teamTextColor(team);
  return name;
}

/** How a list shows its replays; only staff get links to players and can make a replay private. */
export interface Shown {
  labels: Labels;
  terms: string[];
  staff: boolean;
}

/** replayEntry is one replay's row, which opens to the match's teams and events. */
export function replayEntry(replay: Replay, shown: Shown) {
  const toggle = el("button", { type: "button", className: "replay-toggle" });
  const access = text("");
  const entry = el("div", { className: "replay" });
  const row = el(
    "div",
    { className: "table-row replay-row" },
    toggle,
    playerNames(replay.players, shown.terms),
    text(
      replay.duration_ms === null ? MISSING : clock(replay.duration_ms),
      "num",
    ),
    Object.assign(text(ago(replay.played_at), "dim"), {
      title: moment(replay.played_at),
    }),
    access,
    replay.state === "ready" ? watchLink(replay) : text(""),
  );
  toggle.append(
    text(title(replay), "strong"),
    text(
      [replay.game, replay.mode].filter(Boolean).join(" ") || replay.replay_id,
      "dim",
    ),
  );

  const showAccess = () => {
    const ready = replay.state === "ready";
    access.textContent = ready
      ? replay.public
        ? "Public"
        : "Private"
      : titleCase(replay.state);
    access.className = replay.state === "failed" ? "bad" : "dim";
  };

  let detail: HTMLElement | undefined;
  const setOpen = (open: boolean) => {
    if (open) detail ??= replayDetail(replay, shown, showAccess);
    if (open) entry.append(detail!);
    else detail?.remove();
    toggle.setAttribute("aria-expanded", String(open));
  };
  row.addEventListener("click", (event) => {
    if ((event.target as Element).closest("a")) return;
    setOpen(toggle.getAttribute("aria-expanded") !== "true");
  });

  showAccess();
  setOpen(false);
  entry.prepend(row);
  return entry;
}

function title({ map, state }: Replay) {
  if (map) return map;
  if (state === "ready") return "Unknown map";
  return state === "failed" ? "Not recorded" : "Not recorded yet";
}

const watchLink = ({ watch_url }: Replay) =>
  el("a", {
    className: "button small",
    href: watch_url,
    target: "_blank",
    rel: "noopener",
    textContent: "Watch",
  });

/** playerNames puts the players searched for first, then the tagged ones, then the rest by team. */
function playerNames(players: ReplayPlayer[], terms: string[]) {
  const searched = ({ username, real_name }: ReplayPlayer) =>
    terms.some((term) =>
      [username, real_name].some((name) =>
        name?.toLowerCase().startsWith(term),
      ),
    );
  const rank = (player: ReplayPlayer) =>
    searched(player) ? 0 : player.tags.length ? 1 : 2;
  const names = players
    .toSorted(
      (a, b) => rank(a) - rank(b) || teamOrder(a.team) - teamOrder(b.team),
    )
    .map((player) => {
      const name = inTeamColor(player.username ?? UNKNOWN_NAME, player.team);
      name.classList.toggle("searched", searched(player));
      const [tag] = player.tags;
      if (tag) {
        name.classList.add("tagged", `tag-${tag.tag_type}`);
        name.title = player.tags.map((tag) => tag.display_name).join(", ");
      }
      return name;
    });
  return el(
    "span",
    { className: "replay-names" },
    ...(players.length ? [text(String(players.length), "dim count")] : []),
    ...names,
  );
}

function replayDetail(replay: Replay, shown: Shown, accessChanged: () => void) {
  const sections = [
    ...(replay.state_detail
      ? [text(replay.state_detail, replay.state === "failed" ? "bad" : "dim")]
      : []),
    ...(replay.players.length
      ? [
          el(
            "div",
            { className: "replay-match" },
            el(
              "div",
              { className: "replay-teams" },
              ...teams(replay.players, shown.staff),
            ),
            timeline(replay),
          ),
        ]
      : []),
  ];
  return el(
    "div",
    { className: "row-detail" },
    ...sections,
    footer(replay, shown, accessChanged),
  );
}

function teams(players: ReplayPlayer[], staff: boolean) {
  const byTeam = Map.groupBy(players, ({ team }) => team);
  return [...byTeam]
    .sort(([a], [b]) => teamOrder(a) - teamOrder(b))
    .map(([team, members]) => {
      const name = inTeamColor(team ?? "Players", team);
      name.classList.add("strong-team");
      return el(
        "section",
        { className: "replay-team" },
        el(
          "div",
          { className: "replay-player replay-team-head" },
          name,
          ...SCORES.map(([short, long]) =>
            Object.assign(text(short, "num dim"), { title: long }),
          ),
        ),
        ...members.map((player) => playerRow(player, staff)),
      );
    });
}

function playerRow(player: ReplayPlayer, staff: boolean) {
  const name = player.username ?? UNKNOWN_NAME;
  const face = player.unidentified
    ? text("?", "face")
    : el("img", {
        className: "face",
        src: head(player.uuid, HEAD_PIXELS * 2),
        alt: "",
        width: HEAD_PIXELS,
        height: HEAD_PIXELS,
        loading: "lazy",
      });
  face.ariaHidden = "true";
  const who = player.unidentified
    ? el("span", {}, name, text(" [NICK]", "dim"))
    : staff
      ? refLink(
          { kind: "player", uuid: player.uuid },
          { discord: {}, minecraft: { [player.uuid]: name } },
        )
      : text(name);
  return el(
    "div",
    { className: "replay-player" },
    el(
      "span",
      { className: "who" },
      face,
      who,
      ...(player.real_name ? [text(`(${player.real_name})`, "dim")] : []),
      ...player.tags.map((tag) => tagPill(tag.tag_type, tag.display_name)),
    ),
    ...SCORES.map(([, , score]) =>
      text(String(player[score]), player[score] ? "num" : "num dim"),
    ),
  );
}

function timeline(replay: Replay) {
  const teamOf = new Map(
    replay.players.map(({ username, team }) => [username, team]),
  );
  const named = (name: string) => inTeamColor(name, teamOf.get(name) ?? null);
  const by = (name: string | null) => (name ? [" by ", named(name)] : []);
  const entries = replay.moments.map((event) =>
    el(
      "li",
      {},
      el("a", {
        href: momentUrl(replay, event.at_ms),
        target: "_blank",
        rel: "noopener",
        textContent: clock(event.at_ms),
        title: "Watch from here",
      }),
      event.kind === "bed"
        ? el(
            "span",
            {},
            inTeamColor(`${event.team} Bed`, event.team),
            " broken",
            ...by(event.by),
          )
        : el("span", {}, named(event.victim), " final killed", ...by(event.by)),
    ),
  );
  return el(
    "section",
    { className: "replay-events" },
    el("h3", {
      className: "group-title",
      textContent: "Beds and Final Kills",
    }),
    entries.length
      ? el("ol", {}, ...entries)
      : text("None in this replay.", "muted"),
  );
}

function momentUrl({ watch_url }: Replay, at: number) {
  const url = new URL(watch_url);
  url.searchParams.set("time", String(Math.max(0, at - LEAD_MS)));
  return url.href;
}

function requester(id: string, labels: Labels) {
  if (id === URCHIN) return "Urchin";
  return refLink({ kind: "account", discord_id: id, member_id: null }, labels);
}

function footer(
  replay: Replay,
  { labels, staff }: Shown,
  accessChanged: () => void,
) {
  const facts = el(
    "div",
    { className: "meta" },
    ...(replay.requested_by === null
      ? []
      : [
          el(
            "span",
            {},
            "Requested by ",
            requester(replay.requested_by, labels),
          ),
        ]),
    ...(replay.reviewed ? [text("Cited in a tag review")] : []),
    ...(replay.size_bytes === null
      ? []
      : [text(FORMATS.bytes(replay.size_bytes))]),
    text(replay.replay_id, "mono"),
  );
  const problem = text("", "bad");
  problem.setAttribute("role", "status");
  const access = el("button", { type: "button", className: "button small" });
  const showAccess = () =>
    (access.textContent = replay.public ? "Make Private" : "Make Public");
  access.addEventListener("click", async () => {
    if (!staff && !confirm(OPEN_QUESTION)) return;
    access.disabled = true;
    problem.textContent = "";
    try {
      const changed = await call<Pick<Replay, "public" | "watch_url">>(
        `/recorder/recordings/${replay.replay_id}/access`,
        "POST",
        { public: !replay.public },
      );
      replay.public = changed.public;
      replay.watch_url = changed.watch_url;
      showAccess();
      if (!staff) access.remove();
      accessChanged();
    } catch (error) {
      problem.textContent = (error as Error).message;
    }
    access.disabled = false;
  });
  showAccess();
  return el(
    "div",
    { className: "replay-foot" },
    facts,
    el(
      "div",
      { className: "actions" },
      problem,
      copyButton("Copy ID", () => replay.replay_id),
      ...(replay.state === "ready"
        ? [copyButton("Copy Link", () => replay.watch_url)]
        : []),
      ...(replay.state === "ready" && (staff || !replay.public)
        ? [access]
        : []),
    ),
  );
}

function copyButton(label: string, value: () => string) {
  const button = el("button", {
    type: "button",
    className: "button small",
    textContent: label,
  });
  button.addEventListener("click", async () => {
    button.textContent = await navigator.clipboard.writeText(value()).then(
      () => "Copied",
      () => "Couldn't copy",
    );
    setTimeout(() => (button.textContent = label), COPIED_MS);
  });
  return button;
}
