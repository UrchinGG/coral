import { $, h } from "./dom";
import type { SourceLink } from "./link";
import { colored } from "./mctext";

export interface Tag {
  tag_type: string;
  reason: string;
  added_on: number;
  added_by_username?: string;
  expires_at?: number;
}

interface Marked {
  tags: Tag[];
  suspect: boolean;
}

const COLORS = {
  "5": "#aa00aa",
  "6": "#ffaa00",
  "7": "#aaaaaa",
  "8": "#555555",
  c: "#ff5555",
  f: "#ffffff",
};
const LABELS: Record<
  string,
  { name: string; icon: string; code: keyof typeof COLORS }
> = {
  sniper: { name: "Sniper", icon: "S", code: "c" },
  blatant_cheater: { name: "Blatant Cheater", icon: "BC", code: "6" },
  closet_cheater: { name: "Closet Cheater", icon: "CC", code: "6" },
  confirmed_cheater: { name: "Confirmed Cheater", icon: "CCC", code: "5" },
  replays_needed: { name: "Replays Needed", icon: "RN", code: "7" },
  caution: { name: "Caution", icon: "C", code: "7" },
};
const SUSPECT = " [SUSPECT]";
const TIP_TITLE = "Urchin Blacklist Tags";
const TIP_OFFSET_PX = 14;
const TIP_MARGIN_PX = 8;
const AGES: [Intl.RelativeTimeFormatUnit, number][] = [
  ["year", 31536000000],
  ["month", 2592000000],
  ["day", 86400000],
  ["hour", 3600000],
  ["minute", 60000],
];
const timing = new Intl.RelativeTimeFormat("en");

export const activeTags = async (link?: SourceLink) => {
  if (!link) return {};
  const access = link.key ? `?key=${encodeURIComponent(link.key)}` : "";
  try {
    const response = await fetch(
      `/me/replays/${encodeURIComponent(link.id)}/tags${access}`,
    );
    if (!response.ok) throw new Error(`Tags: ${response.status}`);
    return (await response.json()) as Record<string, Tag[]>;
  } catch (error) {
    console.warn(error);
    return {};
  }
};

export const labelled = (tags: Tag[] = []) =>
  tags.filter(({ tag_type }) => tag_type in LABELS);

export const nameSuffix = ({ tags, suspect }: Marked) =>
  tags
    .map(({ tag_type }) => LABELS[tag_type])
    .map(({ icon, code }) => ` §8[§${code}${icon}§8]`)
    .join("") + (suspect ? ` §c${SUSPECT.trim()}` : "");

export const markNames = ({ tags, suspect }: Marked) =>
  [
    ...tags.map(({ tag_type }) => LABELS[tag_type].name),
    ...(suspect ? ["suspect"] : []),
  ]
    .map((mark) => `, ${mark}`)
    .join("");

export const marks = ({ tags, suspect }: Marked) => {
  const labels = h("span", {}, ...tags.map(tagLabel));
  labels.addEventListener("pointermove", ({ clientX, clientY }) =>
    showTagTip(tags, clientX, clientY),
  );
  labels.addEventListener("pointerleave", hideTagTip);
  return [
    labels,
    ...(suspect
      ? [h("span", { className: "nick", textContent: SUSPECT })]
      : []),
  ];
};

export const showTagTip = (tags: Tag[], x: number, y: number) => {
  const tip = $("#tag-tip");
  tip.replaceChildren(
    line(colored(TIP_TITLE, COLORS[5])),
    h("hr"),
    ...tags.flatMap((tag, index) => [
      ...(index ? [h("div", { className: "gap" })] : []),
      ...details(tag),
    ]),
    h("hr"),
  );
  tip.hidden = false;
  const fits = (at: number, size: number, room: number) =>
    Math.max(
      TIP_MARGIN_PX,
      Math.min(at + TIP_OFFSET_PX, room - size - TIP_MARGIN_PX),
    );
  tip.style.translate = `${fits(x, tip.offsetWidth, innerWidth)}px ${fits(y, tip.offsetHeight, innerHeight)}px`;
};

export const hideTagTip = () => {
  $("#tag-tip").hidden = true;
};

const line = (...parts: (Node | string)[]) => h("div", {}, ...parts);

const badge = ({ tag_type }: Tag) => {
  const { icon, code } = LABELS[tag_type];
  return [
    colored("[", COLORS[8]),
    colored(icon, COLORS[code]),
    colored("]", COLORS[8]),
  ];
};

const details = (tag: Tag) => [
  line(...badge(tag), colored(` ${LABELS[tag.tag_type].name}`, COLORS.f)),
  line(colored("> ", COLORS[8]), colored(tag.reason || "No reason", COLORS[7])),
  line(
    colored("- Added ", COLORS[8]),
    ...author(tag),
    colored(relative(tag.added_on) ?? "just now", COLORS[8]),
  ),
  ...(tag.expires_at ? [line(colored(expiry(tag.expires_at), COLORS[8]))] : []),
];

const author = ({ added_by_username }: Tag) =>
  added_by_username
    ? [colored("by ", COLORS[8]), colored(`@${added_by_username} `, COLORS[7])]
    : [];

const expiry = (at: number) =>
  at <= Date.now()
    ? "- Expired"
    : `- Expires ${relative(at) ?? "in under a minute"}`;

export const relative = (at: number) => {
  const away = at - Date.now();
  const [unit, ms] = AGES.find(([, ms]) => Math.abs(away) >= ms) ?? [];
  return unit && ms ? timing.format(Math.trunc(away / ms), unit) : undefined;
};

const tagLabel = (tag: Tag) => h("span", {}, " ", ...badge(tag));
