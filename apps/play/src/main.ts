// A light Debian machine made with the SDK: its console in a terminal, and a command run in the guest through its
// agent. `?kind=`, `?image=` (a cloud image's URL) and `?relay=` choose another.
import { type TerminalLike, createMachine, opfs } from "@tidemarksh/sdk";
import { WTerm } from "@wterm/dom";
import "@wterm/dom/src/terminal.css";

import { ASSETS, RELAY } from "./site.ts";

const DEBIAN = "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2";
const params = new URLSearchParams(location.search);
const status = document.querySelector("#status")!;
const output = document.querySelector("#output")!;
const run = document.querySelector<HTMLButtonElement>("#run")!;
const serve = document.querySelector<HTMLButtonElement>("#serve")!;

const typed = new Set<(data: string) => void>();
const term = new WTerm(document.querySelector<HTMLElement>("#terminal")!, {
  cursorBlink: true,
  onData: (data) => {
    for (const listener of typed) listener(data);
  },
});
await term.init();
const terminal: TerminalLike = {
  write: (data) => term.write(data),
  onData: (listener) => {
    typed.add(listener);
    return { dispose: () => typed.delete(listener) };
  },
  get cols() {
    return term.cols;
  },
  get rows() {
    return term.rows;
  },
};

status.textContent = "making the machine (the first time, its image is fetched)";
// (the disk is kept in this browser: a page that loads again goes on with it)
const kind = params.get("kind") ?? "x86_64-light";
const vm = await createMachine({
  kind,
  disks: [{ image: params.get("image") ?? DEBIAN, sizeGib: 16, at: opfs(`play/${kind}/disk.qcow2`) }],
  cloudInit: { user: "dev", password: "dev" },
  net: { relay: params.get("relay") ?? RELAY },
  assets: ASSETS,
});
vm.on("state", (state) => (status.textContent = state));
vm.attachTerminal(terminal);
await vm.start();
run.disabled = false;
serve.disabled = false;
serve.onclick = async () => {
  output.textContent = "serving…";
  try {
    // (a server in the background: the command ends at once)
    await vm.exec("/bin/sh", ["-c", "nohup python3 -m http.server 8000 --directory /etc > /dev/null 2>&1 &"]);
    await new Promise((resolve) => setTimeout(resolve, 2000));
    const r = await vm.port(8000).fetch("/hostname");
    output.textContent = `HTTP ${r.status}: ${await r.text()}`;
  } catch (e) {
    output.textContent = `the guest's server did not answer: ${String(e)}`;
  }
};
run.onclick = async () => {
  output.textContent = "running…";
  try {
    const r = await vm.exec("/bin/uname", ["-a"]);
    output.textContent = `exit ${r.code}: ${new TextDecoder().decode(r.stdout)}`;
  } catch (e) {
    output.textContent = `the agent did not answer: ${String(e)}`;
  }
};
