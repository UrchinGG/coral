import { safely } from "./dom";

interface GpuDevice extends EventTarget {
  lost: Promise<{ reason?: string; message: string }>;
}
interface GpuAdapterClass {
  prototype: { requestDevice(descriptor?: unknown): Promise<GpuDevice> };
}

const FAILURE = "replay.webgpu-failure";

/** Reports the first error or loss of any WebGPU device the engine opens. */
export const watchWebGpu = (onFailure: (reason: string) => void) => {
  const { GPUAdapter } = globalThis as { GPUAdapter?: GpuAdapterClass };
  if (!GPUAdapter) return;
  let failed = false;
  const fail = (reason: string) => {
    if (failed) return;
    failed = true;
    console.error(`WebGPU failed: ${reason}`);
    onFailure(reason);
  };
  const { requestDevice } = GPUAdapter.prototype;
  GPUAdapter.prototype.requestDevice = async function (descriptor) {
    const device = await requestDevice.call(this, descriptor);
    device.addEventListener("uncapturederror", (event) => {
      const { error } = event as Event & { error: { message: string } };
      fail(error.message || "unknown error");
    });
    device.lost.then(({ reason, message }) => {
      if (reason !== "destroyed") fail(message || "device lost");
    });
    return device;
  };
};

/** A canvas can't change graphics API once it has one, so this loads the page again. */
export const reopenWithWebGl = (href: string, reason: string) => {
  safely(() => sessionStorage.setItem(FAILURE, reason));
  const url = new URL(href);
  url.searchParams.set("renderer", "webgl");
  location.replace(url);
};

export const takeWebGpuFailure = () =>
  safely(() => {
    const reason = sessionStorage.getItem(FAILURE);
    sessionStorage.removeItem(FAILURE);
    return reason;
  });
