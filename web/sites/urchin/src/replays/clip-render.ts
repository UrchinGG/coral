import {
  AudioBufferSource,
  BufferTarget,
  EncodedVideoPacketSource,
  getFirstEncodableAudioCodec,
  getFirstEncodableVideoCodec,
  Mp4OutputFormat,
  Output,
  Quality,
  WebMOutputFormat,
} from "mediabunny";
import type { Viewer } from "../viewer/pkg/replay_viewer.js";
import { clipEncoder, type VideoCodec } from "./clip-encoder";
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
  recorded: boolean;
  /** The most bytes the file may have. */
  limit?: number;
}

type Progress = (fraction: number) => void;

const BITS_PER_PIXEL = 0.15;
const AUDIO_BITRATE = 128_000;
const LIMIT_MARGIN = 0.85;
const MIN_BITRATE = 100_000;
/**
 * The bitrate a picture needs, by pixel and by the square root of the frame rate, as measured on Bed
 * Wars. VP8 and VP9 can't go lower in realtime mode however bad they look, and H.264 shouldn't.
 */
const LEAST_BITRATE = { avc: 0.23, vp9: 0.58, vp8: 0.7 };
/** H.264 drops to 30 fps only below this size. VP8 and VP9 overshoot too much at 60 to wait. */
const SMOOTH_PIXELS = 1280 * 720;
const CALM_FPS = 30;
const SMALLEST_SIDE = 240;
/** How much of a clip to encode before judging how large it will be. */
const JUDGED_FROM = 0.4;
const CLEARLY_OVER = 1.05;
/** The camera runs up to the first frame for this long, so that it has settled behind the player. */
const RUN_UP_MS = 1500;
const RUN_UP_STEP_MS = 1000 / 30;
/** Pictures the GPU works on at once, so that nothing waits for it. */
const IN_FLIGHT = 4;
const SHOWN_EVERY_MS = 200;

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

/** H.264 where the browser has it. Otherwise VP8, which is the fastest, or VP9 if space is tight. */
const pickFormat = async (
  { width, height, fps }: ClipOptions,
  room: number,
) => {
  const size = { width, height, frameRate: fps };
  if (await getFirstEncodableVideoCodec(["avc"], size)) {
    return {
      container: new Mp4OutputFormat(),
      video: "avc" as VideoCodec,
      audio: await getFirstEncodableAudioCodec(["aac", "opus"]),
    };
  }
  const tight = room < width * height * Math.sqrt(fps) * LEAST_BITRATE.vp8;
  const [first, second]: VideoCodec[] = tight ? ["vp9", "vp8"] : ["vp8", "vp9"];
  const video = (await getFirstEncodableVideoCodec([first], size))
    ? first
    : second;
  if (!(await getFirstEncodableVideoCodec([video], size))) {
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

type Format = Awaited<ReturnType<typeof pickFormat>>;

/** Encodes a clip once. Gives up early, without a file, when it is clearly going to be too large. */
const encode = async (
  viewer: Viewer,
  view: HTMLCanvasElement,
  options: ClipOptions,
  { container, video, audio }: Format,
  bitrate: number,
  progress: Progress,
  signal: AbortSignal,
) => {
  const { start, end, width, height, fps, speed, limit } = options;
  const canShrink = Math.min(width, height) > SMALLEST_SIDE;
  const mark = await watermark(width, height, options.recorded);
  const target = new BufferTarget();
  const output = new Output({ format: container, target });
  const pictures = new EncodedVideoPacketSource(video);
  output.addVideoTrack(pictures, { frameRate: fps });
  const track =
    options.sound && audio
      ? new AudioBufferSource({
          codec: audio,
          quality: new Quality({ bitrate: AUDIO_BITRATE }),
        })
      : undefined;
  if (track) output.addAudioTrack(track);
  const encoder = clipEncoder({
    codec: video,
    width,
    height,
    fps,
    bitrate,
    constant: limit !== undefined,
  });

  try {
    await output.start();
    signal.throwIfAborted();
    for (let left = RUN_UP_MS; left > 0; left -= RUN_UP_STEP_MS) {
      viewer.renderAt(Math.max(start - left * speed, 0), RUN_UP_STEP_MS);
      await breathe();
      signal.throwIfAborted();
    }
    viewer.startCapture(width, height, mark.rgba, mark.width, mark.x, mark.y);
    const sound = clipSound(viewer, fps);
    const count = Math.max(Math.round(((end - start) / speed / 1000) * fps), 1);
    let drawn = 0;
    let encoded = 0;
    let shownAt = -Infinity;
    const picture = new Uint8Array((width * height * 3) / 2);
    while (encoded < count) {
      if (drawn < count && drawn - encoded < IN_FLIGHT && encoder.hasRoom()) {
        const now = performance.now();
        const shown = now - shownAt > SHOWN_EVERY_MS;
        if (shown) shownAt = now;
        const time = start + ((drawn * 1000) / fps) * speed;
        viewer.capture(time, 1000 / fps, shown);
        sound.hear();
        drawn++;
      }
      const taken = viewer.takeCaptured(picture);
      if (taken) {
        encoder.encode(picture, encoded++);
        progress(encoded / count);
        const { done, bytes } = encoder.progress();
        const expected = (bytes / done) * count;
        if (
          limit &&
          canShrink &&
          done > count * JUDGED_FROM &&
          expected > limit * CLEARLY_OVER
        ) {
          await output.cancel();
          return { bytes: expected };
        }
      }
      await breathe();
      signal.throwIfAborted();
      if (view.getContext("webgl2")?.isContextLost()) {
        throw new Error("The graphics driver stopped. Reload the page.");
      }
    }
    await encoder.finish(pictures);
    if (track) await track.add(await sound.mix());
    await output.finalize();
    signal.throwIfAborted();
  } catch (error) {
    if (output.state !== "finalized") await output.cancel();
    throw error;
  } finally {
    encoder.close();
    viewer.stopCapture();
  }
  return {
    bytes: target.buffer!.byteLength,
    blob: new Blob([target.buffer!], { type: container.mimeType }),
    extension: container.fileExtension,
    silent: options.sound && !track,
  };
};

/** Dimensions the engine can capture: multiples of 8. */
const shrink = (options: ClipOptions, scale: number): ClipOptions => {
  const { width, height } = options;
  const least = Math.min(1, SMALLEST_SIDE / Math.min(width, height));
  const by = Math.min(Math.max(scale, least), 1);
  return {
    ...options,
    width: Math.round((width * by) / 8) * 8,
    height: Math.round((height * by) / 8) * 8,
  };
};

/**
 * Renders a clip frame by frame, so a slow computer takes longer but drops nothing. A clip that
 * wouldn't fit its limit is made in a lower resolution or at 30 fps.
 */
export const renderClip = async (
  viewer: Viewer,
  view: HTMLCanvasElement,
  options: ClipOptions,
  progress: Progress,
  signal: AbortSignal,
) => {
  const { start, end, fps, speed, limit, sound } = options;
  const seconds = (end - start) / 1000 / speed;
  const room = limit
    ? Math.max(
        (limit * 8 * LIMIT_MARGIN) / seconds - (sound ? AUDIO_BITRATE : 0),
        MIN_BITRATE,
      )
    : Infinity;
  const format = await pickFormat(options, room);
  const affordable = (rate: number) =>
    room / (LEAST_BITRATE[format.video] * Math.sqrt(rate));
  const wanted = options.width * options.height;
  const smoothPixels =
    format.video === "avc" ? Math.min(wanted, SMOOTH_PIXELS) : wanted;
  const calmer = fps > CALM_FPS && affordable(fps) < smoothPixels;
  const rate = calmer ? CALM_FPS : fps;
  let tried = shrink(
    { ...options, fps: rate },
    Math.sqrt(affordable(rate) / wanted),
  );
  let spare = 1;
  for (;;) {
    const { width, height } = tried;
    const best = width * height * rate * BITS_PER_PIXEL;
    const bitrate = Math.round(Math.min(best, room * spare));
    const clip = await encode(
      viewer,
      view,
      tried,
      format,
      bitrate,
      progress,
      signal,
    );
    const smaller =
      limit && clip.bytes > limit
        ? shrink(tried, Math.sqrt(limit / clip.bytes) * LIMIT_MARGIN)
        : tried;
    if (clip.blob && smaller.width === width) {
      return { ...clip, blob: clip.blob, width, height, fps: rate };
    }
    tried = smaller;
    spare *= limit ? limit / clip.bytes : 1;
  }
};
