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
    // An app is made from the SDK's public entries only (the layers: engine → SDK → apps; 2026-11-29): the packages
    // the SDK is made of are not an app's to use, so that what an app needs becomes the SDK's.
    overrides: [
      {
        files: ["apps/**"],
        rules: {
          "no-restricted-imports": [
            "error",
            {
              patterns: [
                {
                  group: ["@tidemarksh/*", "!@tidemarksh/sdk", "!@tidemarksh/sdk/*"],
                  message: "an app uses the SDK's public entries only (@tidemarksh/sdk, @tidemarksh/sdk/vm)",
                },
              ],
            },
          ],
        },
      },
    ],
  },
  // (target/ holds fetched sources: EDK2, virglrenderer)
  test: { exclude: ["**/node_modules/**", "target/**"] },
});
