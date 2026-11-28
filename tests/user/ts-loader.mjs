// Node.js runs the page's TypeScript (packages/user, packages/engine) as the browser's build does: transformed by Vite's
// own transformer (Oxc), not by Node's type stripping, which does not take all of TypeScript (parameter properties).
// `node --import ./tests/user/ts-loader.mjs ...`; each Worker takes the same option and so the same hook.
import { register } from "node:module";

register(new URL("./ts-hooks.mjs", import.meta.url));
