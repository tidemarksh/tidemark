// Runs a module the test linked and prints what its functions say, as JSON. A module that imports its memory (shared,
// 64-bit, as the kernel's) is given one.
import { readFileSync } from "node:fs";
const mod = new WebAssembly.Module(readFileSync(process.argv[2]));
const imports = {};
if (WebAssembly.Module.imports(mod).some((i) => i.name === "memory"))
  imports.env = { memory: new WebAssembly.Memory({ address: "i64", initial: 4n, maximum: 256n, shared: true }) };
const e = new WebAssembly.Instance(mod, imports).exports;
const out = {};
for (const f of ["run", "ksyms", "percpu_size", "percpu_big", "bss_size", "jif", "params", "sdata"])
  if (e[f]) out[f] = Number(e[f]());
console.log(JSON.stringify(out));
