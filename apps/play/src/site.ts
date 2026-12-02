// Where the site's machines get what they need. A build for the public site names the places (`cargo xtask dist`):
// the machines' modules and the prepared machines on the file server, the public relay. In development, the dev
// server serves them (public/: vm/ is the modules, prepared/ what `pnpm prepare-*` made) and the relay is local.

/** The machines' modules, firmware and kernels (the SDK's `assets`) */
export const ASSETS: string = import.meta.env.VITE_TIDEMARK_ASSETS ?? `${location.origin}/vm/`;

/** Where the prepared machines are (`<name>/` each) */
export const PREPARED: string = import.meta.env.VITE_TIDEMARK_PREPARED ?? `${location.origin}/prepared/`;

/** Where the editor's webviews (its previews, its extensions' views) come from: Code OSS's `pre/` on an origin of its
 *  own for each, `{{uuid}}` its first label (the workbench names it, and the webview checks it), under the portal's
 *  wildcard name (what a webview shows comes from the guest, as a portal's pages do). The public site's portal server
 *  has them at /__tidemark/webview/; in development, this server answers for <hash>.portal.tm.localhost. */
export const WEBVIEWS: string =
  import.meta.env.VITE_TIDEMARK_WEBVIEWS ??
  `${location.protocol}//{{uuid}}.portal.tm.localhost:${location.port}/code-oss/out/vs/workbench/contrib/webview/browser/pre/`;

/** The relay the machines go out through */
export const RELAY: string = import.meta.env.VITE_TIDEMARK_RELAY ?? "ws://127.0.0.1:8765/";
