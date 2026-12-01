// The functions the renderer calls in JS (Emscripten's --js-library).
addToLibrary({
  // A shared Vulkan image's pixels (where the Vulkan renderer keeps them: its pool, in the guest's memory, which the GPU
  // worker gives as Module.guestMemory) to the texture bound at `target`
  // (crates/io/gpu/virgl/src/webgl/memory.rs): `bytes` from the place `lo`, `hi`, rows as GL_UNPACK_ROW_LENGTH says.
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

  // The save's file, which the GPU worker opened as Module.saveFile (a FileSystemSyncAccessHandle) when the renderer
  // asked (crates/io/gpu/virgl/src/save.rs): `len` bytes at `at` of the memory appended to it (the bytes written, or
  // -1), or read from its `offset` (the bytes read, or -1). The memory is shared: the bytes go through a copy.
  tm_gpu_virgl_file_write: (at, len) => {
    const file = Module["saveFile"];
    if (!file) return -1;
    try {
      const n = file.write(HEAPU8.slice(at >>> 0, (at >>> 0) + len), { at: Module["saveEnd"] });
      Module["saveEnd"] += n;
      return n;
    } catch {
      return -1;
    }
  },
  tm_gpu_virgl_file_write__sig: "iii",
  tm_gpu_virgl_file_read: (at, len, offset) => {
    const file = Module["saveFile"];
    if (!file) return -1;
    try {
      const into = new Uint8Array(len);
      const n = file.read(into, { at: offset });
      HEAPU8.set(into.subarray(0, n), at >>> 0);
      return n;
    } catch {
      return -1;
    }
  },
  tm_gpu_virgl_file_read__sig: "iiid",
});
