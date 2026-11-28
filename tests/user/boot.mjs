// Boots the Linux kernel for wasm (third_party/linux) on one CPU in Node.js, as far as it goes, and prints its console.
// `node tests/user/boot.mjs <directory of the kernels> [MiB] [command line]`. The kernel is the page's guest: it asks for
// what it needs through its imports (module "host"); everything else is in the guest's memory, which is all the
// kernel's. As for a machine: a guest's memory of at most 4 GiB is a 32-bit memory, with the kernel for it
// (vmlinux.wasm); a larger one is a 64-bit memory (vmlinux-64.wasm).
import { readFileSync } from "node:fs";
import { join } from "node:path";

const [dir, mib = "256", cmdline = ""] = process.argv.slice(2);
const bytes = Number(mib) * 1024 * 1024;
const wide = bytes > 2 ** 32;
const file = join(dir, wide ? "vmlinux-64.wasm" : "vmlinux.wasm");
const pages = bytes / 65536;
const memory = wide
  ? new WebAssembly.Memory({ address: "i64", initial: BigInt(pages), maximum: BigInt(pages), shared: true })
  : new WebAssembly.Memory({ initial: pages, maximum: pages, shared: true });
process.stdout.write(`[host] ${file.split("/").pop()} on a ${wide ? 64 : 32}-bit memory of ${mib} MiB\n`);

// the guest's memory as a byte copy (TextDecoder does not read shared memory)
const copy = (ptr, n) => new Uint8Array(memory.buffer, Number(ptr), Number(n)).slice();
const decoder = new TextDecoder();

class Stop extends Error {}
const host = {
  console_write: (ptr, n) => process.stdout.write(decoder.decode(copy(ptr, n))),
  time_ns: () => process.hrtime.bigint(),
  stop: (how) => {
    throw new Stop(["power off", "halt", "restart"][how] ?? `stop ${how}`);
  },
  stack_trace: () => process.stdout.write(`${new Error("the stack").stack}\n`),
  switch_task: () => {
    throw new Error("the kernel switches tasks: not yet (the next step)");
  },
};

const module = new WebAssembly.Module(readFileSync(file));
const kernel = new WebAssembly.Instance(module, { env: { memory }, host }).exports;
const line = new TextEncoder().encode(cmdline);
new Uint8Array(memory.buffer).set([...line, 0], Number(kernel.wasm_command_line()));
try {
  kernel.wasm_boot(BigInt(bytes));
} catch (e) {
  process.stdout.write(`\n[host] the kernel stopped: ${e instanceof Stop ? e.message : e.stack}\n`);
  process.exitCode = e instanceof Stop ? 0 : 1;
}
