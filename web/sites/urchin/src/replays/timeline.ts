import type { Bridge } from "../viewer/pkg/replay_viewer.js";
import { $, clock, h } from "./dom";
import { bridgeSize } from "./events";
import type { Match } from "./match";

export const bindTimeline = (seek: (time: number) => void) => {
  const track = $("#scrubber");
  const tip = $("#scrub-tip");
  let duration = 1;
  let pendingSeek: number | undefined;
  let pressed = false;
  let bridges: Bridge[] = [];

  const fraction = (clientX: number) => {
    const { left, width } = track.getBoundingClientRect();
    return Math.min(Math.max((clientX - left) / width, 0), 1);
  };

  const seekAt = (clientX: number) => {
    if (pendingSeek === undefined) {
      requestAnimationFrame(() => {
        seek(pendingSeek!);
        pendingSeek = undefined;
      });
    }
    pendingSeek = fraction(clientX) * duration;
  };

  const hover = (event: PointerEvent) => {
    const x = fraction(event.clientX);
    track.style.setProperty("--hover", String(x));
    const time = x * duration;
    const bridge = bridges.find(
      ({ startMs, endMs }) => startMs <= time && time <= endMs,
    );
    tip.textContent = bridge
      ? `${clock(time)}, bridged ${bridgeSize(bridge)}`
      : clock(time);
    tip.hidden = false;
    const room = track.clientWidth - tip.offsetWidth;
    tip.style.translate = `${Math.min(Math.max(x * track.clientWidth - tip.offsetWidth / 2, 0), room)}px`;
  };

  const leave = () => {
    tip.hidden = true;
    track.style.removeProperty("--hover");
  };

  const release = () => {
    pressed = false;
    track.toggleAttribute("data-dragging", false);
  };

  track.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    track.setPointerCapture(event.pointerId);
    pressed = true;
    track.toggleAttribute("data-dragging", true);
    seekAt(event.clientX);
  });
  track.addEventListener("pointermove", (event) => {
    hover(event);
    if (pressed) seekAt(event.clientX);
  });
  track.addEventListener("pointerup", (event) => {
    release();
    if (event.pointerType !== "mouse") leave();
  });
  track.addEventListener("pointercancel", () => {
    release();
    leave();
  });
  track.addEventListener("pointerleave", () => {
    if (!pressed) leave();
  });

  const show = (match: Match, marks: number[]) => {
    duration = match.info.durationMs;
    $("#marks").replaceChildren(
      ...marks
        .filter((time) => time <= duration)
        .map((time) => {
          const mark = h("i");
          mark.style.left = `${(time / duration) * 100}%`;
          return mark;
        }),
    );
    track.ariaValueMax = String(Math.round(duration));
    $("#duration").textContent = clock(duration);
    let second = -1;
    return (time: number) => {
      track.style.setProperty("--progress", String(time / duration));
      if (Math.floor(time / 1000) === second) return;
      second = Math.floor(time / 1000);
      track.ariaValueNow = String(Math.round(time));
      track.ariaValueText = `${clock(time)} of ${clock(duration)}`;
      $("#time").textContent = clock(time);
    };
  };

  /** Marks the bridges of whoever the camera is on. */
  const showBridges = (match: Match) => {
    let shown: number | undefined;
    const mark = (player?: number) => {
      shown = player;
      bridges = match.info.bridges.filter((bridge) => bridge.player === player);
      $("#bridges").replaceChildren(
        ...bridges.map(({ startMs, endMs }) => {
          const span = h("i");
          span.style.left = `${(startMs / duration) * 100}%`;
          span.style.width = `${((endMs - startMs) / duration) * 100}%`;
          return span;
        }),
      );
    };
    mark();
    return (_time: number, _presence: Uint8Array, watched?: number) => {
      if (watched !== shown) mark(watched);
    };
  };

  return { show, showBridges };
};
