import { account } from "@shared/account";
import { h } from "./dom";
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

export const activeTags = async (uuids: string[]) => {
  const tags: Record<string, Tag[]> = {};
  if (!uuids.length || !(await account())) return tags;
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

export const marks = ({ tags, suspect }: Marked) => [
  ...tags.map(tagLabel),
  ...(suspect ? [h("span", { className: "nick", textContent: SUSPECT })] : []),
];

const tagLabel = (tag: Tag) => {
  const { icon, code } = LABELS[tag.tag_type];
  const label = h(
    "span",
    {},
    " ",
    colored("[", COLORS[8]),
    colored(icon, COLORS[code]),
    colored("]", COLORS[8]),
  );
  const added = new Date(tag.added_on).toLocaleDateString();
  label.dataset.tip = `${tag.name}: ${tag.reason} (added ${added})`;
  return label;
};
