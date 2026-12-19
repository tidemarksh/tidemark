// Authentic full-screen macOS Launchpad app grid overlay.

import { Search } from "@lucide/solid";
import { For, Show, createMemo, createSignal, onSettled } from "solid-js";

import { DOCK_APPS, LINUX_RECIPES } from "../wm/catalog.ts";
import { useWm } from "../wm/store.tsx";
import { MacAppIcon } from "./MacIcons.tsx";

export function Launchpad() {
  const wm = useWm();
  const [query, setQuery] = createSignal("");
  let inputRef: HTMLInputElement | undefined;

  onSettled(() => {
    if (wm.launchpadOpen()) {
      setQuery("");
      queueMicrotask(() => inputRef?.focus());
    }
  });

  const q = () => query().trim().toLowerCase();

  const filteredApps = createMemo(() => {
    const s = q();
    if (!s) return DOCK_APPS;
    return DOCK_APPS.filter((a) => a.title.toLowerCase().includes(s));
  });

  const filteredRecipes = createMemo(() => {
    const s = q();
    if (!s) return LINUX_RECIPES;
    return LINUX_RECIPES.filter((r) => r.title.toLowerCase().includes(s));
  });

  return (
    <Show when={wm.launchpadOpen()}>
      <div
        class="mac-launchpad"
        role="dialog"
        aria-modal="true"
        aria-label="Applications"
        onPointerDown={(e) => {
          if (e.target === e.currentTarget) wm.setLaunchpadOpen(false);
        }}
      >
        <div class="mac-lp-search">
          <Search size={14} />
          <input
            ref={(el) => (inputRef = el)}
            type="text"
            placeholder="Search"
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
          />
        </div>

        <div class="mac-lp-grid">
          <For each={filteredApps()} keyed={(a) => a.id}>
            {(app) => (
              <button
                type="button"
                class="mac-lp-item"
                onClick={() =>
                  wm.openApp(app().id, app().id === "terminal" ? { title: "dev — -bash", forceNew: true } : undefined)
                }
              >
                <MacAppIcon kind={app().id} size={74} />
                <span>{app().title}</span>
              </button>
            )}
          </For>

          <For each={filteredRecipes()} keyed={(r) => r.id}>
            {(recipe) => (
              <button
                type="button"
                class="mac-lp-item"
                onClick={() =>
                  wm.openApp("terminal", {
                    title: recipe().title,
                    forceNew: true,
                    payload: { command: recipe().command },
                  })
                }
              >
                <MacAppIcon kind="terminal" size={74} />
                <span>{recipe().title}</span>
              </button>
            )}
          </For>
        </div>
      </div>
    </Show>
  );
}
