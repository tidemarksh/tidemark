// Vite+ settings for the whole TypeScript workspace: formatting, linting, tests. Each package's own build settings
// are in its directory.
import { defineConfig } from "vite-plus";

export default defineConfig({
  // (apps/play/public/vm is a link to the VM app's built files)
  fmt: { printWidth: 120, ignorePatterns: ["apps/play/public/vm/**", "packages/sdk/dist/**"] },
  lint: {
    ignorePatterns: ["apps/play/public/vm/**", "packages/sdk/dist/**"],
    jsPlugins: [{ name: "vite-plus", specifier: "vite-plus/oxlint-plugin" }],
    rules: { "vite-plus/prefer-vite-plus-imports": "error" },
    options: { typeAware: true, typeCheck: true },
  },
  // (target/ holds fetched sources: EDK2, virglrenderer)
  test: { exclude: ["**/node_modules/**", "target/**"] },
});
