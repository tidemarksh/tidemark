# @tidemarksh/sdk

Run Tidemark machines from your own code: unmodified x86-64 and Arm64 operating systems in a web page, and light
Linux machines in a web page or in Node.js.

```ts
import { createMachine } from "@tidemarksh/sdk";

const vm = await createMachine({
  kind: "x86_64-light",
  disks: [
    { image: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2", sizeGib: 16 },
  ],
  cloudInit: { user: "dev", password: "dev" },
});
await vm.start();
```

`npx @tidemarksh/sdk` runs a light Debian machine in your terminal; `tidemark prepare` makes a machine a page resumes
instead of booting.

Documentation: [the SDK](https://github.com/tidemarksh/tidemark/blob/main/docs/sdk/README.md),
[the `tidemark` command](https://github.com/tidemarksh/tidemark/blob/main/docs/cli/README.md).

License: MIT or Apache-2.0.
