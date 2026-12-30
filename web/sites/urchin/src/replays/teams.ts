import { TEAM_COLORS, type TeamName } from "@shared/teams";

export interface Team {
  name: string;
  color: string;
  order: number;
  known: boolean;
}

const DYES: Record<TeamName, string[]> = {
  Red: ["#ff0000", "#ff5555", "#aa0000"],
  Blue: ["#0000ff", "#5555ff", "#0000aa"],
  Green: ["#48cc18", "#55ff55", "#00aa00", "#008000"],
  Yellow: ["#ffff00", "#ffff55"],
  Aqua: ["#00ffff", "#55ffff", "#00aaaa"],
  White: ["#ffffff"],
  Pink: ["#ef83a4", "#ff55ff", "#aa00aa", "#800080"],
  Gray: ["#808080", "#555555", "#aaaaaa"],
};

const TEAMS = (Object.keys(TEAM_COLORS) as TeamName[]).map((name, order) => ({
  team: { name, color: TEAM_COLORS[name], order, known: true },
  dyes: DYES[name],
}));

export const teamDyed = (color: string): Team =>
  TEAMS.find(({ dyes }) => dyes.includes(color))?.team ?? {
    name: "Other",
    color,
    order: TEAMS.length,
    known: false,
  };

export const teamNamed = (name: string): Team =>
  TEAMS.find(({ team }) => team.name === name)?.team ?? {
    name,
    color: "#ffffff",
    order: TEAMS.length,
    known: false,
  };
