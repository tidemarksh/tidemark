// The hook of ts-loader.mjs: a .ts module's source, as JavaScript.
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { transformWithOxc } from "vite-plus";

export async function load(url, context, next) {
  if (!url.startsWith("file:") || !url.endsWith(".ts")) return next(url, context);
  const path = fileURLToPath(url);
  const out = await transformWithOxc(await readFile(path, "utf8"), path, { lang: "ts" });
  return { format: "module", source: out.code, shortCircuit: true };
}
