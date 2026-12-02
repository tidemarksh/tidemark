import { defineConfig } from "vite-plus";

// The machine's workers share memory, which needs a cross-origin isolated page.
const isolation = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
};

export default defineConfig({
  // (in development the page is also play.tm.localhost: of the same site as the portals, <name>.portal.tm.localhost)
  server: { headers: isolation, allowedHosts: ["play.tm.localhost"] },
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
      },
    },
  },
  worker: { format: "es" },
});
