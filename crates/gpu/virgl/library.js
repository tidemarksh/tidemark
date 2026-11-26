// The functions the renderer calls in JS (Emscripten's --js-library).
addToLibrary({
  // A shared Vulkan image's pixels (in the Vulkan renderer's memory, which the GPU worker gives as
  // Module.vulkanMemory) to the texture bound at `target` (crates/gpu/virgl/src/webgl/memory.rs).
  tm_gpu_virgl_upload_shared: (target, addr, width, height, bytes, format, type) => {
    const memory = Module["vulkanMemory"];
    if (memory === undefined) return;
    // (WebGL wants the view's type to be the pixels' type)
    const at = addr >>> 0;
    const n = bytes >>> 0;
    const pixels =
      type === GLctx.HALF_FLOAT
        ? new Uint16Array(memory.buffer, at, n >>> 1)
        : type === GLctx.UNSIGNED_INT_2_10_10_10_REV
          ? new Uint32Array(memory.buffer, at, n >>> 2)
          : new Uint8Array(memory.buffer, at, n);
    GLctx.texSubImage2D(target, 0, 0, 0, width, height, format, type, pixels);
  },
  tm_gpu_virgl_upload_shared__deps: ["$GLctx"],
});
