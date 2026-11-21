import { useLocation } from "@solidjs/router";
import { For, Loading, useContext } from "solid-js";

import { AppContext } from "../app.tsx";
import { STATE_LABELS } from "../format.ts";
import { DeviceIcon, MachinesIcon, NetworkIcon, StorageIcon } from "../icons.ts";

export function Tree() {
  const app = useContext(AppContext);
  const location = useLocation();
  const current = (path: string) => location.pathname === path;

  return (
    <ul class="tree-root">
      <li>
        <a href="#/host" class={["item", { selected: current("/host") }]}>
          <DeviceIcon />
          This device
        </a>
      </li>
      <li>
        <a href="#/" class={["item", { selected: current("/") }]}>
          <MachinesIcon />
          Virtual machines
        </a>
        <Loading fallback={<p class="item nested muted">Loading...</p>}>
          <ul>
            <For each={app.vms()} fallback={<li class="item nested muted">No machines yet</li>}>
              {(vm) => (
                <li>
                  <a
                    href={`#/vms/${vm.config.id}`}
                    class={["item", "nested", { selected: current(`/vms/${vm.config.id}`) }]}
                  >
                    <span
                      class={["dot", app.running[vm.config.id] ?? "stopped"]}
                      title={STATE_LABELS[app.running[vm.config.id] ?? "stopped"]}
                    />
                    {vm.config.name}
                  </a>
                </li>
              )}
            </For>
          </ul>
        </Loading>
      </li>
      <li>
        <a href="#/storage" class={["item", { selected: current("/storage") }]}>
          <StorageIcon />
          Storage
        </a>
      </li>
      <li>
        <a href="#/network" class={["item", { selected: current("/network") }]}>
          <NetworkIcon />
          Network
        </a>
      </li>
    </ul>
  );
}
