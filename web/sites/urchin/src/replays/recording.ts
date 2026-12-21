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
const NEVER_ASKED = 404;
const WAITING: Record<string, string> = {
  queued: "Waiting for a free bot…",
  recording: "This replay is currently being recorded…",
};

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

const refusal = (status: number) =>
  new Error(
    status === NEVER_ASKED
      ? "Nobody has asked for this replay to be recorded."
      : `The replay could not be loaded (${status}).`,
  );

export const recordingSource = (id: string) => {
  const address = `/me/replays/${encodeURIComponent(id)}`;
  const link: SourceLink = { id };

  const ready = async (waiting: Waiting) => {
    for (;;) {
      const response = await fetch(address);
      if (!response.ok) throw refusal(response.status);
      const recording: Recording = await response.json();
      if (recording.state === "ready") return;
      if (recording.state === "failed") throw new Error(recording.detail);
      waiting(WAITING[recording.state], recording);
      await pause(POLL_MS[recording.state]);
    }
  };

  return (waiting: Waiting) => {
    const fetched = ready(waiting).then(() => download(`${address}/download`));
    return {
      name: `${id}.mcpr`,
      link,
      read: async (progress: (fraction: number | null) => void) =>
        (await fetched)(progress),
    };
  };
};
