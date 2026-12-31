import type { ReplayInfo, ReplayPlayer } from "../viewer/pkg/replay_viewer.js";
import { readEvents, type GameEvent } from "./events";
import { denick, type Nick } from "./nicks";
import type { SourceLink } from "./link";
import { activeTags, labelled, type Tag } from "./tags";
import { teamDyed, type Team } from "./teams";

export interface Player extends ReplayPlayer {
  team: Team;
  nick?: Nick;
  tags: Tag[];
  suspect: boolean;
}

export interface Match {
  info: ReplayInfo;
  recorded: boolean;
  players: Player[];
  roster: Player[];
  events: GameEvent[];
  bedWars: boolean;
}

export type PlayerState = "alive" | "dead" | "out";

const isIdentified = ({ nick }: { nick?: Nick }) =>
  !nick || nick.realName !== null;

export const readMatch = async (
  info: ReplayInfo,
  nickSkins: Set<string>,
  link?: SourceLink,
  suspect?: string,
): Promise<Match> => {
  const named = info.players.map((player) => ({
    ...player,
    ...denick(player, nickSkins),
    team: teamDyed(player.teamColor),
  }));
  const tags = await activeTags(link);
  const players = named.map((player) => ({
    ...player,
    tags: isIdentified(player) ? labelled(tags[player.uuid]) : [],
    suspect: isIdentified(player) && player.uuid === suspect,
  }));
  const events = readEvents(info.chat, info.bridges, players);
  return {
    info,
    recorded: link !== undefined,
    players,
    roster: players.toSorted(
      (a, b) =>
        a.team.order - b.team.order || a.username.localeCompare(b.username),
    ),
    events,
    bedWars:
      events.some(({ kind }) => kind === "bed") ||
      /bed ?wars/i.test(info.game ?? ""),
  };
};

export const isOut = (match: Match, player: Player, time: number) =>
  match.events.some(
    (event) =>
      event.kind === "final" && event.victim === player && event.t <= time,
  );

export const stateOf = (
  match: Match,
  player: Player,
  presence: Uint8Array,
  time: number,
): PlayerState =>
  isOut(match, player, time)
    ? "out"
    : presence[player.index]
      ? "alive"
      : "dead";

export const successorOf = (
  match: Match,
  player: Player,
  presence: Uint8Array,
  time: number,
) => {
  const final = match.events.findLast(
    (event) =>
      event.kind === "final" && event.victim === player && event.t <= time,
  );
  const killer = final?.kind === "final" ? final.actor : undefined;
  const teammates = match.roster.filter(({ team }) => team === player.team);
  const from = match.roster.indexOf(player);
  const following = [
    ...match.roster.slice(from + 1),
    ...match.roster.slice(0, from),
  ];
  return [killer, ...teammates, ...following].find(
    (candidate) =>
      candidate &&
      candidate !== player &&
      stateOf(match, candidate, presence, time) === "alive",
  );
};
