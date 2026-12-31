/* tslint:disable */
/* eslint-disable */

export type Camera = "map" | "follow" | "pov" | "fly";

export interface Adapter {
    name: string;
    backend: "webgpu" | "webgl";
    software: boolean;
    tier: "low" | "mid" | "high";
}

export interface ReplayInfo {
    durationMs: number;
    startMs: number;
    game: string | null;
    mode: string | null;
    map: string | null;
    date: string | null;
    time: string | null;
    players: ReplayPlayer[];
    chat: ChatLine[];
    bridges: Bridge[];
    skins: string[];
}

export interface ReplayPlayer {
    index: number;
    uuid: string;
    username: string;
    teamColor: string;
    skinHash: string | null;
    skinOwner: string | null;
}

export interface Bridge {
    player: number;
    startMs: number;
    endMs: number;
    blocks: number;
    sneaks: number;
}

export interface ChatLine {
    t: number;
    text: string;
    segments: ChatSegment[];
}

export interface ChatSegment {
    text: string;
    color: string;
    bold: boolean;
    italic: boolean;
    underlined: boolean;
    strikethrough: boolean;
}



export class Viewer {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Like `renderAt`, but off screen, for `takeCaptured`. Also draws on screen if `shown`.
     */
    capture(time: number, dt: number, shown: boolean): void;
    static create(canvas: HTMLCanvasElement, web_gpu: boolean): Promise<Viewer>;
    follow(index: number): void;
    frame(now: number): void;
    input(event: Event): void;
    loadAssets(files: any): void;
    /**
     * Opens a replay. Its picture is watermarked unless Urchin `recorded` it.
     */
    load(bytes: Uint8Array, recorded: boolean): ReplayInfo;
    pickPlayer(x: number, y: number, radius: number): number | undefined;
    presence(): Uint8Array;
    /**
     * Draws the moment at `time` in full, moving the camera on by `dt` ms, however long that takes.
     */
    renderAt(time: number, dt: number): void;
    resize(width: number, height: number, pixel_ratio: number): void;
    seek(ms: number): void;
    setCamera(name: Camera): void;
    setFollowed(index: number): void;
    setInsets(right: number, bottom: number): void;
    setNameSuffix(index: number, suffix: string): void;
    setReducedMotion(reduced: boolean): void;
    setSkin(index: number, rgba: Uint8Array): void;
    setSpeed(speed: number): void;
    /**
     * Makes `capture` draw at this size, stamped with an RGBA image at a spot in the picture.
     */
    startCapture(width: number, height: number, mark: Uint8Array, mark_width: number, mark_x: number, mark_y: number): void;
    stopCapture(): void;
    /**
     * Copies the oldest captured picture not yet taken into an array as BT.709 I420. Says no until
     * the GPU is done with it.
     */
    takeCaptured(into: Uint8Array): boolean;
    toggle(): void;
    readonly adapter: Adapter;
    autoCamera: boolean;
    readonly camera: Camera;
    readonly durationMs: number;
    readonly flySpeed: number;
    followDistance: number;
    readonly followed: number | undefined;
    readonly heard: Float32Array;
    readonly listener: Float32Array;
    nameTags: boolean;
    readonly pendingSections: number;
    readonly playing: boolean;
    /**
     * Shows players behind blocks in their team's color.
     */
    throughWalls: boolean;
    readonly soundNames: string[];
    readonly time: number;
}

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_viewer_free: (a: number, b: number) => void;
    readonly viewer_adapter: (a: number) => any;
    readonly viewer_autoCamera: (a: number) => number;
    readonly viewer_camera: (a: number) => [number, number];
    readonly viewer_capture: (a: number, b: number, c: number, d: number) => void;
    readonly viewer_create: (a: any, b: number) => any;
    readonly viewer_durationMs: (a: number) => number;
    readonly viewer_flySpeed: (a: number) => number;
    readonly viewer_follow: (a: number, b: number) => void;
    readonly viewer_followDistance: (a: number) => number;
    readonly viewer_followed: (a: number) => number;
    readonly viewer_frame: (a: number, b: number) => void;
    readonly viewer_heard: (a: number) => [number, number];
    readonly viewer_input: (a: number, b: any) => void;
    readonly viewer_listener: (a: number) => [number, number];
    readonly viewer_load: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly viewer_loadAssets: (a: number, b: any) => [number, number];
    readonly viewer_nameTags: (a: number) => number;
    readonly viewer_pendingSections: (a: number) => number;
    readonly viewer_pickPlayer: (a: number, b: number, c: number, d: number) => number;
    readonly viewer_playing: (a: number) => number;
    readonly viewer_presence: (a: number) => [number, number];
    readonly viewer_renderAt: (a: number, b: number, c: number) => void;
    readonly viewer_resize: (a: number, b: number, c: number, d: number) => void;
    readonly viewer_seek: (a: number, b: number) => void;
    readonly viewer_setCamera: (a: number, b: number, c: number) => void;
    readonly viewer_setFollowed: (a: number, b: number) => void;
    readonly viewer_setInsets: (a: number, b: number, c: number) => void;
    readonly viewer_setNameSuffix: (a: number, b: number, c: number, d: number) => [number, number];
    readonly viewer_setReducedMotion: (a: number, b: number) => void;
    readonly viewer_setSkin: (a: number, b: number, c: number, d: number) => [number, number];
    readonly viewer_setSpeed: (a: number, b: number) => void;
    readonly viewer_set_autoCamera: (a: number, b: number) => void;
    readonly viewer_set_followDistance: (a: number, b: number) => void;
    readonly viewer_set_nameTags: (a: number, b: number) => void;
    readonly viewer_set_throughWalls: (a: number, b: number) => void;
    readonly viewer_soundNames: (a: number) => [number, number];
    readonly viewer_startCapture: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => [number, number];
    readonly viewer_stopCapture: (a: number) => void;
    readonly viewer_takeCaptured: (a: number, b: any) => [number, number, number];
    readonly viewer_throughWalls: (a: number) => number;
    readonly viewer_time: (a: number) => number;
    readonly viewer_toggle: (a: number) => void;
    readonly wasm_bindgen__convert__closures_____invoke__h0336e21b40292da5: (a: number, b: number, c: any, d: any) => void;
    readonly wasm_bindgen__convert__closures_____invoke__h874035d0ffbb1438: (a: number, b: number, c: any) => [number, number];
    readonly wasm_bindgen__convert__closures_____invoke__h874035d0ffbb1438_44: (a: number, b: number, c: any) => [number, number];
    readonly wasm_bindgen__convert__closures_____invoke__h874035d0ffbb1438_45: (a: number, b: number, c: any) => [number, number];
    readonly wasm_bindgen__convert__closures_____invoke__h874035d0ffbb1438_46: (a: number, b: number, c: any) => [number, number];
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_destroy_closure: (a: number, b: number) => void;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __externref_drop_slice: (a: number, b: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
