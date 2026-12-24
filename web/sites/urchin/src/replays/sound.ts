import type { Viewer } from "../viewer/pkg/replay_viewer.js";
import { $ } from "./dom";

interface Variant {
  file: string;
  weight: number;
  volume: number;
  pitch: number;
}

interface Voice {
  source: AudioBufferSourceNode;
  panner: PannerNode;
}

interface Playing {
  panner: PannerNode;
  at: Float32Array;
}

const ROOT = "/replay-assets/sounds";
const STORAGE_KEY = "replay.sound";
const MASTER_VOLUME = 0.7;
const STRIDE = 7;

const storedEnabled = () => {
  try {
    return localStorage.getItem(STORAGE_KEY) !== "off";
  } catch {
    return true;
  }
};

const store = (enabled: boolean) => {
  try {
    localStorage.setItem(STORAGE_KEY, enabled ? "on" : "off");
  } catch {}
};

const pick = (variants: Variant[]) => {
  let roll =
    Math.random() * variants.reduce((sum, { weight }) => sum + weight, 0);
  for (const variant of variants) {
    roll -= variant.weight;
    if (roll < 0) return variant;
  }
  return variants[0];
};

let table: Promise<Record<string, Variant[]>> | undefined;
const buffers = new Map<string, Promise<AudioBuffer | undefined>>();

const variants = async (name: string) => {
  table ??= fetch(`${ROOT}/sounds.json`)
    .then((response) => (response.ok ? response.json() : {}))
    .catch(() => ({}));
  return (await table)[name] ?? [];
};

const buffer = (context: BaseAudioContext, file: string) => {
  if (!buffers.has(file)) {
    buffers.set(
      file,
      fetch(`${ROOT}/${file}.ogg`)
        .then((response) => response.arrayBuffer())
        .then((data) => context.decodeAudioData(data))
        .catch(() => undefined),
    );
  }
  return buffers.get(file)!;
};

/** Splits the engine's flat list of sounds into names and where and how each one plays. */
export const heardSounds = (names: string[], heard: Float32Array) =>
  Array.from({ length: heard.length / STRIDE }, (_, index) => ({
    name: names[heard[index * STRIDE]],
    sound: heard.slice(index * STRIDE + 1, (index + 1) * STRIDE),
  }));

export const voice = async (
  context: BaseAudioContext,
  output: AudioNode,
  name: string,
  sound: Float32Array,
): Promise<Voice | undefined> => {
  const choices = await variants(name);
  if (!choices.length) return;
  const variant = pick(choices);
  const decoded = await buffer(context, variant.file);
  if (!decoded) return;
  const [, , , volume, pitch, reach] = sound;
  const source = new AudioBufferSourceNode(context, {
    buffer: decoded,
    playbackRate: Math.min(Math.max(pitch * variant.pitch, 0.5), 2),
  });
  const gain = new GainNode(context, {
    gain: Math.min(volume, 1) * variant.volume,
  });
  const panner = new PannerNode(context, {
    panningModel: "equalpower",
    distanceModel: "linear",
    refDistance: 0,
    maxDistance: reach,
  });
  source.connect(gain).connect(panner).connect(output);
  return { source, panner };
};

export const masterGain = (context: BaseAudioContext) => {
  const master = new GainNode(context, { gain: MASTER_VOLUME });
  master.connect(context.destination);
  return master;
};

/** Where a sound is from the listener's point of view. */
export const heardFrom = ([x, y, z]: Float32Array, listener: Float32Array) => {
  const [px, py, pz, fx, fy, fz, ux, uy, uz] = listener;
  const [dx, dy, dz] = [x - px, y - py, z - pz];
  const [rx, ry, rz] = [
    fy * uz - fz * uy,
    fz * ux - fx * uz,
    fx * uy - fy * ux,
  ];
  return [
    dx * rx + dy * ry + dz * rz,
    dx * ux + dy * uy + dz * uz,
    -(dx * fx + dy * fy + dz * fz),
  ];
};

const place = ({ panner, at }: Playing, listener: Float32Array) => {
  const [x, y, z] = heardFrom(at, listener);
  panner.positionX.value = x;
  panner.positionY.value = y;
  panner.positionZ.value = z;
};

export const bindSound = (viewer: Viewer) => {
  const button = $("#sound");
  const playing = new Set<Playing>();
  let enabled = storedEnabled();
  let audio: { context: AudioContext; master: GainNode } | undefined;

  const wake = () => {
    if (!enabled) return;
    if (!audio) {
      const context = new AudioContext();
      audio = { context, master: masterGain(context) };
    }
    if (audio.context.state === "suspended") void audio.context.resume();
  };

  const setEnabled = (on: boolean) => {
    enabled = on;
    store(on);
    button.ariaPressed = String(on);
    if (on) wake();
    else void audio?.context.suspend();
    return on;
  };

  const play = async (name: string, sound: Float32Array) => {
    if (!audio) return;
    const started = await voice(audio.context, audio.master, name, sound);
    if (!started || !enabled) return;
    const { source, panner } = started;
    const entry = { panner, at: sound };
    place(entry, viewer.listener);
    playing.add(entry);
    source.addEventListener("ended", () => playing.delete(entry));
    source.start();
  };

  button.addEventListener("click", () => setEnabled(!enabled));
  for (const type of ["pointerdown", "pointerup", "keydown"])
    addEventListener(type, wake);
  button.ariaPressed = String(enabled);

  return {
    toggle: () => setEnabled(!enabled),
    show: (names: string[]) => () => {
      if (audio?.context.state !== "running") return;
      const listener = viewer.listener;
      for (const entry of playing) place(entry, listener);
      for (const { name, sound } of heardSounds(names, viewer.heard)) {
        void play(name, sound);
      }
    },
  };
};
