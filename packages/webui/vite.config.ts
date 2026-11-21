import solid from "@solidjs/vite-plugin";
import { defineConfig } from "vite-plus";

// The machine's workers will share memory, which needs a cross-origin isolated page.
const isolation = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
};

// TM_GUEST_DIR (development only): a directory of guest files (kernels, initial RAM disks, disk images) that the
// development server serves, read only and with range requests, under /@fs/<absolute path>, for machines that boot a
// kernel directly.
// (the config runs in Node; the project has no Node types, so the one variable read is declared here)
declare const process: { env: Record<string, string | undefined> };
const guestDir = process.env.TM_GUEST_DIR;

export default defineConfig({
  plugins: [solid()],
  server: { headers: isolation, fs: guestDir === undefined ? {} : { allow: ["../..", guestDir] } },
  preview: { headers: isolation },
  // Build output stays out of git, with the rest of the build products in the repository's target/.
  build: { target: "es2023", outDir: "../../target/webui", emptyOutDir: true },
});
