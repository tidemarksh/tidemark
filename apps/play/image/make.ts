// The editor's disk image: Debian 13 (its cloud image) with the guest agent, Code OSS's server and the tools a
// developer starts with. Made by booting it once as a light machine (the SDK in Node.js), then putting it back to its
// first boot (cloud-init clean: the page's cloud-init makes its user), and written compressed to public/images/.
//
//   pnpm image   (in apps/play; Code OSS's server first: public/code-oss-server-linux-x64.tar.gz)

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync } from "node:fs";

import { createMachine } from "@tidemarksh/sdk";

const DEBIAN = "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2";
const SERVER = new URL("../public/code-oss-server-linux-x64.tar.gz", import.meta.url).pathname;
const OUT = new URL("../public/images/", import.meta.url).pathname;
const IMAGE = `${OUT}debian-13-code-x86_64.qcow2`;
const WORK = `${OUT}work.qcow2`;
/** What the image has besides Debian's cloud image: the agent, and a developer's first tools. */
const PACKAGES = ["qemu-guest-agent", "git", "build-essential", "curl"];

const say = (text: string) => process.stderr.write(`[image] ${text}\n`);
if (!existsSync(SERVER)) throw new Error(`no ${SERVER}: Code OSS's server is built first`);
mkdirSync(OUT, { recursive: true });
rmSync(WORK, { force: true });

const vm = await createMachine({
  kind: "x86_64-light",
  cpus: 4,
  memoryMib: 4096,
  disks: [{ image: process.argv[2] ?? DEBIAN, sizeGib: 16, keepAt: WORK }],
  cloudInit: {
    userData: `#cloud-config\npackages: [${PACKAGES.join(", ")}]\nruncmd:\n  - [systemctl, start, qemu-guest-agent]\n`,
  },
});
const started = Date.now();
await vm.start();
say("installing the packages (cloud-init)");
for (;;) {
  try {
    await vm.exec("/bin/true");
    break;
  } catch {
    if (Date.now() - started > 1_800_000) throw new Error("the agent did not come in 30 minutes");
  }
}
const run = async (script: string) => {
  const r = await vm.exec("/bin/sh", ["-c", script]);
  if (r.code !== 0) throw new Error(`${script}: ${new TextDecoder().decode(r.stderr)}`);
};
await run("cloud-init status --wait > /dev/null; true");
say(`packages in after ${Math.round((Date.now() - started) / 1000)} s; Code OSS's server`);
await vm.writeFile("/tmp/server.tar.gz", readFileSync(SERVER));
await run("mkdir -p /opt/code-oss && tar -xzf /tmp/server.tar.gz -C /opt/code-oss && rm /tmp/server.tar.gz");
say("back to the first boot");
await run("apt-get clean && cloud-init clean --logs --machine-id --seed && sync");
const stopped = new Promise<void>((resolve) => vm.on("state", (s) => s === "stopped" && resolve()));
void vm.exec("/bin/sh", ["-c", "sleep 1; systemctl poweroff"]).catch(() => {});
await Promise.race([stopped, new Promise((resolve) => setTimeout(resolve, 120_000))]);
vm.dispose();

say("compressing");
rmSync(IMAGE, { force: true });
execFileSync("qemu-img", ["convert", "-c", "-O", "qcow2", WORK, IMAGE], { stdio: "inherit" });
rmSync(WORK, { force: true });
say(`${IMAGE} in ${Math.round((Date.now() - started) / 1000)} s`);
process.exit(0);
