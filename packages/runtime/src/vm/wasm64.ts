// The VM's module runs on a 64-bit memory (design: memory-ja.md), so its pointers and sizes are i64 values, which
// JavaScript sees as BigInts. Here they become plain numbers both ways: no address or size the VM hands across
// reaches 2^53 (the memory holds 16 GiB at most), and no other 64-bit integer crosses the boundary (offsets go as
// f64). The module's function types are read from its bytes; only the functions with an i64 in their type are
// wrapped. The runtime functions translated code imports are the module's exports themselves, unwrapped (wasm calls
// wasm, with i64 values).

/** A function type: its parameters' and results' value types (the binary format's bytes). */
interface Signature {
  params: number[];
  results: number[];
}

/** The types of the module's functions that have an i64: imports by "module.name", exports by name. */
export interface Signatures {
  imports: Record<string, Signature>;
  exports: Record<string, Signature>;
}

const I64 = 0x7e;

/** Read the function types of the imports and exports of a module's bytes. */
export function signatures(bytes: Uint8Array): Signatures {
  let at = 8;
  const u = () => {
    let v = 0;
    let shift = 0;
    for (;;) {
      const b = bytes[at++];
      v += (b & 0x7f) * 2 ** shift;
      shift += 7;
      if (b < 0x80) return v;
    }
  };
  const name = () => {
    const n = u();
    const s = new TextDecoder().decode(bytes.subarray(at, at + n));
    at += n;
    return s;
  };
  const limits = () => {
    const flags = bytes[at++];
    u();
    if (flags & 1) u();
  };
  const types: Signature[] = [];
  // every function's type, in index order: imported functions first
  const functionTypes: Signature[] = [];
  const out: Signatures = { imports: {}, exports: {} };
  const keep = (map: Record<string, Signature>, key: string, t: Signature | undefined) => {
    if (t !== undefined && (t.params.includes(I64) || t.results.includes(I64))) map[key] = t;
  };
  while (at < bytes.length) {
    const id = bytes[at++];
    const size = u();
    const end = at + size;
    if (id === 1) {
      for (let n = u(); n > 0; n--) {
        if (bytes[at++] !== 0x60) throw new Error("the VM's module has a type that is not a function's");
        const params = Array.from({ length: u() }, () => bytes[at++]);
        const results = Array.from({ length: u() }, () => bytes[at++]);
        types.push({ params, results });
      }
    } else if (id === 2) {
      for (let n = u(); n > 0; n--) {
        const key = `${name()}.${name()}`;
        const kind = bytes[at++];
        if (kind === 0) {
          const t = types[u()];
          keep(out.imports, key, t);
          functionTypes.push(t);
        } else if (kind === 1) {
          at++;
          limits();
        } else if (kind === 2) limits();
        else if (kind === 3) at += 2;
        else throw new Error(`the VM's module imports something of kind ${kind}`);
      }
    } else if (id === 3) {
      for (let n = u(); n > 0; n--) functionTypes.push(types[u()]);
    } else if (id === 7) {
      for (let n = u(); n > 0; n--) {
        const key = name();
        const kind = bytes[at++];
        const index = u();
        if (kind === 0) keep(out.exports, key, functionTypes[index]);
      }
    }
    at = end;
  }
  return out;
}

/** The imports, each function with an i64 wrapped: its i64 arguments as numbers, its i64 result as a BigInt. */
export function adaptImports(imports: WebAssembly.Imports, sigs: Signatures): WebAssembly.Imports {
  const out: WebAssembly.Imports = {};
  for (const [module, fields] of Object.entries(imports)) {
    const adapted: WebAssembly.ModuleImports = {};
    for (const [field, value] of Object.entries(fields)) {
      const t = sigs.imports[`${module}.${field}`];
      if (t === undefined || typeof value !== "function") {
        adapted[field] = value;
        continue;
      }
      const f = value as (...args: unknown[]) => unknown;
      adapted[field] = (...args: unknown[]) => {
        for (let k = 0; k < t.params.length; k++) if (t.params[k] === I64) args[k] = Number(args[k]);
        const r = f(...args);
        return t.results[0] === I64 ? BigInt(r as number) : r;
      };
    }
    out[module] = adapted;
  }
  return out;
}

/** The exports, each function with an i64 wrapped: numbers given as BigInts, an i64 result as a number. */
export function adaptExports(exports: WebAssembly.Exports, sigs: Signatures): Record<string, any> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(exports)) {
    const t = sigs.exports[key];
    if (t === undefined || typeof value !== "function") {
      out[key] = value;
      continue;
    }
    const f = value as (...args: unknown[]) => unknown;
    out[key] = (...args: unknown[]) => {
      for (let k = 0; k < t.params.length; k++) {
        if (t.params[k] === I64 && typeof args[k] !== "bigint") args[k] = BigInt(args[k] as number);
      }
      const r = f(...args);
      return t.results[0] === I64 ? Number(r as bigint) : r;
    };
  }
  return out;
}

/** A 64-bit shared memory of `initial` pages, growing to `maximum` pages (16 GiB, V8's most, unless said). */
export function memory64(initial: number, maximum = 262144): WebAssembly.Memory {
  return new WebAssembly.Memory({
    address: "i64",
    initial: BigInt(initial),
    maximum: BigInt(maximum),
    shared: true,
  } as unknown as WebAssembly.MemoryDescriptor);
}

/** A global's value as a number (an i64 global's value is a BigInt). */
export function value(g: WebAssembly.Global): number {
  return Number(g.value);
}
