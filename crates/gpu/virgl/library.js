// The functions the renderer calls in JS (Emscripten's --js-library).
addToLibrary({
  // A shared Vulkan image's pixels (where the Vulkan renderer keeps them: its pool, in the guest's memory, which the GPU
  // worker gives as Module.guestMemory; design/memory-ja.md 0.2) to the texture bound at `target`
  // (crates/gpu/virgl/src/webgl/memory.rs): `bytes` from the place `lo`, `hi`, rows as GL_UNPACK_ROW_LENGTH says.
  tm_gpu_virgl_upload_shared: (target, lo, hi, width, height, bytes, format, type) => {
    // (the memory's buffer as it is now: the VM may have grown it)
    const buffer = Module["guestMemory"].buffer;
    const at = (lo >>> 0) + (hi >>> 0) * 4294967296;
    // (WebGL wants the view's type to be the pixels' type)
    const pixels =
      type === GLctx.HALF_FLOAT
        ? new Uint16Array(buffer, at, bytes >>> 1)
        : type === GLctx.UNSIGNED_INT_2_10_10_10_REV
          ? new Uint32Array(buffer, at, bytes >>> 2)
          : new Uint8Array(buffer, at, bytes);
    GLctx.texSubImage2D(target, 0, 0, 0, width, height, format, type, pixels);
  },
  tm_gpu_virgl_upload_shared__deps: ["$GLctx"],
  tm_gpu_virgl_upload_shared__sig: "viiiiiiii",
});
