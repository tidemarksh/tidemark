// The pages that may open portals here (their bridge pages' origins): Tidemark's sites, and in development the
// machines' pages of tm.localhost. A build may name others (VITE_PORTAL_PAGES, separated by commas).

const named = (import.meta.env.VITE_PORTAL_PAGES as string | undefined)?.split(",").map((o) => o.trim());

export const PAGES: string[] = named ?? [
  "https://tidemark.sh",
  "https://play.tidemark.sh",
  "https://vm.tidemark.sh",
  "http://tidemark.tm.localhost:5180",
  "http://web.tm.localhost:5180",
  "http://play.tm.localhost:5181",
  "http://vm.tm.localhost:5173",
];

/**
 * Where this site answers for a portal of a name: the address with `{name}` in it (`https://{name}-portal.example.org/`,
 * `https://{name}.portal.example.org/`), as the pages that open portals have it (VITE_TIDEMARK_PORTAL). In
 * development, the portal's development server under tm.localhost.
 */
export const SITE: string =
  (import.meta.env.VITE_TIDEMARK_PORTAL as string | undefined) ??
  (import.meta.env.DEV ? "http://{name}.portal.tm.localhost:5182/" : "https://{name}-portal.tidemark.sh/");

/** The portal's name in a host of this site (`<name>-portal.example.org`: `<name>`), or "" if it is not one. */
export function portalName(host: string): string {
  const [before, after] = new URL(SITE.replace("{name}", "name")).host.split("name");
  const name =
    host.startsWith(before) && host.endsWith(after) ? host.slice(before.length, host.length - after.length) : "";
  // (one label: a name never holds a dot)
  return /^[a-z0-9-]+$/.test(name) ? name : "";
}
