import solid from "@solidjs/vite-plugin";
import { defineConfig } from "vite-plus";

// The machine's workers will share memory, which needs a cross-origin isolated page.
const isolation = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
};

export default defineConfig({
  plugins: [solid()],
  server: { headers: isolation },
  preview: { headers: isolation },
  // Build output stays out of git, with the rest of the build products in the repository's target/.
  build: { target: "es2023", outDir: "../../target/vm", emptyOutDir: true },
  // (a build that reads its modules elsewhere leaves them out: release.sh)
  publicDir: process.env.VITE_TIDEMARK_ASSETS ? false : "public",
  // (every worker is a module worker; the light machine's threads start with a top-level await, which only an ES
  // module has)
  worker: { format: "es" },
});
