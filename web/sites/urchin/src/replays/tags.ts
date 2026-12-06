import { $, h } from "./dom";
import { colored } from "./mctext";

export interface Tag {
  tag_type: string;
  name: string;
  reason: string;
  added_on: number;
}

interface Marked {
  tags: Tag[];
  suspect: boolean;
}

const MAX_UUIDS_PER_REQUEST = 100;
const COLORS = {
  "5": "#aa00aa",
  "6": "#ffaa00",
  "7": "#aaaaaa",
  "8": "#555555",
  c: "#ff5555",
  f: "#ffffff",
};
const LABELS: Record<string, { icon: string; code: keyof typeof COLORS }> = {
  sniper: { icon: "S", code: "c" },
  blatant_cheater: { icon: "BC", code: "6" },
  closet_cheater: { icon: "CC", code: "6" },
  confirmed_cheater: { icon: "CCC", code: "5" },
  replays_needed: { icon: "RN", code: "7" },
  caution: { icon: "C", code: "7" },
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
const ago = new Intl.RelativeTimeFormat("en");

export const activeTags = async (uuids: string[]) => {
  const tags: Record<string, Tag[]> = {};
  if (!uuids.length) return tags;
  try {
    for (let from = 0; from < uuids.length; from += MAX_UUIDS_PER_REQUEST) {
      const response = await fetch("/me/replays/tags", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          uuids: uuids.slice(from, from + MAX_UUIDS_PER_REQUEST),
        }),
      });
      if (!response.ok) throw new Error(`Tags: ${response.status}`);
      Object.assign(tags, await response.json());
    }
  } catch (error) {
    console.warn(error);
  }
  return tags;
};

export const labelled = (tags: Tag[] = []) =>
  tags.filter(({ tag_type }) => tag_type in LABELS);

export const nameSuffix = ({ tags, suspect }: Marked) =>
  tags
    .map(({ tag_type }) => LABELS[tag_type])
    .map(({ icon, code }) => ` §8[§${code}${icon}§8]`)
    .join("") + (suspect ? ` §c${SUSPECT.trim()}` : "");

export const markNames = ({ tags, suspect }: Marked) =>
  [...tags.map(({ name }) => name), ...(suspect ? ["suspect"] : [])]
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
  line(...badge(tag), colored(` ${tag.name}`, COLORS.f)),
  line(colored("> ", COLORS[8]), colored(tag.reason || "No reason", COLORS[7])),
  line(colored(`- Added ${added(tag.added_on)}`, COLORS[8])),
];

const added = (at: number) => {
  const age = Date.now() - at;
  const [unit, ms] = AGES.find(([, ms]) => age >= ms) ?? [];
  return unit && ms ? ago.format(-Math.floor(age / ms), unit) : "just now";
};

const tagLabel = (tag: Tag) => h("span", {}, " ", ...badge(tag));
