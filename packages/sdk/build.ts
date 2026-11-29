// The npm package (`pnpm build` here, into packages/sdk/dist): every package the SDK is made of, each TypeScript file
// turned into JavaScript (Oxc, as Vite does) and its declarations (tsc), in the layout of the repository, so that the
// relative paths the sources use hold (the workers' among them: `new URL("./cpu.ts", import.meta.url)`). Their imports
// of each other become relative paths, and `.ts` becomes `.js`. No bundler: a page's build (or none) and Node.js load
// it as it is.

import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { transformWithOxc } from "vite-plus";

const ROOT = new URL("../../", import.meta.url).pathname;
const OUT = new URL("./dist/", import.meta.url).pathname;
/** The hosted site of the modules: each version's below it (`v0.1.0/`), as the release uploads them. */
const ASSETS = "https://assets.tidemark.sh/";

/** The packages the SDK is made of, by name: their directory and their exports (subpath to the source file). */
const packages = new Map<string, { dir: string; exports: Record<string, string> }>();
function take(dir: string) {
  const json = JSON.parse(readFileSync(join(ROOT, dir, "package.json"), "utf8")) as {
    name: string;
    exports: string | Record<string, string | Record<string, string>>;
    dependencies?: Record<string, string>;
  };
  if (packages.has(json.name)) return;
  const exports: Record<string, string> = {};
  const e = json.exports;
  if (typeof e === "string") exports["."] = e;
  else
    for (const [k, v] of Object.entries(e)) exports[k] = typeof v === "string" ? v : (v.default ?? Object.values(v)[0]);
  packages.set(json.name, { dir, exports });
  for (const dep of Object.keys(json.dependencies ?? {})) {
    const found = ["packages", "packages/io"]
      .flatMap((base) => readdirSync(join(ROOT, base)).map((d) => join(base, d)))
      .find((d) => {
        try {
          return JSON.parse(readFileSync(join(ROOT, d, "package.json"), "utf8")).name === dep;
        } catch {
          return false;
        }
      });
    if (found === undefined) throw new Error(`${json.name} depends on ${dep}, which is not in the repository`);
    take(found);
  }
}
take("packages/sdk");

/** The file `specifier` names from the file `from` (both under OUT), as a relative path with `.js`. */
function resolve(from: string, specifier: string): string {
  const m = /^(@tidemarksh\/[^/]+)(\/.*)?$/.exec(specifier);
  let target: string;
  if (m !== null) {
    const p = packages.get(m[1]);
    const sub = `.${m[2] ?? ""}`;
    if (p === undefined || p.exports[sub] === undefined) throw new Error(`${from}: ${specifier} is not exported`);
    target = join(OUT, p.dir, p.exports[sub]);
  } else {
    target = join(dirname(from), specifier);
  }
  let r = relative(dirname(from), target).replace(/\.ts$/, ".js");
  if (!r.startsWith(".")) r = `./${r}`;
  return r;
}

/** Imports and module URLs made to name the package's own files. */
function relink(file: string, code: string): string {
  const spec = (s: string) => (s.startsWith(".") || s.startsWith("@tidemarksh/") ? resolve(file, s) : s);
  return code
    .replace(/(\bfrom\s*|\bimport\s*\(\s*|\bimport\s+)(["'])([^"']+)\2/g, (_, a, q, s) => `${a}${q}${spec(s)}${q}`)
    .replace(
      /(new URL\(\s*)(["'])(\.[^"']+\.ts)\2(\s*,\s*import\.meta\.url)/g,
      (_, a, q, s, b) => `${a}${q}${spec(s)}${q}${b}`,
    );
}

function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

rmSync(OUT, { recursive: true, force: true });
const sources: string[] = [];
for (const { dir } of packages.values()) {
  for (const src of walk(join(ROOT, dir, "src"))) {
    if (!src.endsWith(".ts") || src.endsWith(".test.ts")) continue;
    sources.push(src);
    const out = join(OUT, relative(ROOT, src)).replace(/\.ts$/, ".js");
    mkdirSync(dirname(out), { recursive: true });
    const { code } = await transformWithOxc(readFileSync(src, "utf8"), src, { lang: "ts" });
    writeFileSync(out, relink(out, code));
  }
}

// the declarations (of every file: the public ones name the rest), relinked as the code is
const types = join(OUT, ".types");
execFileSync(
  join(ROOT, "node_modules/.bin/tsc"),
  [
    "--ignoreConfig",
    "--declaration",
    "--emitDeclarationOnly",
    "--allowImportingTsExtensions",
    "--skipLibCheck",
    "--strict",
    "--target",
    "ES2024",
    "--module",
    "ESNext",
    "--moduleResolution",
    "bundler",
    "--lib",
    "ES2024,DOM,DOM.Iterable,DOM.AsyncIterable,WebWorker.ImportScripts",
    "--types",
    "node",
    "--rootDir",
    ROOT,
    "--outDir",
    types,
    ...sources,
  ],
  // (here: the SDK's own @types/node)
  { cwd: join(ROOT, "packages/sdk"), stdio: "inherit" },
);
for (const d of walk(types)) {
  const out = join(OUT, relative(types, d));
  mkdirSync(dirname(out), { recursive: true });
  writeFileSync(out, relink(out, readFileSync(d, "utf8")));
}
rmSync(types, { recursive: true, force: true });

// the package's own description: its entries in the layout above
const sdk = JSON.parse(readFileSync(join(ROOT, "packages/sdk/package.json"), "utf8"));
// the modules of this version, on the hosted site (src/assets.ts)
writeFileSync(
  join(OUT, "packages/sdk/src/assets.js"),
  `export const HOSTED = ${JSON.stringify(`${ASSETS}v${sdk.version}/`)};\n`,
);
writeFileSync(join(OUT, "packages/sdk/src/assets.d.ts"), "export declare const HOSTED: string | undefined;\n");
const entry = (path: string) => `./packages/sdk/${path}`;
writeFileSync(
  join(OUT, "package.json"),
  `${JSON.stringify(
    {
      name: sdk.name,
      version: sdk.version,
      description: sdk.description,
      license: sdk.license,
      type: "module",
      exports: {
        ".": {
          node: { types: entry("src/node/index.d.ts"), default: entry("src/node/index.js") },
          types: entry("src/index.d.ts"),
          default: entry("src/index.js"),
        },
      },
      bin: { tidemark: entry("src/node/cli.js") },
      repository: { type: "git", url: "git+https://github.com/tidemarksh/tidemark.git", directory: "packages/sdk" },
    },
    null,
    2,
  )}\n`,
);
cpSync(join(ROOT, "packages/sdk/README.md"), join(OUT, "README.md"));
for (const license of ["LICENSE-MIT", "LICENSE-APACHE"]) cpSync(join(ROOT, license), join(OUT, license));
console.log(`${OUT}: ${sources.length} files of ${packages.size} packages`);
