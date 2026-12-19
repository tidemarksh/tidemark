// Authentic 2-pane keyboard-navigable macOS Spotlight Search (modeled on Renovamen/playground-macos MIT).

import { Cpu, Search } from "@lucide/solid";
import { For, Show, createMemo, createSignal, onSettled } from "solid-js";

import { ARCH_LIST, type IsaArch, useRuntime } from "../runtime/machine.tsx";
import { type AppId, DOCK_APPS, LINUX_RECIPES } from "../wm/catalog.ts";
import { useWm } from "../wm/store.tsx";
import { MacAppIcon } from "./MacIcons.tsx";

interface SpotlightEntry {
  key: string;
  group: "Applications" | "Linux Commands" | "Architecture";
  title: string;
  subtitle: string;
  meta: string;
  icon: AppId | "vm" | "cpu";
  run: () => void;
}

export function Launcher() {
  const wm = useWm();
  const rt = useRuntime();
  const [query, setQuery] = createSignal("");
  const [selectedIdx, setSelectedIdx] = createSignal(0);
  let inputRef: HTMLInputElement | undefined;

  onSettled(() => {
    if (wm.spotlightOpen()) {
      setQuery("");
      setSelectedIdx(0);
      queueMicrotask(() => inputRef?.focus());
    }
  });

  const switchIsa = (id: IsaArch) => {
    wm.setSpotlightOpen(false);
    if (id !== rt.arch()) void rt.switchArch(id);
  };

  const entries = createMemo<SpotlightEntry[]>(() => {
    const s = query().trim().toLowerCase();
    const out: SpotlightEntry[] = [];

    for (const a of DOCK_APPS) {
      if (!s || a.title.toLowerCase().includes(s) || a.subtitle.toLowerCase().includes(s)) {
        out.push({
          key: `app:${a.id}`,
          group: "Applications",
          title: a.title,
          subtitle: a.subtitle,
          meta: "Application · Tidemark Web OS",
          icon: a.id,
          run: () => wm.openApp(a.id, a.id === "terminal" ? { title: "dev — -bash", forceNew: true } : undefined),
        });
      }
    }

    for (const r of LINUX_RECIPES) {
      if (!s || r.title.toLowerCase().includes(s) || r.subtitle.toLowerCase().includes(s)) {
        out.push({
          key: `cmd:${r.id}`,
          group: "Linux Commands",
          title: r.title,
          subtitle: r.subtitle,
          meta: r.category,
          icon: "terminal",
          run: () =>
            wm.openApp("terminal", {
              title: r.title,
              forceNew: true,
              payload: { command: r.command },
            }),
        });
      }
    }

    for (const a of ARCH_LIST) {
      if (!s || a.id.includes(s) || a.label.toLowerCase().includes(s) || a.cpuModel.toLowerCase().includes(s)) {
        out.push({
          key: `isa:${a.id}`,
          group: "Architecture",
          title: a.short,
          subtitle: `${a.label} · ${a.cpuModel}`,
          meta: rt.arch() === a.id ? "Currently active ISA" : `Switch guest to ${a.kind}`,
          icon: "cpu",
          run: () => switchIsa(a.id),
        });
      }
    }

    return out;
  });

  const selectedEntry = createMemo(() => {
    const list = entries();
    if (list.length === 0) return null;
    return list[Math.min(selectedIdx(), list.length - 1)] ?? null;
  });

  const onKeyDown = (e: KeyboardEvent) => {
    const list = entries();
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (list.length > 0) setSelectedIdx((i) => Math.min(list.length - 1, i + 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelectedIdx((i) => Math.max(0, i - 1));
    } else if (e.key === "Enter") {
      e.preventDefault();
      selectedEntry()?.run();
    }
  };

  return (
    <Show when={wm.spotlightOpen()}>
      <div
        class="mac-spotlight-backdrop"
        onPointerDown={(e) => {
          if (e.target === e.currentTarget) wm.setSpotlightOpen(false);
        }}
      >
        <div class="mac-spotlight" role="dialog" aria-modal="true" aria-label="Quick Search" onKeyDown={onKeyDown}>
          <div class="mac-spotlight-bar">
            <Search size={21} class="mac-spotlight-ico" />
            <input
              ref={(el) => (inputRef = el)}
              type="text"
              placeholder="Quick Search"
              value={query()}
              onInput={(e) => {
                setQuery(e.currentTarget.value);
                setSelectedIdx(0);
              }}
            />
            <Show when={selectedEntry()}>
              {(cur) => (
                <span class="mac-spotlight-right-ico">
                  <Show when={cur().icon !== "cpu"} fallback={<Cpu size={18} class="muted" />}>
                    <MacAppIcon kind={cur().icon as AppId} size={24} />
                  </Show>
                </span>
              )}
            </Show>
          </div>

          <Show when={entries().length > 0}>
            <div class="mac-spotlight-split">
              <div class="mac-spotlight-list">
                <For each={entries()} keyed={(item) => item.key}>
                  {(item, idx) => (
                    <>
                      <Show when={idx() === 0 || entries()[idx() - 1]?.group !== item().group}>
                        <div class="mac-sp-group">{item().group}</div>
                      </Show>
                      <button
                        type="button"
                        class={["mac-sp-row", { selected: selectedIdx() === idx() }]}
                        onMouseEnter={() => setSelectedIdx(idx())}
                        onClick={() => item().run()}
                      >
                        <Show
                          when={item().icon !== "cpu"}
                          fallback={
                            <span class="mac-sp-arch-ico">
                              <Cpu size={14} />
                            </span>
                          }
                        >
                          <MacAppIcon kind={item().icon as AppId} size={20} />
                        </Show>
                        <span class="mac-sp-title truncate">{item().title}</span>
                      </button>
                    </>
                  )}
                </For>
              </div>

              <Show when={selectedEntry()}>
                {(cur) => (
                  <div class="mac-spotlight-preview">
                    <div class="mac-sp-prev-hero">
                      <Show
                        when={cur().icon !== "cpu"}
                        fallback={
                          <div class="mac-sp-prev-cpu">
                            <Cpu size={42} />
                          </div>
                        }
                      >
                        <MacAppIcon kind={cur().icon as AppId} size={76} />
                      </Show>
                      <h3>{cur().title}</h3>
                      <p>{cur().subtitle}</p>
                    </div>
                    <div class="mac-sp-prev-meta">
                      <div>
                        <span>Kind</span>
                        <strong>{cur().group}</strong>
                      </div>
                      <div>
                        <span>Details</span>
                        <strong>{cur().meta}</strong>
                      </div>
                      <div>
                        <span>Guest ISA</span>
                        <strong class="mono-num">{rt.archInfo().short}</strong>
                      </div>
                    </div>
                    <div class="mac-sp-prev-foot">Press Return ↵ to open</div>
                  </div>
                )}
              </Show>
            </div>
          </Show>
        </div>
      </div>
    </Show>
  );
}
