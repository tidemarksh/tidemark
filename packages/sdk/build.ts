// The npm packages (`pnpm build` here, into packages/sdk/dist), of one version, after the modules are built into
// target/modules (cargo xtask wasm, wasm user, linux <isa> for each instruction set, firmware, gpu):
//
// - dist/sdk, @tidemarksh/sdk: every package the SDK is made of, each TypeScript file turned into JavaScript (Oxc, as
//   Vite does) with its declarations (tsc), in the layout of the repository, so that the relative paths the sources
//   use hold (the workers' among them: `new URL("./cpu.ts", import.meta.url)`); their imports of each other become
//   relative paths, `.ts` becomes `.js`. No bundler: a page's build (or none) and Node.js load it as it is. And
//   modules/: target/modules but the kernels.
// - dist/linux-<isa>, @tidemarksh/linux-<isa>: each instruction set's kernels (vmlinux.wasm, vmlinux-64.wasm) with
//   their license and notice, apart because the packages jsDelivr serves hold at most 150 MB.

import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative } from "node:path";
import { transformWithOxc } from "vite-plus";

import { kernelPackage } from "./src/assets.ts";

const ROOT = new URL("../../", import.meta.url).pathname;
const DIST = new URL("./dist/", import.meta.url).pathname;
const OUT = join(DIST, "sdk");
const MODULES = join(ROOT, "target/modules");
/** A kernels' package's files, in target/modules/user/<isa>/ (the rest there, machine.json, stays in the SDK's). */
const KERNEL_FILES = ["vmlinux.wasm", "vmlinux-64.wasm", "COPYING", "LICENSES", "NOTICE.txt"];

const sdk = JSON.parse(readFileSync(join(ROOT, "packages/sdk/package.json"), "utf8"));
/** The instruction sets of the light kinds built: each a kernels' package. */
const isas = readdirSync(join(MODULES, "user"), { withFileTypes: true })
  .filter((d) => d.isDirectory())
  .map((d) => d.name);
for (const file of [
  "machines.json",
  "user/machines.json",
  "tidemark-unzstd.wasm",
  ...isas.flatMap((i) => KERNEL_FILES.map((f) => `user/${i}/${f}`)),
]) {
  if (!existsSync(join(MODULES, file))) {
    throw new Error(
      `target/modules/${file} is missing: build the modules first (cargo xtask wasm, wasm user, linux <isa> for each instruction set, firmware, gpu)`,
    );
  }
}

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

rmSync(DIST, { recursive: true, force: true });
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

// the package's version, where its modules are looked for (src/assets.ts)
const assets = join(OUT, "packages/sdk/src/assets.js");
const unset = "export const PACKAGED = undefined;";
if (!readFileSync(assets, "utf8").includes(unset)) throw new Error(`${assets} does not say \`${unset}\``);
writeFileSync(
  assets,
  readFileSync(assets, "utf8").replace(unset, `export const PACKAGED = ${JSON.stringify(sdk.version)};`),
);

// the modules, but the kernels
cpSync(MODULES, join(OUT, "modules"), {
  recursive: true,
  // (the kernels go in their own packages; what was put beside the modules by hand while measuring, tmp-*, stays out)
  filter: (from) =>
    !isas.some((i) => KERNEL_FILES.some((f) => from === join(MODULES, "user", i, f))) &&
    !basename(from).startsWith("tmp-"),
});

// the package's own description: its entries in the layout above
const entry = (path: string) => `./packages/sdk/${path}`;
const repository = (directory: string) => ({
  type: "git",
  url: "git+https://github.com/tidemarksh/tidemark.git",
  directory,
});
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
      // (a bin's path without "./": npm 11 takes "./" there for an error and corrects it on publish)
      bin: { tidemark: entry("src/node/cli.js").slice(2) },
      dependencies: Object.fromEntries(isas.map((i) => [kernelPackage(i), sdk.version])),
      repository: repository("packages/sdk"),
    },
    null,
    2,
  )}\n`,
);
cpSync(join(ROOT, "packages/sdk/README.md"), join(OUT, "README.md"));
for (const license of ["LICENSE-MIT", "LICENSE-APACHE"]) cpSync(join(ROOT, license), join(OUT, license));

// each instruction set's kernels
for (const isa of isas) {
  const dir = join(DIST, `linux-${isa}`);
  mkdirSync(dir, { recursive: true });
  for (const f of KERNEL_FILES) cpSync(join(MODULES, "user", isa, f), join(dir, f), { recursive: true });
  writeFileSync(
    join(dir, "package.json"),
    `${JSON.stringify(
      {
        name: kernelPackage(isa),
        version: sdk.version,
        description: `The Linux kernel for WebAssembly (${isa}) that @tidemarksh/sdk's light machines run.`,
        license: "GPL-2.0-only WITH Linux-syscall-note",
        repository: repository("third_party/linux"),
      },
      null,
      2,
    )}\n`,
  );
  writeFileSync(
    join(dir, "README.md"),
    `# ${kernelPackage(isa)}\n\nThe kernels of @tidemarksh/sdk's ${isa} light machines, of its version: vmlinux.wasm (for a machine of at most 4 GiB) and vmlinux-64.wasm. @tidemarksh/sdk depends on this package and reads them; it is not used by itself.\n\n${readFileSync(join(dir, "NOTICE.txt"), "utf8")}`,
  );
}
console.log(
  `${DIST}: @tidemarksh/sdk (${sources.length} files of ${packages.size} packages, and modules/), ${isas.map((i) => kernelPackage(i)).join(", ")}`,
);
