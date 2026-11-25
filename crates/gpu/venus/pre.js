// Emscripten 7.0.1's glue for a shared memory without wasm workers names ENVIRONMENT_IS_WASM_WORKER (in its thread
// state) without defining it. The renderer runs on the GPU worker's one thread, which is not a wasm worker.
// oxlint-disable-next-line no-unused-vars -- (read by the glue)
var ENVIRONMENT_IS_WASM_WORKER = false;
