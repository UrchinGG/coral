import { signInUrl } from "@shared/account";
import { download } from "./engine";
import type { SourceLink } from "./link";

export interface Recording {
  state: "queued" | "recording" | "ready" | "failed";
  detail: string;
  duration_ms: number | null;
  recorded_ms: number[];
}

type Waiting = (message: string, recording: Recording) => void;

const POLL_MS = { queued: 5000, recording: 3000 };
const SIGNED_OUT = 401;
const WAITING: Record<string, string> = {
  queued: "Waiting for a free bot…",
  recording: "This replay is currently being recorded…",
};

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

const refusal = (status: number) => {
  if (status === SIGNED_OUT) location.replace(signInUrl());
  return new Error(
    status === 404
      ? "Nobody has asked for this replay to be recorded."
      : "This replay is private. Ask for its link.",
  );
};

export const recordingSource = (id: string, key: string | null) => {
  const access = key ? `?key=${encodeURIComponent(key)}` : "";
  const address = `/me/replays/${encodeURIComponent(id)}`;
  const link: SourceLink = key ? { id, key } : { id };

  const ready = async (waiting: Waiting) => {
    for (;;) {
      const response = await fetch(address + access);
      if (!response.ok) throw refusal(response.status);
      const recording: Recording = await response.json();
      if (recording.state === "ready") return;
      if (recording.state === "failed") throw new Error(recording.detail);
      waiting(WAITING[recording.state], recording);
      await pause(POLL_MS[recording.state]);
    }
  };

  return (waiting: Waiting) => {
    const fetched = ready(waiting).then(() =>
      download(`${address}/download${access}`),
    );
    return {
      name: `${id}.mcpr`,
      link,
      // The fetched bytes may be URP1, which ReplayMod can't open.
      saveUrl: `${address}/download${access ? `${access}&` : "?"}mcpr=true`,
      read: async (progress: (fraction: number | null) => void) =>
        (await fetched)(progress),
    };
  };
};
