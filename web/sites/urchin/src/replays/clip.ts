import { account } from "@shared/account";
import type { Viewer } from "../viewer/pkg/replay_viewer.js";
import { $, clock, h, safely } from "./dom";
import { bridgeSize } from "./events";
import type { Match } from "./match";
import { toast } from "./overlays";

interface Range {
  start: number;
  end: number;
}

const STORAGE_KEY = "replay.clip";
const DEFAULT_MS = 10000;
const SHORTEST_MS = 500;
const LONGEST_MS = 120000;
const NUDGE_MS = 100;
const AROUND_BRIDGE_MS = 1000;
const DISCORD_LIMIT = 10_000_000;
const RATIOS: Record<string, [number, number]> = {
  wide: [16, 9],
  square: [1, 1],
  tall: [9, 16],
};

const OPTIONS = ["shape", "resolution", "fps", "speed", "limit"];
const CHECKS = ["sound", "names"];

const clamp = (value: number, low: number, high: number) =>
  Math.min(Math.max(value, low), high);

const precise = (ms: number) => {
  const tenths = Math.round(ms / 100);
  return `${clock(tenths * 100)}.${tenths % 10}`;
};

const readTime = (text: string) => {
  const time = /^(?:(\d+):)?(\d+(?:\.\d*)?)$/.exec(text.trim());
  return time && (Number(time[1] ?? 0) * 60 + Number(time[2])) * 1000;
};

const megabytes = (bytes: number) => `${(bytes / 1e6).toFixed(1)} MB`;

export const bindClip = (viewer: Viewer, onOpen: () => void) => {
  const view = $<HTMLCanvasElement>("#view");
  const panel = $("#clip");
  const toggle = $("#clip-toggle");
  const form = $<HTMLFormElement>("#clip-form");
  const player = $<HTMLSelectElement>("#clip-player");
  const everyone = $<HTMLInputElement>("#clip-everyone");
  const distance = $<HTMLInputElement>("#clip-distance");
  const auto = $<HTMLInputElement>("#clip-auto");
  const preview = $("#clip-preview");
  const track = $("#clip-range");
  const guide = $("#clip-frame");
  const dialog = $<HTMLDialogElement>("#clip-dialog");
  const video = $<HTMLVideoElement>("#clip-video");
  const download = $<HTMLAnchorElement>("#clip-download");
  const dismiss = $("#clip-dismiss");
  const inputs = {
    start: $<HTMLInputElement>("#clip-start"),
    end: $<HTMLInputElement>("#clip-end"),
  };
  const handles = {
    start: $("#clip-start-handle"),
    end: $("#clip-end-handle"),
  };
  const edges = ["start", "end"] as const;

  let staff = false;
  let match: Match | undefined;
  let range: Range = { start: 0, end: 0 };
  let previewing = false;
  let rendering: AbortController | undefined;

  const isOpen = () => !panel.inert;
  const duration = () => match?.info.durationMs ?? 1;

  const offer = () => {
    toggle.hidden = !staff || !match;
  };

  const setPreviewing = (on: boolean) => {
    previewing = on;
    preview.ariaPressed = String(on);
  };

  const showRange = () => {
    for (const edge of edges) {
      const at = range[edge];
      inputs[edge].value = precise(at);
      track.style.setProperty(`--${edge}`, String(at / duration()));
      handles[edge].ariaValueMin = "0";
      handles[edge].ariaValueMax = String(Math.round(duration()));
      handles[edge].ariaValueNow = String(Math.round(at));
      handles[edge].ariaValueText = precise(at);
    }
    $("#clip-length").textContent =
      `${((range.end - range.start) / 1000).toFixed(1)} s long`;
    for (const button of $("#clip-bridges").children) {
      const { start, end } = (button as HTMLElement).dataset;
      button.ariaPressed = String(
        Number(start) === range.start && Number(end) === range.end,
      );
    }
  };

  const setRange = (start: number, end: number) => {
    range = { start, end };
    showRange();
  };

  /** Moves one end of the clip, taking the other along when they would cross or be too far apart. */
  const moveEdge = (edge: keyof Range, time: number) => {
    const total = duration();
    if (edge === "start") {
      const start = clamp(time, 0, Math.max(total - SHORTEST_MS, 0));
      const end = clamp(range.end, start + SHORTEST_MS, start + LONGEST_MS);
      setRange(start, Math.min(end, total));
    } else {
      const end = clamp(time, Math.min(SHORTEST_MS, total), total);
      const start = clamp(range.start, end - LONGEST_MS, end - SHORTEST_MS);
      setRange(Math.max(start, 0), end);
    }
  };

  const follow = (index: number) => {
    const blocks = viewer.followDistance;
    viewer.follow(index);
    viewer.followDistance = blocks;
  };

  const startPreview = () => {
    viewer.seek(range.start);
    if (!viewer.playing) viewer.toggle();
    setPreviewing(true);
  };

  const showBridges = () => {
    if (!match) return;
    const { players, info } = match;
    const chosen = Number(player.value);
    const shown = info.bridges.filter(
      (bridge) => everyone.checked || bridge.player === chosen,
    );
    $("#clip-bridges").replaceChildren(
      ...shown.map((bridge) => {
        const builder = players[bridge.player];
        const seconds = (bridge.endMs - bridge.startMs) / 1000;
        const start = Math.max(bridge.startMs - AROUND_BRIDGE_MS, 0);
        const end = Math.min(
          bridge.endMs + AROUND_BRIDGE_MS,
          start + LONGEST_MS,
          info.durationMs,
        );
        const name = h("span", {
          className: "mc",
          textContent: builder.username,
        });
        name.style.color = builder.team.color;
        const button = h(
          "button",
          {
            type: "button",
            onclick: () => {
              setRange(start, end);
              if (
                viewer.followed !== bridge.player ||
                (viewer.camera !== "follow" && viewer.camera !== "pov")
              ) {
                follow(bridge.player);
              }
              startPreview();
            },
          },
          h("time", { textContent: clock(bridge.startMs) }),
          name,
          h("span", {
            textContent: `${bridgeSize(bridge)}, ${seconds.toFixed(1)} s`,
          }),
        );
        button.dataset.start = String(start);
        button.dataset.end = String(end);
        return button;
      }),
    );
    const none = $("#clip-no-bridges");
    none.hidden = shown.length > 0;
    none.textContent = info.bridges.length
      ? "This player built no bridges."
      : "Nobody built a bridge in this replay.";
    showRange();
  };

  const option = (name: string) =>
    (form.elements.namedItem(name) as HTMLSelectElement).value;
  const checked = (name: string) =>
    (form.elements.namedItem(name) as HTMLInputElement).checked;

  const size = () => {
    const [across, down] = RATIOS[option("shape")];
    const unit = Number(option("resolution")) / Math.min(across, down);
    return {
      width: Math.round((across * unit) / 2) * 2,
      height: Math.round((down * unit) / 2) * 2,
    };
  };

  const applyOptions = () => {
    const { width, height } = size();
    guide.style.setProperty("--shape", `${width} / ${height}`);
    viewer.nameTags = !isOpen() || checked("names");
  };

  const remember = () =>
    safely(() =>
      localStorage.setItem(
        STORAGE_KEY,
        JSON.stringify(
          Object.fromEntries([
            ...OPTIONS.map((name) => [name, option(name)]),
            ...CHECKS.map((name) => [name, checked(name)]),
          ]),
        ),
      ),
    );

  const recall = () => {
    const saved = safely(() =>
      JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "{}"),
    );
    for (const name of OPTIONS) {
      const select = form.elements.namedItem(name) as HTMLSelectElement;
      if ([...select.options].some(({ value }) => value === saved?.[name])) {
        select.value = saved[name];
      }
    }
    for (const name of CHECKS) {
      if (typeof saved?.[name] === "boolean") {
        (form.elements.namedItem(name) as HTMLInputElement).checked =
          saved[name];
      }
    }
  };

  const setOpen = (open: boolean) => {
    if (open === isOpen()) return;
    if (!open && panel.contains(document.activeElement)) toggle.focus();
    panel.inert = !open;
    toggle.ariaExpanded = String(open);
    track.hidden = guide.hidden = !open;
    setPreviewing(false);
    applyOptions();
    if (!open) return;
    onOpen();
    if (viewer.camera === "map" && viewer.followed !== undefined) {
      follow(viewer.followed);
    }
    if (range.start === range.end) {
      const { time } = viewer;
      setRange(
        clamp(time, 0, Math.max(duration() - DEFAULT_MS, 0)),
        Math.min(Math.max(time, 0) + DEFAULT_MS, duration()),
      );
    }
    update();
  };

  const update = () => {
    if (!isOpen()) return;
    if (previewing && !viewer.playing && viewer.time < range.end) {
      setPreviewing(false);
    }
    if (
      previewing &&
      (viewer.time >= range.end || viewer.time < range.start - 50)
    ) {
      startPreview();
    }
    const { camera, followed } = viewer;
    const following = camera === "follow";
    $("#clip-follow").hidden = !following;
    $("#clip-camera-note").textContent = following
      ? "Drag the view to pick an angle and turn auto camera off."
      : camera === "pov"
        ? "The clip shows what this player sees."
        : "The camera stays where it is now. Switch to Follow or POV below to film the player.";
    const blocks = String(Math.round(viewer.followDistance * 2) / 2);
    if (following && distance.value !== blocks) distance.value = blocks;
    $("#clip-distance-shown").textContent = `${distance.value} blocks`;
    auto.checked = viewer.autoCamera;
    if (followed !== undefined && player.value !== String(followed)) {
      player.value = String(followed);
      showBridges();
    }
  };

  const fileName = (extension: string) => {
    const parts = [
      "urchin",
      match?.info.map,
      viewer.camera === "follow" || viewer.camera === "pov"
        ? match?.players[viewer.followed ?? -1]?.username
        : undefined,
      clock(range.start).replace(":", "m") + "s",
    ];
    return (
      parts
        .filter(Boolean)
        .join("-")
        .replaceAll(/[^\w-]+/g, "_") + extension
    );
  };

  const showDialog = (status: string, detail = "", done = false) => {
    $("#clip-status").textContent = status;
    $("#clip-detail").textContent = detail;
    $("#clip-rendering").hidden = done;
    dismiss.textContent = done ? "Close" : "Cancel";
    dialog.toggleAttribute("data-done", done);
    if (!dialog.open) dialog.showModal();
  };

  const showProgress = (fraction: number) => {
    $<HTMLProgressElement>("#clip-progress").value = fraction;
    $("#clip-percent").textContent = `${Math.floor(fraction * 100)}%`;
  };

  const render = async () => {
    if (rendering || !match) return;
    const job = (rendering = new AbortController());
    const clipped = match;
    const resumeAt = viewer.time;
    const { width, height } = size();
    const fps = Number(option("fps"));
    const limited = option("limit") === "discord";
    const name = fileName("");
    setPreviewing(false);
    if (viewer.playing) viewer.toggle();
    viewer.input(new Event("blur"));
    showProgress(0);
    showDialog("Rendering Clip");
    try {
      const { renderClip } = await import("./clip-render");
      const { blob, extension, silent, ...made } = await renderClip(
        viewer,
        view,
        {
          ...range,
          width,
          height,
          fps,
          speed: Number(option("speed")),
          sound: checked("sound"),
          recorded: clipped.recorded,
          limit: limited ? DISCORD_LIMIT : undefined,
        },
        showProgress,
        job.signal,
      );
      video.src = download.href = URL.createObjectURL(blob);
      download.download = name + extension;
      video.hidden = download.hidden = false;
      const notes = [
        `${made.width}×${made.height}, ${made.fps} fps, ${megabytes(blob.size)}.`,
        made.height < height || made.fps < fps
          ? "The resolution or frame rate was lowered to fit in 10 MB."
          : "",
        silent ? "This browser can't encode sound, so the clip is silent." : "",
        limited && blob.size > DISCORD_LIMIT
          ? "It didn't fit in 10 MB. Try a shorter clip."
          : "",
      ];
      showDialog("Clip Ready", notes.filter(Boolean).join(" "), true);
      download.focus();
    } catch (error) {
      if (job.signal.aborted) {
        dialog.close();
      } else {
        console.error(error);
        showDialog(
          "The clip could not be rendered.",
          error instanceof Error ? error.message : String(error),
          true,
        );
      }
    } finally {
      rendering = undefined;
      if (match === clipped) viewer.seek(resumeAt);
    }
  };

  const cancel = () => rendering?.abort();

  const nudge = (edge: keyof Range, event: KeyboardEvent, keys: string[]) => {
    const step = keys.indexOf(event.code);
    if (step < 0) return;
    event.preventDefault();
    event.stopPropagation();
    moveEdge(edge, range[edge] + (step ? NUDGE_MS : -NUDGE_MS));
    viewer.seek(range[edge]);
  };

  for (const edge of edges) {
    const input = inputs[edge];
    const handle = handles[edge];
    input.addEventListener("change", () => {
      const time = readTime(input.value);
      if (time === null) return showRange();
      moveEdge(edge, time);
      viewer.seek(range[edge]);
    });
    input.addEventListener("keydown", (event) =>
      nudge(edge, event, ["ArrowDown", "ArrowUp"]),
    );
    handle.addEventListener("keydown", (event) =>
      nudge(edge, event, ["ArrowLeft", "ArrowRight"]),
    );
    handle.addEventListener("pointerdown", (event) => {
      if (event.button === 0) handle.setPointerCapture(event.pointerId);
    });
    handle.addEventListener("pointermove", (event) => {
      if (!handle.hasPointerCapture(event.pointerId)) return;
      const { left, width } = track.getBoundingClientRect();
      setPreviewing(false);
      moveEdge(edge, ((event.clientX - left) / width) * duration());
      viewer.seek(range[edge]);
    });
    $(`#clip-${edge}-now`).addEventListener("click", () =>
      moveEdge(edge, viewer.time),
    );
  }

  toggle.addEventListener("click", () => setOpen(!isOpen()));
  $("#clip-close").addEventListener("click", () => setOpen(false));
  player.addEventListener("change", () => {
    follow(Number(player.value));
    showBridges();
  });
  everyone.addEventListener("change", showBridges);
  distance.addEventListener("input", () => {
    viewer.followDistance = Number(distance.value);
  });
  auto.addEventListener("change", () => {
    viewer.autoCamera = auto.checked;
  });
  preview.addEventListener("click", () => {
    if (!previewing) return startPreview();
    if (viewer.playing) viewer.toggle();
    setPreviewing(false);
  });
  form.addEventListener("change", (event) => {
    applyOptions();
    remember();
    const target = event.target as HTMLElement;
    if (!target.matches(":focus-visible") || target.matches("select")) {
      target.blur();
    }
  });
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    void render();
  });
  dismiss.addEventListener("click", () =>
    rendering ? cancel() : dialog.close(),
  );
  dialog.addEventListener("cancel", (event) => {
    if (!rendering) return;
    event.preventDefault();
    cancel();
  });
  dialog.addEventListener("close", () => {
    video.pause();
    URL.revokeObjectURL(video.src);
    video.removeAttribute("src");
    video.hidden = download.hidden = true;
  });
  addEventListener("beforeunload", (event) => {
    if (rendering) event.preventDefault();
  });

  recall();
  applyOptions();
  void account().then((user) => {
    staff = !!user?.rank;
    offer();
  });

  return {
    update,
    cancel,
    isOpen,
    isRendering: () => rendering !== undefined,
    close: () => setOpen(false),
    mark(edge: keyof Range) {
      if (!isOpen()) return;
      moveEdge(edge, viewer.time);
      toast(`Clip ${edge}: ${precise(range[edge])}`, 1200);
    },
    show(shown: Match) {
      setOpen(false);
      match = shown;
      range = { start: 0, end: 0 };
      player.replaceChildren(
        ...shown.roster.map(({ index, username }) =>
          h("option", { value: String(index), textContent: username }),
        ),
      );
      if (viewer.followed !== undefined) player.value = String(viewer.followed);
      showBridges();
      offer();
    },
  };
};
