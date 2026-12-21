import { account } from "@shared/account";
import { teamOrder, teamTextColor } from "@shared/teams";
import { $, clock, h } from "./dom";
import { requested } from "./link";
import { colored } from "./mctext";
import { relative } from "./tags";

interface RecordedPlayer {
  username: string;
  team: string | null;
}

interface RecordedReplay {
  replay_id: string;
  game: string | null;
  mode: string | null;
  map: string | null;
  duration_ms: number | null;
  played_at: string;
  players: RecordedPlayer[];
}

const TYPING_DELAY_MS = 250;

/** bindRecorded lists every recording on Urchin for staff, and for others the ones they submitted. */
export const bindRecorded = async () => {
  const viewer = await account();
  if (!viewer) return;
  const section = $("#recorded");
  if (!viewer.rank) $("#recorded-title").textContent = "Your Replays";
  const search = $<HTMLInputElement>("#recorded-search");
  const status = $("#recorded-status");
  let latest = 0;

  const show = async () => {
    const current = ++latest;
    const query = search.value.trim();
    try {
      const response = await fetch(
        `/me/replays?q=${encodeURIComponent(query)}`,
      );
      if (!response.ok) throw new Error(`Replays: ${response.status}`);
      const replays: RecordedReplay[] = await response.json();
      if (current !== latest) return;
      const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
      $("#recorded-list").replaceChildren(
        ...replays.map((replay) => h("li", {}, entry(replay, terms))),
      );
      status.textContent = replays.length ? "" : "No replay matches.";
      if (viewer.rank || replays.length) section.hidden = false;
    } catch (error) {
      console.warn(error);
      if (current === latest)
        status.textContent = "The replays could not be loaded.";
    }
  };

  let typing: ReturnType<typeof setTimeout>;
  search.addEventListener("input", () => {
    clearTimeout(typing);
    typing = setTimeout(show, TYPING_DELAY_MS);
  });
  section.hidden = !viewer.rank;
  await show();
};

const entry = (replay: RecordedReplay, terms: string[]) => {
  const { replay_id, game, mode, map, duration_ms, played_at } = replay;
  const link = h(
    "a",
    { className: "replay", href: `?id=${replay_id}` },
    h("strong", {
      textContent:
        [map, mode].filter(Boolean).join(" · ") || game || "Unknown game",
    }),
    h("span", {
      textContent: [
        duration_ms === null ? "" : clock(duration_ms),
        relative(Date.parse(played_at)) ?? "just now",
      ]
        .filter(Boolean)
        .join(" · "),
    }),
    h("span", { className: "names" }, ...names(replay.players, terms)),
  );
  if (replay_id === requested.id) link.ariaCurrent = "true";
  return link;
};

const names = (players: RecordedPlayer[], terms: string[]) => {
  const searched = ({ username }: RecordedPlayer) =>
    terms.some((term) => username.toLowerCase().startsWith(term));
  return players
    .toSorted(
      (a, b) =>
        Number(searched(b)) - Number(searched(a)) ||
        teamOrder(a.team) - teamOrder(b.team),
    )
    .flatMap(({ username, team }, index) => [
      ...(index ? [", "] : []),
      colored(username, teamTextColor(team)),
    ]);
};
