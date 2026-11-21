// Where the VM's wasm module is served (built by `cargo xtask wasm` into public/).
export const WASM_URL = `${import.meta.env.BASE_URL}tidemark.wasm`;
