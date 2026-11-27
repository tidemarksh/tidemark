// The functions the Vulkan renderer calls in JS (Emscripten's --js-library): WebGPU's calls that take bytes, for bytes
// in host visible memory, which is in the guest's memory (crates/gpu/vulkan/src/wasm/guest.rs; design/memory-ja.md
// 0.2): WebGPU gets a view of the guest's memory (Module.guestMemory) there. A place comes as two 32-bit halves.
addToLibrary({
  $tmVkView: (lo, hi, len) =>
    new Uint8Array(Module["guestMemory"].buffer, (lo >>> 0) + (hi >>> 0) * 4294967296, len >>> 0),
  tm_gpu_vk_write_buffer__deps: ["$WebGPU", "$tmVkView"],
  tm_gpu_vk_write_buffer__sig: "vppiip",
  tm_gpu_vk_write_buffer: (queue, buffer, lo, hi, size) => {
    WebGPU.getJsObject(queue).writeBuffer(WebGPU.getJsObject(buffer), 0, tmVkView(lo, hi, size));
  },
  tm_gpu_vk_write_texture__deps: ["$WebGPU", "$tmVkView"],
  tm_gpu_vk_write_texture__sig: "vppiippp",
  tm_gpu_vk_write_texture: (queue, dst, lo, hi, len, layout, size) => {
    WebGPU.getJsObject(queue).writeTexture(
      WebGPU.makeTexelCopyTextureInfo(dst),
      tmVkView(lo, hi, len),
      WebGPU.makeTexelCopyBufferLayout(layout),
      WebGPU.makeExtent3D(size),
    );
  },
  tm_gpu_vk_read_mapped__deps: ["$WebGPU", "$tmVkView"],
  tm_gpu_vk_read_mapped__sig: "ipiiip",
  tm_gpu_vk_read_mapped: (buffer, offset, lo, hi, len) => {
    try {
      const mapped = WebGPU.getJsObject(buffer).getMappedRange(offset >>> 0, len >>> 0);
      tmVkView(lo, hi, len).set(new Uint8Array(mapped));
      return 1;
    } catch {
      return 0;
    }
  },
});
