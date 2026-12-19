// Authentic macOS Terminal.app:
//  - In-window macOS tab bar (Alt+T / + opens independent Linux PTY tabs; background tabs stay live)
//  - Authentic macOS Terminal profiles (Pro translucent dark glass, Basic light, Homebrew, Ocean)
//  - Real `stty size` sync for BOTH primary `hvc0` console (`vm.resizeTerminal`) AND PTY sessions
//  - Real macOS Find bar (`term.search` / `findNext` / `findPrevious`), font zoom, auto-focus
//  - Copy / Paste (⌘C/⌘V, Ctrl+Shift+C/V, OSC 52 clipboard) + authentic right-click context menu

import { ChevronDown, ChevronUp, Plus, Search, X } from "@lucide/solid";
import { WTerm } from "@wterm/dom";
import "@wterm/dom/src/terminal.css";
import { For, Show, createEffect, createMemo, createSignal, onSettled, untrack } from "solid-js";

import type { PtyConnection } from "../runtime/agent.ts";
import { useRuntime } from "../runtime/machine.tsx";
import { type DesktopWindow, type TerminalProfileId, useWm } from "../wm/store.tsx";

interface TermTab {
  id: string;
  title: string;
  useConsole: boolean;
  command?: string;
  cwd?: string;
  cols: number;
  rows: number;
}

interface TabController {
  focus(): void;
  fit(): void;
  syncTheme(): void;
  clear(): void;
  send(text: string): void;
  getSelection(): string | null;
  search(query: string): { count: number; current: number };
  findNext(): { count: number; current: number };
  findPrev(): { count: number; current: number };
  clearSearch(): void;
  setPaused(paused: boolean): void;
}

const PROFILES: { id: TerminalProfileId; label: string }[] = [
  { id: "pro", label: "Pro (Translucent Dark)" },
  { id: "basic", label: "Basic (Light)" },
  { id: "homebrew", label: "Homebrew" },
  { id: "ocean", label: "Ocean" },
];

export function TerminalApp(props: { win: DesktopWindow }) {
  const rt = useRuntime();
  const wm = useWm();

  let tabSeq = 1;
  const makeInitialTab = (): TermTab =>
    untrack(() => ({
      id: `tab-${tabSeq++}`,
      title: props.win.payload?.command ? props.win.title : `dev — -bash (${rt.archInfo().short})`,
      useConsole: Boolean(props.win.payload?.console),
      command: props.win.payload?.command,
      cwd: props.win.payload?.cwd,
      cols: 88,
      rows: 25,
    }));

  const first = makeInitialTab();
  const [tabs, setTabs] = createSignal<TermTab[]>([first]);
  const [activeTabId, setActiveTabId] = createSignal<string>(first.id);
  const [findOpen, setFindOpen] = createSignal(false);
  const [findQuery, setFindQuery] = createSignal("");
  const [findStatus, setFindStatus] = createSignal("");
  const [ctxMenu, setCtxMenu] = createSignal<{ x: number; y: number } | null>(null);
  const [bellFlash, setBellFlash] = createSignal(false);

  const controllers = new Map<string, TabController>();
  let findInputRef: HTMLInputElement | undefined;

  const activeCtrl = () => controllers.get(activeTabId());

  const syncWindowTitle = (tab?: TermTab) => {
    const t = tab ?? tabs().find((item) => item.id === activeTabId());
    if (!t) return;
    wm.setWindowTitle(props.win.id, `${t.title} — ${t.cols}×${t.rows}`);
  };

  const addTab = (opts?: { command?: string; title?: string }) => {
    const t: TermTab = {
      id: `tab-${tabSeq++}`,
      title: opts?.title ?? `dev — -bash (${rt.archInfo().short})`,
      useConsole: false,
      command: opts?.command,
      cols: 88,
      rows: 25,
    };
    setTabs((prev) => [...prev, t]);
    setActiveTabId(t.id);
    syncWindowTitle(t);
  };

  const closeTab = (id: string) => {
    const list = tabs();
    if (list.length <= 1) {
      wm.closeWindow(props.win.id);
      return;
    }
    const idx = list.findIndex((t) => t.id === id);
    const next = list.filter((t) => t.id !== id);
    setTabs(next);
    if (activeTabId() === id) {
      const target = next[Math.max(0, idx - 1)];
      setActiveTabId(target.id);
      syncWindowTitle(target);
    }
  };

  const updateFindCounter = (s: { count: number; current: number }) => {
    if (!findQuery()) setFindStatus("");
    else if (s.count === 0) setFindStatus("0/0");
    else setFindStatus(`${s.current + 1}/${s.count}`);
  };

  const openFind = () => {
    setFindOpen(true);
    queueMicrotask(() => {
      findInputRef?.focus();
      findInputRef?.select();
    });
  };

  const closeFind = () => {
    setFindOpen(false);
    setFindQuery("");
    setFindStatus("");
    activeCtrl()?.clearSearch();
    activeCtrl()?.focus();
  };

  const copySelection = async () => {
    const text = activeCtrl()?.getSelection() || window.getSelection()?.toString() || "";
    if (text) {
      try {
        await navigator.clipboard.writeText(text);
      } catch {
        // clipboard denied
      }
    }
    setCtxMenu(null);
    activeCtrl()?.focus();
  };

  const pasteClipboard = async () => {
    try {
      const text = await navigator.clipboard.readText();
      if (text) activeCtrl()?.send(text);
    } catch {
      // clipboard denied
    }
    setCtxMenu(null);
    activeCtrl()?.focus();
  };

  // Auto-focus active terminal when its window becomes focused or active tab changes
  const focusKey = createMemo(
    () => `${wm.activeId() === props.win.id && !props.win.minimized ? 1 : 0}:${activeTabId()}:${findOpen() ? 1 : 0}`,
  );
  createEffect(focusKey, () => {
    const focused = untrack(() => wm.activeId() === props.win.id && !props.win.minimized);
    const curTab = untrack(() => activeTabId());
    const isFindOpen = untrack(() => findOpen());
    for (const [id, ctrl] of controllers) {
      ctrl.setPaused(id !== curTab);
    }
    if (focused && !isFindOpen) {
      queueMicrotask(() => {
        const ctrl = controllers.get(curTab);
        ctrl?.fit();
        ctrl?.focus();
      });
    }
    untrack(() => syncWindowTitle());
  });

  // Refit terminal cleanly when font size or profile changes
  const appearanceKey = createMemo(() => `${wm.terminalFontSize()}:${wm.terminalProfile()}`);
  createEffect(appearanceKey, () => {
    queueMicrotask(() => {
      for (const ctrl of controllers.values()) ctrl.syncTheme();
      activeCtrl()?.fit();
    });
  });

  // Update default shell tab titles when guest architecture changes
  createEffect(
    () => rt.arch(),
    (isa) => {
      let updatedActive: TermTab | undefined;
      const curId = untrack(() => activeTabId());
      setTabs((prev) =>
        prev.map((t) => {
          if (!t.command && t.title.startsWith("dev — -bash")) {
            const nextTitle = `dev — -bash (${isa})`;
            if (nextTitle !== t.title) {
              const next = { ...t, title: nextTitle };
              if (t.id === curId) updatedActive = next;
              return next;
            }
          }
          return t;
        }),
      );
      if (updatedActive) syncWindowTitle(updatedActive);
    },
  );

  // Handle commands dispatched from the macOS Menu Bar or global keyboard shortcuts
  createEffect(
    () => wm.termCommand(),
    (ev) => {
      if (!ev || ev.winId !== props.win.id) return;
      switch (ev.action) {
        case "new-tab":
          addTab();
          break;
        case "close-tab":
          closeTab(activeTabId());
          break;
        case "find":
          openFind();
          break;
        case "clear":
          activeCtrl()?.clear();
          activeCtrl()?.focus();
          break;
        case "zoom-in":
          wm.setTerminalFontSize(wm.terminalFontSize() + 1);
          break;
        case "zoom-out":
          wm.setTerminalFontSize(wm.terminalFontSize() - 1);
          break;
        case "zoom-reset":
          wm.setTerminalFontSize(13);
          break;
      }
    },
  );

  onSettled(() => {
    const hideCtx = () => setCtxMenu(null);
    window.addEventListener("pointerdown", hideCtx);
    return () => window.removeEventListener("pointerdown", hideCtx);
  });

  const handleKeyDown = (e: KeyboardEvent) => {
    // Copy selection: Cmd+C (if text selected) or Ctrl+Shift+C
    if (
      (e.metaKey && !e.shiftKey && e.key.toLowerCase() === "c") ||
      (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "c")
    ) {
      const sel = activeCtrl()?.getSelection() || window.getSelection()?.toString();
      if (sel) {
        e.preventDefault();
        void navigator.clipboard.writeText(sel).catch(() => {});
      }
      return;
    }
    // Paste: Cmd+V or Ctrl+Shift+V
    if (
      (e.metaKey && !e.shiftKey && e.key.toLowerCase() === "v") ||
      (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "v")
    ) {
      e.preventDefault();
      void pasteClipboard();
    }
  };

  return (
    <div
      class={["mac-term-root", `profile-${wm.terminalProfile()}`, { bell: bellFlash() }]}
      style={{ "--mac-term-font-size": `${wm.terminalFontSize()}px` }}
      onKeyDown={handleKeyDown}
      onClick={() => {
        setCtxMenu(null);
        if (!findOpen()) activeCtrl()?.focus();
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        const rect = e.currentTarget.getBoundingClientRect();
        const x = Math.min(e.clientX - rect.left, Math.max(8, rect.width - 210));
        const y = Math.min(e.clientY - rect.top, Math.max(8, rect.height - 250));
        setCtxMenu({ x, y });
      }}
    >
      {/* Authentic macOS Terminal Tab Bar (shown when 2+ tabs exist, or hoverable) */}
      <Show when={tabs().length > 1}>
        <div class="mac-term-tabs" role="tablist">
          <For each={tabs()} keyed={(t) => t.id}>
            {(tab) => (
              <div
                role="tab"
                aria-selected={activeTabId() === tab().id ? "true" : "false"}
                class={["mac-term-tab", { active: activeTabId() === tab().id }]}
                onClick={() => {
                  setActiveTabId(tab().id);
                  syncWindowTitle(tab());
                }}
              >
                <button
                  type="button"
                  class="mac-term-tab-close"
                  title="Close Tab"
                  onClick={(e) => {
                    e.stopPropagation();
                    closeTab(tab().id);
                  }}
                >
                  <X size={10} />
                </button>
                <span class="truncate">{tab().title}</span>
              </div>
            )}
          </For>
          <button
            type="button"
            class="mac-term-tab-add"
            title="New Tab (⌥T)"
            onClick={(e) => {
              e.stopPropagation();
              addTab();
            }}
          >
            <Plus size={13} />
          </button>
        </div>
      </Show>

      {/* Authentic macOS Find Bar */}
      <Show when={findOpen()}>
        <div class="mac-term-find" onClick={(e) => e.stopPropagation()}>
          <Search size={13} class="muted" />
          <input
            ref={(el) => (findInputRef = el)}
            type="text"
            placeholder="Find"
            value={findQuery()}
            onInput={(e) => {
              const v = e.currentTarget.value;
              setFindQuery(v);
              const ctrl = activeCtrl();
              if (ctrl) updateFindCounter(ctrl.search(v));
            }}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                closeFind();
              } else if (e.key === "Enter") {
                e.preventDefault();
                const ctrl = activeCtrl();
                if (ctrl) updateFindCounter(e.shiftKey ? ctrl.findPrev() : ctrl.findNext());
              }
            }}
          />
          <Show when={findStatus()}>
            <span class="mac-find-count mono-num">{findStatus()}</span>
          </Show>
          <button
            type="button"
            class="mac-find-btn"
            title="Previous Match"
            onClick={() => {
              const ctrl = activeCtrl();
              if (ctrl) updateFindCounter(ctrl.findPrev());
            }}
          >
            <ChevronUp size={13} />
          </button>
          <button
            type="button"
            class="mac-find-btn"
            title="Next Match"
            onClick={() => {
              const ctrl = activeCtrl();
              if (ctrl) updateFindCounter(ctrl.findNext());
            }}
          >
            <ChevronDown size={13} />
          </button>
          <button type="button" class="mac-find-done" onClick={closeFind}>
            Done
          </button>
        </div>
      </Show>

      {/* Live Terminal Panes (all tabs stay mounted & alive) */}
      <div class="mac-term-panes">
        <For each={tabs()} keyed={(t) => t.id}>
          {(tab) => {
            const initial = untrack(() => tab());
            return (
              <TerminalPane
                tabId={initial.id}
                useConsole={initial.useConsole}
                command={initial.command}
                cwd={initial.cwd}
                active={activeTabId() === initial.id}
                onRegister={(id, ctrl) => {
                  if (ctrl) controllers.set(id, ctrl);
                  else controllers.delete(id);
                }}
                onMeta={(id, patch) => {
                  let changed = false;
                  setTabs((prev) =>
                    prev.map((t) => {
                      if (t.id !== id) return t;
                      if (
                        (patch.title === undefined || patch.title === t.title) &&
                        (patch.cols === undefined || patch.cols === t.cols) &&
                        (patch.rows === undefined || patch.rows === t.rows)
                      ) {
                        return t;
                      }
                      changed = true;
                      return { ...t, ...patch };
                    }),
                  );
                  if (changed && untrack(() => activeTabId()) === id) {
                    const updated = untrack(() => tabs()).find((t) => t.id === id);
                    if (updated) syncWindowTitle(updated);
                  }
                }}
                onBell={() => {
                  setBellFlash(true);
                  window.setTimeout(() => setBellFlash(false), 120);
                }}
                onSearch={(count, current) => {
                  if (initial.id === untrack(() => activeTabId())) updateFindCounter({ count, current });
                }}
              />
            );
          }}
        </For>
      </div>

      {/* Authentic macOS Terminal right-click context menu */}
      <Show when={ctxMenu()}>
        {(pos) => (
          <div
            class="mac-dropdown mac-ctx-local"
            style={{ left: `${pos().x}px`, top: `${pos().y}px` }}
            onPointerDown={(e) => e.stopPropagation()}
          >
            <button type="button" class="mac-drop-item" onClick={() => void copySelection()}>
              <span>Copy</span>
              <span class="mac-drop-key">⌘C</span>
            </button>
            <button type="button" class="mac-drop-item" onClick={() => void pasteClipboard()}>
              <span>Paste</span>
              <span class="mac-drop-key">⌘V</span>
            </button>
            <div class="mac-drop-sep" />
            <button
              type="button"
              class="mac-drop-item"
              onClick={() => {
                setCtxMenu(null);
                addTab();
              }}
            >
              <span>New Tab</span>
              <span class="mac-drop-key">⌥T</span>
            </button>
            <button
              type="button"
              class="mac-drop-item"
              onClick={() => {
                setCtxMenu(null);
                openFind();
              }}
            >
              <span>Find…</span>
              <span class="mac-drop-key">⌘F</span>
            </button>
            <button
              type="button"
              class="mac-drop-item"
              onClick={() => {
                setCtxMenu(null);
                activeCtrl()?.clear();
                activeCtrl()?.focus();
              }}
            >
              <span>Clear to Start</span>
              <span class="mac-drop-key">⌘K</span>
            </button>
            <div class="mac-drop-sep" />
            <div class="mac-drop-heading">Profile</div>
            <For each={PROFILES} keyed={(p) => p.id}>
              {(p) => (
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => {
                    wm.setTerminalProfile(p().id);
                    setCtxMenu(null);
                    activeCtrl()?.focus();
                  }}
                >
                  <span>{wm.terminalProfile() === p().id ? `✓ ${p().label}` : `   ${p().label}`}</span>
                </button>
              )}
            </For>
          </div>
        )}
      </Show>
    </div>
  );
}

function TerminalPane(props: {
  tabId: string;
  useConsole: boolean;
  command?: string;
  cwd?: string;
  active: boolean;
  onRegister: (id: string, ctrl: TabController | null) => void;
  onMeta: (id: string, patch: Partial<Pick<TermTab, "title" | "cols" | "rows">>) => void;
  onBell: () => void;
  onSearch: (count: number, current: number) => void;
}) {
  const rt = useRuntime();
  let hostEl: HTMLDivElement | undefined;
  const tabId = untrack(() => props.tabId);
  const useConsole = untrack(() => props.useConsole);
  const command = untrack(() => props.command);
  const cwd = untrack(() => props.cwd);

  const sessionKey = createMemo(() => {
    const gen = rt.bootGeneration();
    const ready = useConsole ? false : rt.phase() === "ready";
    const hasDaemon = useConsole ? false : rt.daemonAvailable();
    return `${gen}:${ready ? 1 : 0}:${hasDaemon ? 1 : 0}`;
  });

  createEffect(sessionKey, (key) => {
    const [, readyStr, hasDaemonStr] = key.split(":");
    const ready = readyStr === "1";
    const hasDaemon = hasDaemonStr === "1";
    const wantConsole = useConsole || (ready && !hasDaemon);

    if (!hostEl) return;
    hostEl.innerHTML = "";

    let ptyConn: PtyConnection | null = null;
    let consoleHandle: { send: (text: string) => void; detach: () => void } | null = null;
    let disposed = false;

    const sendRaw = (data: string) => {
      if (ptyConn) ptyConn.send(data);
      else if (consoleHandle) consoleHandle.send(data);
    };

    const term = new WTerm(hostEl, {
      autoResize: true,
      scrollbackLines: 5000,
      cursorBlink: true,
      onData: sendRaw,
      onTitle: (title) => {
        if (!disposed && title.trim()) {
          props.onMeta(tabId, { title: title.trim() });
        }
      },
      onBell: () => {
        if (!disposed) props.onBell();
      },
      onClipboardWrite: (text) => {
        void navigator.clipboard.writeText(text).catch(() => {});
      },
      onResize: (cols, rows) => {
        if (disposed || cols <= 0 || rows <= 0) return;
        props.onMeta(tabId, { cols, rows });
        if (ptyConn) ptyConn.resize(cols, rows);
        else if (wantConsole) rt.resizeConsole(cols, rows);
      },
      onSearchChange: (state) => {
        if (!disposed) {
          props.onSearch(state.count, Math.max(0, state.activeIndex));
        }
      },
    });

    const controller: TabController = {
      focus: () => term.focus(),
      fit: () => term.fit(),
      syncTheme: () => term.setThemeColors(null),
      clear: () => {
        // Send Ctrl-L + clear scrollback sequence
        term.write("\x1b[2J\x1b[3J\x1b[H");
        sendRaw("\x0c");
      },
      send: sendRaw,
      getSelection: () => term.getSelectionText(),
      search: (q) => {
        if (!q) {
          term.clearSearch();
          return { count: 0, current: 0 };
        }
        term.search(q);
        const s = term.getSearchState();
        return { count: s.count, current: Math.max(0, s.activeIndex) };
      },
      findNext: () => {
        term.findNext();
        const s = term.getSearchState();
        return { count: s.count, current: Math.max(0, s.activeIndex) };
      },
      findPrev: () => {
        term.findPrevious();
        const s = term.getSearchState();
        return { count: s.count, current: Math.max(0, s.activeIndex) };
      },
      clearSearch: () => term.clearSearch(),
      setPaused: (paused) => term.setRenderingPaused(paused),
    };

    props.onRegister(tabId, controller);

    void (async () => {
      await term.init();
      if (disposed) return;
      term.fit();
      if (term.cols > 0 && term.rows > 0) {
        props.onMeta(tabId, { cols: term.cols, rows: term.rows });
      }

      if (wantConsole) {
        if (term.cols > 0 && term.rows > 0) rt.resizeConsole(term.cols, term.rows);
        if (!ready) {
          term.write(`\x1b[38;5;244mLast login: Tidemark (${untrack(() => rt.archInfo().kind)}) on ttys000\x1b[0m\r\n`);
        }
        consoleHandle = rt.attachConsole((chunk) => {
          if (!disposed) term.write(chunk);
        });
        if (ready && command) consoleHandle.send(`${command}\r`);
        if (untrack(() => props.active)) term.focus();
        return;
      }

      if (!ready) {
        term.write(`\x1b[38;5;244mStarting ${untrack(() => rt.archInfo().label)} Linux…\x1b[0m\r\n`);
        return;
      }

      try {
        const conn = await rt.openPty({
          cols: term.cols || 88,
          rows: term.rows || 25,
          cwd: cwd ?? "/home/dev",
          cmd: command,
        });
        if (disposed) {
          conn.close();
          return;
        }
        ptyConn = conn;
        conn.onData((bytes) => {
          if (!disposed) term.write(bytes);
        });
        conn.onClose(() => {
          if (!disposed) term.write("\r\n\x1b[90m[Process completed]\x1b[0m\r\n");
        });
        if (untrack(() => props.active)) term.focus();
      } catch {
        if (disposed) return;
        if (term.cols > 0 && term.rows > 0) rt.resizeConsole(term.cols, term.rows);
        consoleHandle = rt.attachConsole((chunk) => {
          if (!disposed) term.write(chunk);
        });
        if (untrack(() => props.active)) term.focus();
      }
    })();

    return () => {
      disposed = true;
      props.onRegister(tabId, null);
      ptyConn?.close();
      consoleHandle?.detach();
      try {
        term.destroy();
      } catch {
        // ignore wterm cleanup
      }
    };
  });

  return <div class={["mac-term-pane", { hidden: !props.active }]} ref={(el) => (hostEl = el)} />;
}
