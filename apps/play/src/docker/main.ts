// Docker: a light Debian machine with Docker in this tab, resumed from where it was prepared (image/docker.Dockerfile,
// `pnpm image-docker`, booted until nginx's image was loaded and suspended there: `pnpm prepare-docker`). The button
// runs `docker run` in the guest (through its guest agent); the container's server opens in a portal, a tab of its
// own on an origin of its own. The machine has no network beyond its own: everything it needs is in it.
import { createMachine, openPortal, prepared } from "@tidemarksh/sdk";

import { portalSite } from "../portal-site.ts";

const PREPARED = `${location.origin}/prepared/docker/`;
/** the port nginx is published on in the guest */
const PORT = 8080;
const params = new URLSearchParams(location.search);
const status = document.querySelector<HTMLElement>("#status")!;
const run = document.querySelector<HTMLButtonElement>("#run")!;
const open = document.querySelector<HTMLAnchorElement>("#open")!;
const output = document.querySelector<HTMLElement>("#output")!;
const decoder = new TextDecoder();
const seconds = (since: number) => `${((performance.now() - since) / 1000).toFixed(1)} s`;
const say = (text: string) => {
  status.textContent = text;
  console.info(`[docker] ${(performance.now() / 1000).toFixed(1)} s: ${text}`);
};

const vm = await createMachine(
  await prepared(params.get("prepared") ?? PREPARED, { assets: `${location.origin}/vm/` }),
);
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
say(`the machine runs (${seconds(0)} after the page opened)`);
run.disabled = false;

run.onclick = async () => {
  run.disabled = true;
  open.hidden = true;
  const clicked = performance.now();
  const command = `docker run -d --rm --name web -p ${PORT}:80 nginx:alpine`;
  output.textContent = `$ ${command}\n`;
  say("starting the container");
  const r = await vm.exec("/bin/sh", ["-c", `docker rm -f web >/dev/null 2>&1; ${command}`]);
  output.textContent += decoder.decode(r.stdout) + decoder.decode(r.stderr);
  if (r.code !== 0) {
    say(`docker run failed (exit ${r.code})`);
    run.disabled = false;
    return;
  }
  // (nginx answers a moment after its container starts)
  for (;;) {
    try {
      if ((await vm.port(PORT).fetch("/", { signal: AbortSignal.timeout(2000) })).ok) break;
    } catch {
      // not yet
    }
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  const portal = openPortal(vm, PORT, portalSite === undefined ? {} : { site: portalSite });
  open.href = portal.url;
  open.hidden = false;
  run.disabled = false;
  run.textContent = "Run it again";
  say(`nginx answers (${seconds(clicked)} after the click)`);
};
