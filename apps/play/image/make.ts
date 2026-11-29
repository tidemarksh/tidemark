// The editor's disk image: Debian 13 (its cloud image), set up so that booting it is all the page does. Its user dev
// (no password: nobody logs in; sudo without one), Code OSS's server started by systemd as dev on port 8000, the
// network by DHCP on any card, and nothing else at boot: no cloud-init, no ssh, no apt in the background. Made by
// booting the cloud image once as a light machine (the SDK in Node.js; the guest agent carries the server in and goes
// when done), and written compressed to public/images/.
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
/** What the image has besides Debian's cloud image: a developer's first tools (and, while it is made, the agent). */
const PACKAGES = ["git", "build-essential", "curl", "sudo"];

const SERVICE = `[Unit]
Description=Code OSS's server, for the editor in the page
After=network.target

[Service]
User=dev
WorkingDirectory=/home/dev
ExecStart=/opt/code-oss/bin/code-server-oss --host 0.0.0.0 --port 8000 --without-connection-token --accept-server-license-terms
Restart=on-failure

[Install]
WantedBy=multi-user.target
`;
const NETWORK = `[Match]
Name=en* eth*

[Network]
DHCP=ipv4
`;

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
    userData: `#cloud-config\npackages: [qemu-guest-agent, ${PACKAGES.join(", ")}]\nruncmd:\n  - [systemctl, start, qemu-guest-agent]\n`,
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
  const out = new TextDecoder().decode(r.stdout).trim();
  if (r.code !== 0) throw new Error(`${script}: ${new TextDecoder().decode(r.stderr)}`);
  return out;
};
await run("cloud-init status --wait > /dev/null; true");
say(`packages in after ${Math.round((Date.now() - started) / 1000)} s; Code OSS's server`);
await vm.writeFile("/tmp/server.tar.gz", readFileSync(SERVER));
await run("mkdir -p /opt/code-oss && tar -xzf /tmp/server.tar.gz -C /opt/code-oss && rm /tmp/server.tar.gz");

say("the user, the server's service, the network");
await vm.writeFile("/etc/systemd/system/code-oss.service", SERVICE);
await vm.writeFile("/etc/systemd/network/80-dhcp.network", NETWORK);
await vm.writeFile("/etc/sudoers.d/dev", "dev ALL=(ALL) NOPASSWD:ALL\n");
await run(
  [
    "useradd -m -s /bin/bash dev",
    "passwd -l dev",
    "chmod 440 /etc/sudoers.d/dev",
    "echo tidemark > /etc/hostname",
    "printf '127.0.0.1 localhost\\n127.0.1.1 tidemark\\n' > /etc/hosts",
    // (cloud-init's network settings name the card it was made with)
    "rm -f /etc/netplan/*.yaml",
    "systemctl enable code-oss systemd-networkd",
    "systemctl disable ssh apt-daily.timer apt-daily-upgrade.timer unattended-upgrades 2>/dev/null; true",
    "touch /etc/cloud/cloud-init.disabled",
    "cloud-init clean --logs --seed",
  ].join(" && "),
);
say(`resolv.conf: ${await run("readlink -f /etc/resolv.conf; systemctl is-enabled systemd-resolved 2>&1; true")}`);

say("the agent goes; the machine stops");
const stopped = new Promise<void>((resolve) => vm.on("state", (s) => s === "stopped" && resolve()));
// (outside the agent's service, which the purge stops)
await run(
  "systemd-run --no-block sh -c 'sleep 1; apt-get purge -y -qq qemu-guest-agent; apt-get autoremove -y -qq; apt-get clean; rm -rf /var/lib/apt/lists/*; sync; systemctl poweroff'",
);
await Promise.race([stopped, new Promise((resolve) => setTimeout(resolve, 300_000))]);
vm.dispose();

say("compressing");
rmSync(IMAGE, { force: true });
execFileSync("qemu-img", ["convert", "-c", "-O", "qcow2", WORK, IMAGE], { stdio: "inherit" });
rmSync(WORK, { force: true });
say(`${IMAGE} in ${Math.round((Date.now() - started) / 1000)} s`);
process.exit(0);
