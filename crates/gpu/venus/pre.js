// Emscripten 7.0.1's glue for a shared memory without wasm workers names ENVIRONMENT_IS_WASM_WORKER (in its thread
// state) without defining it. The renderer runs on the GPU worker's one thread, which is not a wasm worker.
// oxlint-disable-next-line no-unused-vars -- (read by the glue)
var ENVIRONMENT_IS_WASM_WORKER = false;

// Dawn's WebGPU port (v20261105) in a 64-bit module: its `importJs*` helpers (`importJsDevice` makes the device the
// worker gives, `preinitializedWebGPUDevice`) default the parent pointer to the JS number 0, which the module's 64-bit
// functions refuse ("Cannot convert 0 to a BigInt"); the port's other calls pass 0n. The helpers get 0n as their
// default before the module runs.
Module.preRun = [
  ...(Module.preRun ?? []),
  () => {
    for (const name of Object.keys(WebGPU)) {
      if (!name.startsWith("importJs")) continue;
      const helper = WebGPU[name];
      WebGPU[name] = (object, parentPtr = 0n) => helper(object, parentPtr);
    }
  },
];
