// Vite+ settings for the whole TypeScript workspace: formatting, linting, tests. Each package's own build settings
// are in its directory.
import { defineConfig } from "vite-plus";

export default defineConfig({
  fmt: { printWidth: 120 },
  lint: {
    jsPlugins: [{ name: "vite-plus", specifier: "vite-plus/oxlint-plugin" }],
    rules: { "vite-plus/prefer-vite-plus-imports": "error" },
    options: { typeAware: true, typeCheck: true },
  },
  // (target/ holds fetched toolchains, Emscripten's own tests among them)
  test: { exclude: ["**/node_modules/**", "target/**"] },
});
