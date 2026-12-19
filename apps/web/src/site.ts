// Where Tidemark Web OS loads machine assets, prepared snapshots, Code OSS webviews, and the network relay.
// In production (`cargo xtask dist`), these come from VITE_TIDEMARK_* environment variables.
// In local development, Vite serves public/vm/ and public/prepared/ and connects to the local relay.

/** Machine wasm modules, firmware, and Linux kernels (the SDK's `assets`). */
export const ASSETS: string = import.meta.env.VITE_TIDEMARK_ASSETS ?? `${location.origin}/vm/`;

/** Prepared machine snapshots directory (`web-x86_64/`, `web-aarch64/`, `web-riscv64/`, `demo/`). */
export const PREPARED: string = import.meta.env.VITE_TIDEMARK_PREPARED ?? `${location.origin}/prepared/`;

/** Code OSS isolated webview endpoint under the portal wildcard domain. */
export const WEBVIEWS: string =
  import.meta.env.VITE_TIDEMARK_WEBVIEWS ??
  `${location.protocol}//{{uuid}}.portal.tm.localhost:${location.port}/code-oss/out/vs/workbench/contrib/webview/browser/pre/`;

/** Network relay for guest internet access (proxied over same-origin /relay/ in dev so HTTPS/LAN works without mixed content). */
export const RELAY: string =
  import.meta.env.VITE_TIDEMARK_RELAY ?? `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/relay/`;
