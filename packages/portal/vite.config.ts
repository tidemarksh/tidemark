import { type Plugin, defineConfig } from "vite-plus";

// Every path of a portal is the guest's: the portal's own files are under /__tidemark/ (the page, its script, the
// Service Worker, whose scope is still the whole origin). A server of the built site answers every other path with
// the page (index.html), and /__tidemark/sw.js with `Service-Worker-Allowed: /`.
const BASE = "/__tidemark/";

/** In development, every path that is not the portal's own is the page, as the built site's server does. */
function everyPathIsThePage(): Plugin {
  return {
    name: "tidemark-portal-page",
    configureServer(server) {
      server.middlewares.use((req, _res, next) => {
        if (req.url !== undefined && !req.url.startsWith(BASE)) req.url = BASE;
        next();
      });
    },
  };
}

export default defineConfig({
  base: BASE,
  plugins: [everyPathIsThePage()],
  server: {
    host: "127.0.0.1",
    port: 5182,
    strictPort: true,
    // (a portal is <name>.portal.<site>: here the machine's pages are <app>.tm.localhost, of the same site)
    allowedHosts: [".portal.tm.localhost"],
    headers: { "Service-Worker-Allowed": "/" },
  },
  build: {
    target: "es2023",
    outDir: "../../target/portal",
    emptyOutDir: true,
    assetsDir: "",
    rollupOptions: {
      input: { index: "index.html", sw: "src/sw.ts" },
      output: { entryFileNames: (chunk) => (chunk.name === "sw" ? "sw.js" : "[name]-[hash].js") },
    },
  },
});
