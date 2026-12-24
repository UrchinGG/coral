import {
  AudioBufferSource,
  BufferTarget,
  CanvasSource,
  getFirstEncodableAudioCodec,
  getFirstEncodableVideoCodec,
  Mp4OutputFormat,
  Output,
  Quality,
  WebMOutputFormat,
} from "mediabunny";
import type { Viewer } from "../viewer/pkg/replay_viewer.js";
import { clipSound } from "./clip-sound";
import { watermark } from "./watermark";

export interface ClipOptions {
  start: number;
  end: number;
  width: number;
  height: number;
  fps: number;
  speed: number;
  sound: boolean;
  /** The most bytes the file may have. */
  limit?: number;
}

type Progress = (fraction: number) => void;

const BITS_PER_PIXEL = 0.15;
const AUDIO_BITRATE = 128_000;
const LIMIT_MARGIN = 0.9;
const MIN_BITRATE = 100_000;
const ATTEMPTS = 3;
/** The camera runs up to the first frame for this long, so that it has settled behind the player. */
const RUN_UP_MS = 1500;
const RUN_UP_STEP_MS = 1000 / 30;

/** Lets the page paint and take clicks. Unlike a timer, it isn't slowed down in a background tab. */
const breathe = () =>
  new Promise<void>((resolve) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = () => {
      port1.close();
      resolve();
    };
    port2.postMessage(null);
  });

const pickFormat = async ({ width, height, fps }: ClipOptions) => {
  const size = { width, height, frameRate: fps };
  if (await getFirstEncodableVideoCodec(["avc"], size)) {
    return {
      container: new Mp4OutputFormat(),
      video: "avc" as const,
      audio: await getFirstEncodableAudioCodec(["aac", "opus"]),
    };
  }
  const video = await getFirstEncodableVideoCodec(["vp9", "vp8"], size);
  if (!video) {
    throw new Error(
      "This browser can't encode video. Try a recent Chrome, Edge or Firefox.",
    );
  }
  return {
    container: new WebMOutputFormat(),
    video,
    audio: await getFirstEncodableAudioCodec(["opus"]),
  };
};

const encode = async (
  viewer: Viewer,
  view: HTMLCanvasElement,
  options: ClipOptions,
  bitrate: number,
  progress: Progress,
  signal: AbortSignal,
) => {
  const { start, end, width, height, fps, speed } = options;
  const { container, video, audio } = await pickFormat(options);
  const stamp = await watermark(width, height);
  const picture = new OffscreenCanvas(width, height);
  const context = picture.getContext("2d", { alpha: false })!;
  const target = new BufferTarget();
  const output = new Output({ format: container, target });
  const frames = new CanvasSource(picture, {
    codec: video,
    quality: new Quality({
      bitrate,
      bitrateMode: options.limit ? "constant" : "variable",
    }),
  });
  output.addVideoTrack(frames, { frameRate: fps });
  const track =
    options.sound && audio
      ? new AudioBufferSource({
          codec: audio,
          quality: new Quality({ bitrate: AUDIO_BITRATE }),
        })
      : undefined;
  if (track) output.addAudioTrack(track);

  try {
    await output.start();
    signal.throwIfAborted();
    for (let left = RUN_UP_MS; left > 0; left -= RUN_UP_STEP_MS) {
      viewer.renderAt(Math.max(start - left * speed, 0), RUN_UP_STEP_MS);
      await breathe();
      signal.throwIfAborted();
    }
    const sound = clipSound(viewer, fps);
    const count = Math.max(Math.round(((end - start) / speed / 1000) * fps), 1);
    for (let frame = 0; frame < count; frame++) {
      viewer.renderAt(start + ((frame * 1000) / fps) * speed, 1000 / fps);
      if (view.getContext("webgl2")?.isContextLost()) {
        throw new Error("The graphics driver stopped. Reload the page.");
      }
      sound.hear();
      context.drawImage(view, 0, 0, width, height);
      stamp(context);
      await frames.add(frame / fps, 1 / fps);
      progress((frame + 1) / count);
      await breathe();
      signal.throwIfAborted();
    }
    if (track) await track.add(await sound.mix());
    await output.finalize();
    signal.throwIfAborted();
  } catch (error) {
    if (output.state !== "finalized") await output.cancel();
    throw error;
  }
  return {
    blob: new Blob([target.buffer!], { type: container.mimeType }),
    extension: container.fileExtension,
    silent: options.sound && !track,
  };
};

/** Renders a clip frame by frame, so a slow computer takes longer but drops nothing. */
export const renderClip = async (
  viewer: Viewer,
  view: HTMLCanvasElement,
  options: ClipOptions,
  progress: Progress,
  signal: AbortSignal,
) => {
  const { start, end, width, height, fps, speed, limit } = options;
  const seconds = (end - start) / 1000 / speed;
  const best = width * height * fps * BITS_PER_PIXEL;
  const room = limit
    ? (limit * 8 * LIMIT_MARGIN) / seconds - (options.sound ? AUDIO_BITRATE : 0)
    : Infinity;
  let bitrate = Math.max(Math.min(best, room), MIN_BITRATE);
  for (let attempt = 1; ; attempt++) {
    const clip = await encode(
      viewer,
      view,
      options,
      Math.round(bitrate),
      progress,
      signal,
    );
    if (!limit || clip.blob.size <= limit || attempt === ATTEMPTS) return clip;
    bitrate *= (limit / clip.blob.size) * LIMIT_MARGIN;
  }
};
