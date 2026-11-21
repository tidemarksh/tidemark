import type { MachineFiles } from "@tidemarksh/runtime";

// Where the VM's wasm module and the UEFI firmware are served (built by `cargo xtask wasm` and
// `cargo xtask firmware` into public/).
export const WASM_URL = `${import.meta.env.BASE_URL}tidemark.wasm`;
export const MACHINE_FILES: MachineFiles = {
  wasm: WASM_URL,
  firmwareCode: `${import.meta.env.BASE_URL}firmware/OVMF_CODE.fd`,
  firmwareVars: `${import.meta.env.BASE_URL}firmware/OVMF_VARS.fd`,
};
