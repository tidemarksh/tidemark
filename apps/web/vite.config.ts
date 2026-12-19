import { readFileSync } from "node:fs";
import solid from "@solidjs/vite-plugin";
import { defineConfig } from "vite-plus";

// The machine's workers share memory, which needs a cross-origin isolated page; what it embeds from the same site
// (Code OSS webviews, each on an origin of its own under the portal's wildcard name) says it may be.
const isolation = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
  "Cross-Origin-Resource-Policy": "same-site",
};

const https =
  process.env.VITE_DEV_CERT && process.env.VITE_DEV_KEY
    ? { cert: readFileSync(process.env.VITE_DEV_CERT), key: readFileSync(process.env.VITE_DEV_KEY) }
    : undefined;

export default defineConfig({
  plugins: [solid()],
  server: {
    headers: { ...isolation, "Service-Worker-Allowed": "/" },
    allowedHosts: true,
    proxy: {
      "/relay": {
        target: "ws://127.0.0.1:8765",
        ws: true,
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/relay/, "") || "/",
      },
    },
    ...(https ? { https } : {}),
  },
  preview: { headers: isolation },
  // In production builds (`cargo xtask dist`), large files (modules, prepared snapshots) come from VITE_TIDEMARK_ASSETS
  // / VITE_TIDEMARK_PREPARED and `code-oss` is copied into the output by `xtask dist`.
  publicDir: process.env.VITE_TIDEMARK_ASSETS ? false : "public",
  build: {
    target: "es2023",
    outDir: "../../target/web",
    emptyOutDir: true,
    rollupOptions: {
      input: {
        main: "index.html",
        editor: "editor.html",
        bridge: "portal-bridge.html",
        resources: "src/editor/resources-sw.ts",
      },
      output: {
        entryFileNames: (chunk) => (chunk.name === "resources" ? "editor-resources-sw.js" : "assets/[name]-[hash].js"),
      },
    },
  },
  worker: { format: "es" },
});
