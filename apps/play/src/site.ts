// Where the site's machines get what they need. A build for the public site names the places (`cargo xtask dist`):
// the machines' modules and the prepared machines on the file server, the public relay. In development, the dev
// server serves them (public/: vm/ is the modules, prepared/ what `pnpm prepare-*` made) and the relay is local.

/** The machines' modules, firmware and kernels (the SDK's `assets`) */
export const ASSETS: string = import.meta.env.VITE_TIDEMARK_ASSETS ?? `${location.origin}/vm/`;

/** Where the prepared machines are (`<name>/` each) */
export const PREPARED: string = import.meta.env.VITE_TIDEMARK_PREPARED ?? `${location.origin}/prepared/`;

/** The relay the machines go out through */
export const RELAY: string = import.meta.env.VITE_TIDEMARK_RELAY ?? "ws://127.0.0.1:8765/";
