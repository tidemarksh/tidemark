// The portal's own page: it answers every path until the Service Worker does. It keeps which page opened this
// portal (its bridge page, given once in the address, if it is one of the pages that may), puts the Service Worker in,
// gives it a connection to the machine's tab, and loads the page again: the guest's this time.

import { PAGES, portalName } from "./config.ts";
import { pageMain } from "./page.ts";

const say = (text: string) => {
  document.getElementById("say")!.textContent = text;
};

async function open(): Promise<void> {
  const here = new URL(location.href);
  const given = here.searchParams.get("tidemark-bridge");
  if (given !== null) {
    if (!PAGES.includes(new URL(given).origin)) {
      say(`${new URL(given).origin} may not open portals here.`);
      return;
    }
    localStorage.setItem("tidemark-bridge", given);
    here.searchParams.delete("tidemark-bridge");
    history.replaceState(null, "", here.href);
  }
  if (localStorage.getItem("tidemark-bridge") === null) {
    say("Open this portal from the page that runs the machine.");
    return;
  }
  if (!("serviceWorker" in navigator)) {
    say("This browser runs no Service Worker here, which the portal needs.");
    return;
  }
  if (portalName(location.host) === "") {
    say(`${location.host} is not a portal's address here.`);
    return;
  }
  pageMain(portalName(location.host));
  const worker = import.meta.env.DEV ? "/__tidemark/src/sw.ts" : "/__tidemark/sw.js";
  await navigator.serviceWorker.register(worker, { type: "module", scope: "/" });
  await navigator.serviceWorker.ready;
  if (navigator.serviceWorker.controller === null) {
    await new Promise((resolve) =>
      navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true }),
    );
  }
  const portal = (window as unknown as { __tidemarkPortal: { connect(): Promise<MessagePort | null> } })
    .__tidemarkPortal;
  const port = await portal.connect();
  if (port === null) {
    say("The machine's tab is not reachable: open the portal again from it.");
    return;
  }
  const taken = new Promise((resolve) =>
    navigator.serviceWorker.addEventListener("message", (e: MessageEvent<{ type?: string }>) => {
      if (e.data?.type === "port-taken") resolve(undefined);
    }),
  );
  navigator.serviceWorker.controller!.postMessage({ type: "port" }, [port]);
  await taken;
  location.reload();
}

void open();
