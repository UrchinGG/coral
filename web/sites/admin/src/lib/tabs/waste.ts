import { load } from "@/lib/api";
import { el, pressable } from "@/lib/dom";
import {
  filterBar,
  rangeStart,
  type FilterState,
  type Pick,
} from "@/lib/filterbar";
import { FORMATS } from "@/lib/format";
import type { Labels } from "@/lib/members";
import { pager, type CursorPage } from "@/lib/pager";
import { methodBadge, viaBadge, viaLabel, VIA_KINDS } from "@/lib/requests";
import { ago, moment } from "@/lib/time";

interface Block {
  blocked_at: string;
  until: string;
}

interface Client {
  method: string | null;
  route: string | null;
  key_kind: string | null;
  user_agent: string | null;
  requests: number;
  failed: number;
  since_block: number | null;
  last_seen: string;
}

interface Call {
  ts: string;
  method: string | null;
  route: string | null;
  path: string | null;
  query: string | null;
  status: number | null;
  outcome_status: number | null;
  key_kind: string | null;
  user_agent: string | null;
  latency_ms: number | null;
  headers: Record<string, string>;
  hidden_headers: string[];
  body: string | null;
  body_bytes: number | null;
}

interface CallPage {
  block: Block | null;
  retention_days: number;
  clients: Client[] | null;
  clients_sampled_from: number | null;
  items: Call[];
  next_cursor: string | null;
  scanned_to: string | null;
}

const NO_LABELS: Labels = { discord: {}, minecraft: {} };
const NO_AGENT = "";
const CLIENTS_SHOWN = 8;
const RANGES: [string, string][] = [
  ["24h", "24 h"],
  ["7d", "7 d"],
  ["all", "14 d"],
];
const STATUS_CLASSES: Pick[] = [
  { value: "2xx", label: "2xx" },
  { value: "4xx", label: "4xx" },
  { value: "rate_limited", label: "Rate limited" },
  { value: "5xx", label: "5xx" },
];

const DATE_KEYS = ["from", "to"];

function parseDate(raw: string): Pick | null {
  const at = new Date(raw);
  if (Number.isNaN(at.getTime())) return null;
  const value = at.toISOString();
  return { value, label: moment(value) };
}

const agentLabel = (agent: string | null) => agent || "No user agent";

const callTarget = (call: Call) =>
  call.query ? `${call.path ?? ""}?${call.query}` : (call.path ?? "");

function statusBadge(status: number | null) {
  if (status === null)
    return el("span", { className: "dim", textContent: "—" });
  const tone =
    status >= 500
      ? "s5xx"
      : status === 429
        ? "s429"
        : status >= 400
          ? "s4xx"
          : "s2xx";
  return el("span", {
    className: `status ${tone}`,
    textContent: String(status),
  });
}

const clip = (text: string, className = "") =>
  el("span", { className, title: text, textContent: text });

export function wasteTab(id: string) {
  const routes = new Map<string, Pick>();
  const methods = new Map<string, Pick>();
  const agents = new Map<string, Pick>();
  const state: FilterState = { q: "", picks: {}, range: "all" };
  const summary = el("p", { className: "muted", textContent: "Loading…" });
  const windows = el("div", { className: "seg", hidden: true });
  windows.setAttribute("role", "group");
  windows.setAttribute("aria-label", "Requests around the block");
  const clients = el("div", { className: "table" });
  const calls = el("div", { className: "table" });
  let generation = 0;
  let lastRange = state.range;
  let lastDates = "";

  const datesOf = () =>
    DATE_KEYS.map((key) => state.picks[key]?.value ?? "").join("|");

  function reconcile() {
    const dates = datesOf();
    if (state.range !== lastRange && dates === lastDates)
      DATE_KEYS.forEach((key) => delete state.picks[key]);
    else if (dates !== lastDates && (state.picks.from || state.picks.to))
      state.range = "all";
    lastRange = state.range;
    lastDates = datesOf();
    bar.render();
  }

  function aroundBlock(block: Block) {
    const at = {
      value: block.blocked_at,
      label: `${moment(block.blocked_at)} (block)`,
    };
    const choices: [string, string, () => void][] = [
      [
        "all",
        "Both sides",
        () => DATE_KEYS.forEach((key) => delete state.picks[key]),
      ],
      [
        "before",
        "Before block",
        () => {
          delete state.picks.from;
          state.picks.to = at;
        },
      ],
      [
        "since",
        "Since block",
        () => {
          delete state.picks.to;
          state.picks.from = at;
        },
      ],
    ];
    const chosen =
      !state.picks.from && !state.picks.to
        ? "all"
        : state.picks.to?.value === block.blocked_at && !state.picks.from
          ? "before"
          : state.picks.from?.value === block.blocked_at && !state.picks.to
            ? "since"
            : null;
    windows.hidden = false;
    windows.replaceChildren(
      ...choices.map(([key, label, apply]) => {
        const button = el("button", {
          type: "button",
          textContent: label,
          className: key === chosen ? "on" : "",
        });
        button.setAttribute("aria-pressed", String(key === chosen));
        button.addEventListener("click", () => {
          apply();
          show();
        });
        return button;
      }),
    );
  }

  const remember = (client: Client) => {
    if (client.route)
      routes.set(client.route, { value: client.route, label: client.route });
    if (client.method)
      methods.set(client.method, {
        value: client.method,
        label: client.method,
      });
    const agent = client.user_agent ?? NO_AGENT;
    agents.set(agent, { value: agent, label: agentLabel(client.user_agent) });
  };

  const narrowTo = (client: Client) => {
    if (client.route)
      state.picks.route = { value: client.route, label: client.route };
    if (client.method)
      state.picks.method = { value: client.method, label: client.method };
    state.picks.agent = {
      value: client.user_agent ?? NO_AGENT,
      label: agentLabel(client.user_agent),
    };
    bar.render();
    show();
  };

  const firstPage = (page: CallPage) => {
    summary.className = "muted";
    summary.textContent = summaryText(page);
    if (page.block) aroundBlock(page.block);
    else windows.hidden = true;
    page.clients!.forEach(remember);
    const to = state.picks.to && Date.parse(state.picks.to.value);
    const sinceBlock =
      page.block !== null && !(to && to <= Date.parse(page.block.blocked_at));
    clients.replaceChildren(
      ...clientTable(page.clients!, sinceBlock, narrowTo),
    );
  };

  function show() {
    reconcile();
    const current = ++generation;
    const query = new URLSearchParams(
      Object.entries(state.picks).map(([key, pick]) => [key, pick.value]),
    );
    const from = rangeStart(state.range);
    if (from && !state.picks.from) query.set("from", from);
    if (state.q) query.set("q", state.q);
    const path = `/accounts/${encodeURIComponent(id)}/waste-requests?${query}`;
    clients.replaceChildren(
      el("p", { className: "muted table-note", textContent: "Loading…" }),
    );
    const fetchPage = async (
      cursor: string | null,
    ): Promise<CursorPage<Call>> => {
      const page = await load<CallPage>(
        cursor ? `${path}&cursor=${encodeURIComponent(cursor)}` : path,
      ).catch((error: Error) => {
        if (!cursor && current === generation)
          clients.replaceChildren(
            el("p", {
              className: "bad table-note",
              textContent: error.message,
            }),
          );
        throw error;
      });
      if (page.clients && current === generation) firstPage(page);
      return {
        items: page.items,
        next_cursor: page.next_cursor,
        labels: NO_LABELS,
        note: page.scanned_to
          ? `Searched back to ${moment(page.scanned_to)} so far. Load more to search further.`
          : undefined,
      };
    };
    calls.replaceChildren(
      callHead(),
      pager<Call>(fetchPage, callRow, "No requests match."),
    );
  }

  const bar = filterBar({
    placeholder: "Search paths, queries and user agents",
    state,
    ranges: RANGES,
    fields: [
      { key: "route", label: "Endpoint", values: () => [...routes.values()] },
      { key: "method", label: "Method", values: () => [...methods.values()] },
      { key: "class", label: "Status", values: () => STATUS_CLASSES },
      {
        key: "key_kind",
        label: "Via",
        values: () =>
          VIA_KINDS.map((kind) => ({ value: kind, label: viaLabel(kind) })),
      },
      { key: "agent", label: "User agent", values: () => [...agents.values()] },
      { key: "from", label: "From", input: "datetime-local", parse: parseDate },
      { key: "to", label: "To", input: "datetime-local", parse: parseDate },
    ],
    onChange: show,
  });
  show();

  return el(
    "div",
    { className: "stack waste-tab" },
    el("div", { className: "waste-summary" }, summary, windows),
    bar.element,
    el("h2", {
      className: "group-title",
      textContent: "Endpoints and User Agents",
    }),
    clients,
    el("h2", {
      className: "group-title",
      textContent: "Requests, Newest First",
    }),
    calls,
  );
}

function summaryText(page: CallPage) {
  const sampled = page.clients_sampled_from
    ? ` Endpoints and user agents cover the latest ${FORMATS.number(page.clients_sampled_from)} requests.`
    : "";
  const kept = `Requests are kept for ${page.retention_days} days, with keys, tokens, passwords, cookies and IP addresses taken out.${sampled}`;
  if (!page.block) return `Not blocked for wasting Hypixel calls. ${kept}`;
  return (
    `Blocked for wasting Hypixel calls since ${moment(page.block.blocked_at)}, ` +
    `until ${moment(page.block.until)}. ${kept}`
  );
}

function clientTable(
  clients: Client[],
  blocked: boolean,
  pick: (client: Client) => void,
) {
  const variant = blocked ? "waste-client blocked" : "waste-client";
  const head = el(
    "div",
    { className: `table-row head ${variant}` },
    ...[
      "Endpoint",
      "Via",
      "User agent",
      "Requests",
      "Failed",
      ...(blocked ? ["Since block"] : []),
      "Last seen",
    ].map((text) =>
      el("span", {
        className: ["Requests", "Failed", "Since block"].includes(text)
          ? "num"
          : "",
        textContent: text,
      }),
    ),
  );
  if (!clients.length)
    return [
      head,
      el("p", {
        className: "muted table-note",
        textContent: "No requests match.",
      }),
    ];
  const rows = clients.map((client) => {
    const line = el(
      "button",
      { type: "button", className: `table-row ${variant}` },
      el(
        "span",
        { className: "route" },
        ...(client.method ? [methodBadge(client.method)] : []),
        clip(client.route ?? "Unknown route", "mono target"),
      ),
      el("span", {}, client.key_kind ? viaBadge(client.key_kind) : "—"),
      clip(agentLabel(client.user_agent), "mono dim"),
      el("span", {
        className: "num",
        textContent: FORMATS.number(client.requests),
      }),
      el("span", {
        className: `num ${client.failed ? "bad" : "dim"}`,
        textContent: FORMATS.number(client.failed),
      }),
      ...(blocked
        ? [
            el("span", {
              className: "num",
              textContent: FORMATS.number(client.since_block ?? 0),
            }),
          ]
        : []),
      el("span", { className: "dim", textContent: ago(client.last_seen) }),
    );
    line.title = "Show only these requests";
    line.addEventListener("click", () => pick(client));
    return line;
  });
  if (rows.length <= CLIENTS_SHOWN) return [head, ...rows];
  rows.slice(CLIENTS_SHOWN).forEach((line) => (line.hidden = true));
  const more = el("button", {
    type: "button",
    className: "table-more",
    textContent: `Show all ${rows.length}`,
  });
  more.addEventListener("click", () => {
    rows.forEach((line) => (line.hidden = false));
    more.remove();
  });
  return [head, ...rows, more];
}

function callHead() {
  return el(
    "div",
    { className: "table-row request waste-call head" },
    ...["Time", "Request", "Status", "Via", "User agent"].map((text) =>
      el("span", { textContent: text }),
    ),
  );
}

function callRow(call: Call) {
  const status = call.outcome_status ?? call.status;
  const target = callTarget(call);
  const box = el("div", { className: "row-detail", hidden: true });
  const line = el(
    "div",
    { className: "table-row request waste-call" },
    el("span", { className: "dim", textContent: moment(call.ts) }),
    el(
      "span",
      { className: "route" },
      ...(call.method ? [methodBadge(call.method)] : []),
      clip(target, "mono target"),
    ),
    el("span", {}, statusBadge(status)),
    el("span", {}, call.key_kind ? viaBadge(call.key_kind) : "—"),
    clip(agentLabel(call.user_agent), "mono dim"),
  );
  line.setAttribute("aria-expanded", "false");
  pressable(line, () => {
    box.hidden = !box.hidden;
    line.setAttribute("aria-expanded", String(!box.hidden));
    if (!box.hidden && !box.childElementCount) box.append(...callDetail(call));
  });
  return el("div", { className: "request-item" }, line, box);
}

function callDetail(call: Call) {
  const fact = (label: string, value: string, className = "") =>
    el(
      "div",
      { className: "fact" },
      el("span", { className: "label", textContent: label }),
      el("span", { className, textContent: value }),
    );
  const answered =
    call.outcome_status !== null && call.outcome_status !== call.status
      ? `${call.status ?? "—"}, answered as ${call.outcome_status}`
      : String(call.status ?? "—");
  const headers = Object.entries(call.headers).map(
    ([name, value]) => `${name}: ${value}`,
  );
  return [
    el(
      "div",
      { className: "facts" },
      fact("URL", callTarget(call), "mono"),
      fact("Route", call.route ?? "Unmatched", "mono"),
      fact("Time", moment(call.ts)),
      fact("Status", answered),
      fact("Latency", call.latency_ms === null ? "—" : `${call.latency_ms} ms`),
      fact("Via", call.key_kind ? viaLabel(call.key_kind) : "—"),
      fact("User agent", agentLabel(call.user_agent), "mono"),
      ...(call.hidden_headers.length
        ? [fact("Headers taken out", call.hidden_headers.join(", "), "mono")]
        : []),
    ),
    headers.length
      ? el("pre", { className: "code", textContent: headers.join("\n") })
      : el("p", {
          className: "muted",
          textContent: "No headers were kept for this request.",
        }),
    ...(call.body
      ? [el("pre", { className: "code", textContent: call.body })]
      : call.body_bytes
        ? [
            el("p", {
              className: "muted",
              textContent: `The ${FORMATS.bytes(call.body_bytes)} body wasn't kept.`,
            }),
          ]
        : []),
  ];
}
