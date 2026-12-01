import type { PortalSite } from "@tidemarksh/sdk";

/** Where portals open: in development, the portal's development server (packages/portal) under tm.localhost, the
 *  same site as this page's address there (play.tm.localhost); otherwise the SDK's (portal.tidemark.sh). */
export const portalSite: PortalSite | undefined = import.meta.env.DEV
  ? (name) => `http://${name}.portal.tm.localhost:5182/`
  : undefined;
