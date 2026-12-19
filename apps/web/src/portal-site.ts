import type { PortalSite } from "@tidemarksh/sdk";

const template =
  (import.meta.env.VITE_TIDEMARK_PORTAL as string | undefined) ??
  (import.meta.env.DEV ? "http://{name}.portal.tm.localhost:5182/" : "https://{name}-portal.tidemark.sh/");

export const portalSite: PortalSite = (name) => template.replace("{name}", name);
