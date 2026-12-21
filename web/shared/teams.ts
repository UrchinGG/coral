import { palette } from "./minecraft";

export const TEAM_COLORS = {
  Red: palette.c,
  Blue: palette["9"],
  Green: palette.a,
  Yellow: palette.e,
  Aqua: palette.b,
  White: palette.f,
  Pink: palette.d,
  Gray: palette["8"],
};

export type TeamName = keyof typeof TEAM_COLORS;

const READABLE_GRAY = "#8c8c8c";
const ORDER = Object.keys(TEAM_COLORS);

const isTeam = (team: string): team is TeamName => team in TEAM_COLORS;

/** teamTextColor is the team's color for text on a page, where the game's gray is too dark to read. */
export const teamTextColor = (team: string | null) => {
  if (team === "Gray") return READABLE_GRAY;
  return team !== null && isTeam(team) ? TEAM_COLORS[team] : "";
};

export const teamOrder = (team: string | null) =>
  team !== null && isTeam(team) ? ORDER.indexOf(team) : ORDER.length;
