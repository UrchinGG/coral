import { signInUrl } from "@shared/account";
import { download } from "./engine";
import type { SourceLink } from "./link";

interface Recording {
  state: "queued" | "recording" | "ready" | "failed";
  detail: string;
}

const POLL_MS = 5000;
const SIGNED_OUT = 401;
const WAITING: Record<string, string> = {
  queued: "Waiting for a free bot…",
  recording: "A bot is recording this replay…",
};

const pause = () => new Promise((resolve) => setTimeout(resolve, POLL_MS));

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

  const ready = async (waiting: (message: string) => void) => {
    for (;;) {
      const response = await fetch(address + access);
      if (!response.ok) throw refusal(response.status);
      const { state, detail }: Recording = await response.json();
      if (state === "ready") return;
      if (state === "failed") throw new Error(detail);
      waiting(WAITING[state]);
      await pause();
    }
  };

  return (waiting: (message: string) => void) => {
    const fetched = ready(waiting).then(() =>
      download(`${address}/download${access}`),
    );
    return {
      name: `${id}.mcpr`,
      link,
      read: async (progress: (fraction: number | null) => void) =>
        (await fetched)(progress),
    };
  };
};
