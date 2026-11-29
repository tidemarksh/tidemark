import { defineConfig } from "vite-plus";

// The machine's workers share memory, which needs a cross-origin isolated page.
const isolation = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
};

export default defineConfig({
  server: { headers: isolation },
  preview: { headers: isolation },
  // the machines' modules, firmware and kernels, as the VM app serves them
  publicDir: "../vm/public",
  build: {
    target: "es2023",
    outDir: "../../target/play",
    emptyOutDir: true,
    rollupOptions: { input: { main: "index.html", code: "code.html" } },
  },
  worker: { format: "es" },
});
