// The demos' page: one machine for both demos, resumed from where it was prepared (the demos' machine: image/Dockerfile,
// `pnpm image`, booted until it was ready and suspended there, `pnpm prepare-demo`). The tree on the left switches
// what the rest shows (the address's #): Docker (the machine's console, a real shell; nginx run in a container and
// opened in a portal, a tab of its own on an origin of its own) and the editor (Code OSS in a frame, its server in the
// same machine). What Tidemark is, and the way to the rest of it, is the entry page's (tidemark.sh).

import { type TerminalLike, createMachine, openPortal, prepared } from "@tidemarksh/sdk";
import { WTerm } from "@wterm/dom";
import "@wterm/dom/src/terminal.css";

import { offerEditorHost } from "./editor/host.ts";
import "./index.css";
import { portalSite } from "./portal-site.ts";
import { ASSETS, PREPARED, RELAY } from "./site.ts";

/** the port nginx is published on in the guest */
const NGINX = 8080;
/** the port of the editor's server in the guest */
const EDITOR = 8000;
const params = new URLSearchParams(location.search);
const status = document.querySelector<HTMLElement>("#status")!;
const run = document.querySelector<HTMLButtonElement>("#run")!;
const open = document.querySelector<HTMLAnchorElement>("#open")!;
const editor = document.querySelector<HTMLElement>("#editor")!;
const seconds = (since: number) => `${((performance.now() - since) / 1000).toFixed(1)} s`;
const say = (text: string) => {
  status.textContent = text;
  console.info(`[play] ${(performance.now() / 1000).toFixed(1)} s: ${text}`);
};

// The views: the one the address names, and the tree's item for it.
const VIEWS = ["docker", "editor"];
let machineRuns: () => void;
const running = new Promise<void>((resolve) => (machineRuns = resolve));
function show() {
  const named = location.hash.replace(/^#\/?/, "");
  const view = VIEWS.includes(named) ? named : "docker";
  for (const v of document.querySelectorAll(".view")) v.classList.toggle("shown", v.id === view);
  for (const a of document.querySelectorAll(".item.nested[data-view]"))
    a.classList.toggle("selected", a.getAttribute("data-view") === view);
  // (the editor's frame, made the first time it is shown, once the machine runs; kept after)
  if (view === "editor" && editor.childElementCount === 0) {
    void running.then(() => {
      const frame = document.createElement("iframe");
      frame.className = "editor-frame";
      frame.title = "Code OSS";
      frame.allow = "clipboard-read; clipboard-write";
      frame.src = "/editor.html";
      editor.append(frame);
    });
  }
}
addEventListener("hashchange", show);
show();

// The machine's console, in a terminal.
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

say("Starting");
const vm = await createMachine(
  await prepared(params.get("prepared") ?? `${PREPARED}demo/`, {
    net: { relay: params.get("relay") ?? RELAY },
    assets: ASSETS,
  }),
);
vm.attachTerminal(terminal);
offerEditorHost(vm, EDITOR);
await vm.start();
// (the guest agent answers once the resumed guest runs again)
for (;;) {
  try {
    await vm.exec("/bin/true");
    break;
  } catch {
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
}
say(`Running · up ${seconds(0)} after the page opened`);
for (const dot of document.querySelectorAll(".machine-dot")) dot.classList.remove("off");
run.disabled = false;
machineRuns!();
// (the shell was waiting at its prompt when the machine was saved: a fresh prompt, and what the machine is)
for (const listener of typed) listener("\runame -sm && docker --version\r");

run.onclick = async () => {
  run.disabled = true;
  const clicked = performance.now();
  say("Starting nginx in a container");
  const command = `docker run -d --rm --name web -p ${NGINX}:80 nginx:alpine`;
  const r = await vm.exec("/bin/sh", ["-c", `docker rm -f web >/dev/null 2>&1; ${command}`]);
  if (r.code !== 0) {
    say(`docker run failed (exit ${r.code}): ${new TextDecoder().decode(r.stderr).trim()}`);
    run.disabled = false;
    return;
  }
  // (nginx answers a moment after its container starts)
  for (;;) {
    try {
      if ((await vm.port(NGINX).fetch("/", { signal: AbortSignal.timeout(2000) })).ok) break;
    } catch {
      // not yet
    }
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  open.href = openPortal(vm, NGINX, portalSite === undefined ? {} : { site: portalSite }).url;
  open.hidden = false;
  run.disabled = false;
  run.textContent = "Run it again";
  say(`Running · nginx answers, ${seconds(clicked)} after the click`);
};
