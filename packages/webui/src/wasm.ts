import type { MachineFiles } from "@tidemarksh/runtime";

// Where the VM's wasm module and the UEFI firmware are served (built by `cargo xtask wasm` and
// `cargo xtask firmware` into public/).
export const WASM_URL = `${import.meta.env.BASE_URL}tidemark.wasm`;
/** The download module (TLS and the relay's protocol), for downloads through the relay. */
export const DOWNLOAD_WASM_URL = `${import.meta.env.BASE_URL}tidemark-download.wasm`;
export const MACHINE_FILES: MachineFiles = {
  wasm: WASM_URL,
  firmwareCode: `${import.meta.env.BASE_URL}firmware/OVMF_CODE.fd`,
  virgl: `${import.meta.env.BASE_URL}virgl/virgl.mjs`,
  firmwareVars: `${import.meta.env.BASE_URL}firmware/OVMF_VARS.fd`,
};
