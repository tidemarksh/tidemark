// The frame of the management tab: the top bar, the navigation tree on the left, the selected page, and the task bar
// at the bottom (as in ESXi's host client and Proxmox VE).

import { Loading, type ParentComponent, useContext } from "solid-js";

import { AppContext } from "../app.tsx";

import { TaskBar } from "../components/TaskBar.tsx";
import { Tree } from "../components/Tree.tsx";
import { DarkThemeIcon, LightThemeIcon } from "../icons.ts";

export const ManagerLayout: ParentComponent = (props) => {
  const app = useContext(AppContext);
  const switchTo = () => (app.theme() === "dark" ? "light" : "dark");
  return (
    <div class="manager">
      <header class="topbar on-bar">
        <a class="brand" href="#/">
          tidemark
        </a>
        <span class="spacer" />
        {/* Shows the theme it switches to. */}
        <button
          type="button"
          class="icon-only"
          title={`Switch to the ${switchTo()} theme`}
          aria-label={`Switch to the ${switchTo()} theme`}
          onClick={() => app.toggleTheme()}
        >
          {switchTo() === "light" ? <LightThemeIcon /> : <DarkThemeIcon />}
        </button>
      </header>
      <nav class="tree" aria-label="Navigation">
        <Tree />
      </nav>
      <main class="content">
        {/* A page may load lazily (the development pages do); the frame stays while it does. */}
        <Loading fallback={<p class="page muted">Loading...</p>}>{props.children}</Loading>
      </main>
      <footer class="taskbar">
        <TaskBar />
      </footer>
    </div>
  );
};
