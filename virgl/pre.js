// Emscripten 7.0.1's glue for a shared memory without wasm workers names ENVIRONMENT_IS_WASM_WORKER (in its thread
// state) without defining it. The renderer runs on the GPU worker's one thread, which is not a wasm worker.
// oxlint-disable-next-line no-unused-vars -- (read by the glue)
var ENVIRONMENT_IS_WASM_WORKER = false;

// The WebGL2 context goes on the canvas the GPU worker gives as Module.canvas (an OffscreenCanvas: a worker has no
// document to look "#canvas" up in).
Module["preRun"] = [
  ...(Module["preRun"] ?? []),
  () => {
    specialHTMLTargets["#canvas"] = Module["canvas"];
    // virglrenderer's debug flags (VREND_DEBUG: shader, cmd, err, all, ...), when the worker is asked for them
    if (Module["vrendDebug"]) ENV["VREND_DEBUG"] = Module["vrendDebug"];
  },
];
