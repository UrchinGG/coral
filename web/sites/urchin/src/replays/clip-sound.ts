import type { Viewer } from "../viewer/pkg/replay_viewer.js";
import { heardFrom, heardSounds, masterGain, voice } from "./sound";

const SAMPLE_RATE = 48000;

/** Notes what is heard in each frame of a clip, then plays it all into one track. */
export const clipSound = (viewer: Viewer, fps: number) => {
  const names = viewer.soundNames;
  const listeners: Float32Array[] = [];
  const heard: { frame: number; name: string; sound: Float32Array }[] = [];

  return {
    hear() {
      const frame = listeners.length;
      listeners.push(viewer.listener);
      for (const entry of heardSounds(names, viewer.heard)) {
        heard.push({ frame, ...entry });
      }
    },
    async mix() {
      const seconds = listeners.length / fps;
      const context = new OfflineAudioContext(
        2,
        Math.ceil(seconds * SAMPLE_RATE),
        SAMPLE_RATE,
      );
      const master = masterGain(context);
      await Promise.all(
        heard.map(async ({ frame, name, sound }) => {
          const started = await voice(context, master, name, sound);
          if (!started) return;
          const { source, panner } = started;
          const lasts = source.buffer!.duration / source.playbackRate.value;
          const until = Math.min(
            frame + Math.ceil(lasts * fps) + 1,
            listeners.length,
          );
          for (let at = frame; at < until; at++) {
            const [x, y, z] = heardFrom(sound, listeners[at]);
            panner.positionX.setValueAtTime(x, at / fps);
            panner.positionY.setValueAtTime(y, at / fps);
            panner.positionZ.setValueAtTime(z, at / fps);
          }
          source.start(frame / fps);
        }),
      );
      return context.startRendering();
    },
  };
};
