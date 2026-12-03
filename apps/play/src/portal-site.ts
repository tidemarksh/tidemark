import type { PortalSite } from "@tidemarksh/sdk";

/** Where portals open: the portal's site with `{name}` in it, as a build names it (`cargo xtask dist --portal`); in
 *  development, the portal's development server (packages/portal) under tm.localhost, the same site as this page's
 *  address there (play.tm.localhost); otherwise Tidemark's. */
const template =
  (import.meta.env.VITE_TIDEMARK_PORTAL as string | undefined) ??
  (import.meta.env.DEV ? "http://{name}.portal.tm.localhost:5182/" : "https://{name}-portal.tidemark.sh/");

export const portalSite: PortalSite = (name) => template.replace("{name}", name);
