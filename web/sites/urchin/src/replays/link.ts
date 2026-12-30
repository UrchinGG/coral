import type { Camera } from "../viewer/pkg/replay_viewer.js";
import { CAMERAS } from "./cameras";

const UUID = /^[0-9a-f]{32}$/;

const params = new URLSearchParams(location.search);

export const requested = {
  id: params.get("id"),
  time: params.has("time") ? Number(params.get("time")) || 0 : undefined,
  camera: CAMERAS.find(({ id }) => id === params.get("camera"))?.id,
  player: params.has("player") ? Number(params.get("player")) : undefined,
  chat: params.get("chat") === "1",
  autoplay: params.get("autoplay") === "1",
  webGl: params.get("renderer") === "webgl",
  marks: (params.get("t") ?? "")
    .split(",")
    .filter(Boolean)
    .map((seconds) => Number(seconds) * 1000)
    .filter(Number.isFinite),
  suspect: params
    .get("suspect")
    ?.replaceAll("-", "")
    .toLowerCase()
    .match(UUID)?.[0],
};

const pageUrl = () => new URL(location.pathname, location.href);

export type SourceLink = Record<string, string>;

const linked = (link?: SourceLink) => {
  const url = pageUrl();
  if (!link) return url;
  for (const [name, value] of Object.entries(link)) {
    url.searchParams.set(name, value);
  }
  if (requested.suspect) url.searchParams.set("suspect", requested.suspect);
  if (requested.marks.length) {
    url.searchParams.set("t", requested.marks.map((ms) => ms / 1000).join(","));
  }
  return url;
};

export const keepSource = (link?: SourceLink) =>
  history.replaceState(null, "", linked(link));

export const momentLink = (
  link: SourceLink,
  time: number,
  camera: Camera,
  player?: number,
) => {
  const url = linked(link);
  url.searchParams.set("time", String(Math.round(time / 100) * 100));
  if (camera !== "map") url.searchParams.set("camera", camera);
  if (player !== undefined) url.searchParams.set("player", String(player));
  return url.href;
};
