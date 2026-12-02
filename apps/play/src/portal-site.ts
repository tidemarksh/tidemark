import type { PortalSite } from "@tidemarksh/sdk";

/** The portal's site a build names (`cargo xtask dist --portal`): portals open at `<name>.<its host>`. */
const named = import.meta.env.VITE_TIDEMARK_PORTAL as string | undefined;

/** Where portals open: in development, the portal's development server (packages/portal) under tm.localhost, the
 *  same site as this page's address there (play.tm.localhost); in a build, the site it names, else the SDK's
 *  (portal.tidemark.sh). */
export const portalSite: PortalSite | undefined = import.meta.env.DEV
  ? (name) => `http://${name}.portal.tm.localhost:5182/`
  : named !== undefined
    ? (name) => {
        const site = new URL(named);
        site.hostname = `${name}.${site.hostname}`;
        return site.href;
      }
    : undefined;
