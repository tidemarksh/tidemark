// The frame of the management tab: the top bar, the navigation tree on the left, the selected page, and the task bar
// at the bottom (as in ESXi's host client and Proxmox VE).

import { type ParentComponent, Show, createSignal } from "solid-js";

import { CreateVmDialog } from "../components/CreateVmDialog.tsx";
import { TaskBar } from "../components/TaskBar.tsx";
import { Tree } from "../components/Tree.tsx";

export const ManagerLayout: ParentComponent = (props) => {
  const [creating, setCreating] = createSignal(false);

  return (
    <div class="manager">
      <header class="topbar on-bar">
        <a class="brand" href="#/">
          tidemark
        </a>
        <button type="button" class="primary" onClick={() => setCreating(true)}>
          Create VM
        </button>
        <a class="button" href="#/storage">
          Import image
        </a>
        <span class="spacer" />
        <span class="relay muted" title="The relay connects machines to the internet. It is not designed yet.">
          Relay: not set
        </span>
      </header>
      <nav class="tree" aria-label="Navigation">
        <Tree />
      </nav>
      <main class="content">{props.children}</main>
      <footer class="taskbar">
        <TaskBar />
      </footer>
      <Show when={creating()}>
        <CreateVmDialog onClose={() => setCreating(false)} />
      </Show>
    </div>
  );
};
