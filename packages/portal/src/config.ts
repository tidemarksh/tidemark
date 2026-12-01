// The pages that may open portals here (their bridge pages' origins): Tidemark's sites, and in development the
// machines' pages of tm.localhost. A build may name others (VITE_PORTAL_PAGES, separated by commas).

const named = (import.meta.env.VITE_PORTAL_PAGES as string | undefined)?.split(",").map((o) => o.trim());

export const PAGES: string[] = named ?? [
  "https://play.tidemark.sh",
  "https://vm.tidemark.sh",
  "http://play.tm.localhost:5181",
  "http://vm.tm.localhost:5173",
];
