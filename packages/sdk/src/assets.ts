// Where the kinds' modules, firmware and kernels are when `assets` is not given: in the npm package, those of its own
// version on the hosted site (build.ts writes the URL here: the package's code and the modules must be of one
// version); from the repository's sources, none (a page's own site, or in Node.js the VM app's build here).
export const HOSTED: string | undefined = undefined;
