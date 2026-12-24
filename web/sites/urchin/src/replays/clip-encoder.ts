import { EncodedPacket, type EncodedVideoPacketSource } from "mediabunny";

export type VideoCodec = "avc" | "vp9" | "vp8";

interface Settings {
  codec: VideoCodec;
  width: number;
  height: number;
  fps: number;
  bitrate: number;
  constant: boolean;
}

const SECOND = 1_000_000;
const PIECE_FRAMES = 30;
const MAX_ENCODERS = 4;
const QUEUED_BYTES = 400e6;

const codecString = (codec: VideoCodec, pixelRate: number) => {
  if (codec === "vp8") return "vp8";
  const small = pixelRate <= 1920 * 1088 * 60;
  if (codec === "vp9") return small ? "vp09.00.41.08" : "vp09.00.51.08";
  return small ? "avc1.64002a" : "avc1.640033";
};

/**
 * Encodes I420 pictures in short pieces, several at once, as most browsers encode one video on only a
 * core or two. Each encoder is told its pieces follow each other, so that it spends its bitrate evenly.
 */
export const clipEncoder = (settings: Settings) => {
  const { codec, width, height, fps, bitrate, constant } = settings;
  const duration = SECOND / fps;
  const mostQueued = QUEUED_BYTES / (width * height * 1.5);
  const packets: EncodedPacket[] = [];
  let metadata: EncodedVideoChunkMetadata | undefined;
  let failure: unknown;
  let done = 0;
  let bytes = 0;

  const lanes = Array.from(
    {
      length: Math.min(
        MAX_ENCODERS,
        Math.max(Math.floor(navigator.hardwareConcurrency / 2), 1),
      ),
    },
    () => {
      const frames: number[] = [];
      const encoder = new VideoEncoder({
        output(chunk, meta) {
          const frame = frames[Math.round(chunk.timestamp / duration)];
          const data = new Uint8Array(chunk.byteLength);
          chunk.copyTo(data);
          packets[frame] = new EncodedPacket(
            data,
            chunk.type,
            frame / fps,
            1 / fps,
          );
          done++;
          bytes += chunk.byteLength;
          if (meta?.decoderConfig) metadata ??= meta;
        },
        error(error) {
          failure ??= error;
        },
      });
      encoder.configure({
        codec: codecString(codec, width * height * fps),
        width,
        height,
        framerate: fps,
        bitrate,
        bitrateMode: constant ? "constant" : "variable",
        latencyMode: codec === "avc" ? "quality" : "realtime",
      });
      return { encoder, frames };
    },
  );

  const check = () => {
    if (failure) throw failure;
  };

  return {
    /** How many frames are encoded so far, and into how many bytes. */
    progress: () => ({ done, bytes }),
    hasRoom: () =>
      lanes.reduce((sum, { encoder }) => sum + encoder.encodeQueueSize, 0) <
      mostQueued,
    encode(picture: Uint8Array<ArrayBuffer>, frame: number) {
      check();
      const { encoder, frames } =
        lanes[Math.floor(frame / PIECE_FRAMES) % lanes.length];
      const image = new VideoFrame(picture, {
        format: "I420",
        codedWidth: width,
        codedHeight: height,
        timestamp: Math.round(frames.length * duration),
        duration: Math.round(duration),
        colorSpace: {
          primaries: "bt709",
          transfer: "bt709",
          matrix: "bt709",
          fullRange: false,
        },
      });
      frames.push(frame);
      encoder.encode(image, { keyFrame: frame % PIECE_FRAMES === 0 });
      image.close();
    },
    async finish(track: EncodedVideoPacketSource) {
      await Promise.all(lanes.map(({ encoder }) => encoder.flush()));
      check();
      for (const packet of packets) {
        if (packet) await track.add(packet, metadata);
      }
    },
    close() {
      for (const { encoder } of lanes) {
        if (encoder.state !== "closed") encoder.close();
      }
    },
  };
};
