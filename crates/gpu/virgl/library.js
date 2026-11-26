// The functions the renderer calls in JS (Emscripten's --js-library).
addToLibrary({
  // A shared Vulkan image's pixels (where the Vulkan renderer keeps them, in the VM's memory, which is this module's
  // too) to the texture bound at `target` (crates/gpu/virgl/src/webgl/memory.rs): `bytes` from `addr`, rows as
  // GL_UNPACK_ROW_LENGTH says. (Emscripten's glTexSubImage2D would take a view as long as rows without padding.)
  tm_gpu_virgl_upload_shared: (target, addr, width, height, bytes, format, type) => {
    // (the memory's buffer as it is now: the VM may have grown it)
    const buffer = wasmMemory.buffer;
    // (WebGL wants the view's type to be the pixels' type)
    const pixels =
      type === GLctx.HALF_FLOAT
        ? new Uint16Array(buffer, addr, bytes >>> 1)
        : type === GLctx.UNSIGNED_INT_2_10_10_10_REV
          ? new Uint32Array(buffer, addr, bytes >>> 2)
          : new Uint8Array(buffer, addr, bytes);
    GLctx.texSubImage2D(target, 0, 0, 0, width, height, format, type, pixels);
  },
  tm_gpu_virgl_upload_shared__deps: ["$GLctx"],
  // (the address is a pointer: a number here, from the 64-bit module's i64)
  tm_gpu_virgl_upload_shared__sig: "vipiiiii",
});
