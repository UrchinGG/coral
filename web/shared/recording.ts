const share = (ms: number, durationMs: number) =>
  `${Math.min(100, (ms / durationMs) * 100)}%`;

export const paintRecorded = (
  bar: HTMLElement,
  durationMs: number,
  recordedMs: number[],
) => {
  const ends = new Map<string, number>();
  for (let index = 0; index < recordedMs.length; index += 2) {
    const from = String(recordedMs[index]);
    ends.set(from, Math.max(ends.get(from) ?? 0, recordedMs[index + 1]));
  }
  const spans = [...bar.querySelectorAll<HTMLElement>("i")];
  for (const span of spans) {
    if (!ends.has(span.dataset.from ?? "")) span.remove();
  }
  for (const [from, to] of ends) {
    const span =
      spans.find((span) => span.dataset.from === from) ??
      bar.appendChild(document.createElement("i"));
    span.dataset.from = from;
    span.style.left = share(Number(from), durationMs);
    span.style.width = share(to - Number(from), durationMs);
  }
};
