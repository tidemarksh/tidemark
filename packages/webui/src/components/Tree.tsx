import { useLocation } from "@solidjs/router";
import { For, Loading, useContext } from "solid-js";

import { AppContext } from "../app.tsx";
import { STATE_LABELS } from "../format.ts";

export function Tree() {
  const app = useContext(AppContext);
  const location = useLocation();
  const current = (path: string) => location.pathname === path;

  return (
    <ul class="tree-root">
      <li>
        <a href="#/host" class={{ selected: current("/host") }}>
          This device
        </a>
      </li>
      <li>
        <a href="#/" class={{ selected: current("/") }}>
          Virtual machines
        </a>
        <Loading fallback={<p class="muted indent">Loading...</p>}>
          <ul>
            <For each={app.vms()} fallback={<li class="muted indent">No machines yet</li>}>
              {(vm) => (
                <li>
                  <a href={`#/vms/${vm.config.id}`} class={{ selected: current(`/vms/${vm.config.id}`) }}>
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
        <a href="#/storage" class={{ selected: current("/storage") }}>
          Storage
        </a>
      </li>
    </ul>
  );
}
