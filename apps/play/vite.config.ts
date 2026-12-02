import { defineConfig } from "vite-plus";

// The machine's workers share memory, which needs a cross-origin isolated page; what it embeds from the same site (the
// editor's webviews, each on an origin of its own) says it may be.
const isolation = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
  "Cross-Origin-Resource-Policy": "same-site",
};

export default defineConfig({
  // (in development the page is also play.tm.localhost: of the same site as the portals, <name>.portal.tm.localhost;
  // the editor's webviews are <hash>.webview.play.tm.localhost)
  // (the editor's Service Worker is served from src/ in development, and controls /code...)
  server: {
    headers: { ...isolation, "Service-Worker-Allowed": "/" },
    allowedHosts: ["play.tm.localhost", ".webview.play.tm.localhost"],
  },
  preview: { headers: isolation },
  // (public/: the editor's Code OSS, built by `cargo xtask code-oss`, and its extension; the machines' modules,
  // firmware and kernels in vm/, a link to the VM app's)
  // (a build for the public site has its large files elsewhere: no public/ in it; `cargo xtask dist` adds the editor)
  publicDir: process.env.VITE_TIDEMARK_ASSETS ? false : "public",
  build: {
    target: "es2023",
    outDir: "../../target/play",
    emptyOutDir: true,
    rollupOptions: {
      input: {
        main: "index.html",
        sample: "sample.html",
        code: "code.html",
        docker: "docker.html",
        bridge: "portal-bridge.html",
        resources: "src/code/resources-sw.ts",
      },
      // (the editor's Service Worker at a fixed path, which the page registers)
      output: {
        entryFileNames: (chunk) => (chunk.name === "resources" ? "code-resources-sw.js" : "assets/[name]-[hash].js"),
      },
    },
  },
  worker: { format: "es" },
});
