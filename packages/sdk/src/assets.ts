// Where the kinds' modules, firmware and kernels are when `assets` is not given. From the repository's sources: a
// page's own site, or in Node.js the build's target/modules. In the npm package, build.ts writes the package's version
// here: its modules are in the package (modules/), and each instruction set's kernels in a package of their own
// (@tidemarksh/linux-<isa>: npm packages that jsDelivr serves hold at most 150 MB); a page reads them from jsDelivr,
// Node.js from node_modules.
export const PACKAGED: string | undefined = undefined;

/** The npm package of an instruction set's kernels (vmlinux.wasm, vmlinux-64.wasm at its root). */
export const kernelPackage = (isa: string) => `@tidemarksh/linux-${isa}`;

/** jsDelivr's copy of a package of this version. */
export const jsdelivr = (name: string, version: string) => `https://cdn.jsdelivr.net/npm/${name}@${version}/`;
