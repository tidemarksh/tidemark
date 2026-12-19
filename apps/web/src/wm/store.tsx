// macOS Sequoia window manager, Terminal profile/command bus, display brightness, and desktop context menu state.

import {
  type Accessor,
  type ParentComponent,
  createContext,
  createSignal,
  createStore,
  onSettled,
  useContext,
} from "solid-js";

import { APPS, type AppId } from "./catalog.ts";

export type SnapMode = "none" | "left" | "right" | "maximized";
export type ThemeMode = "light" | "dark";
export type WallpaperMode = "auto" | "light" | "dark";
export type TerminalProfileId = "pro" | "basic" | "homebrew" | "ocean";

export type TerminalCommandAction = "new-tab" | "close-tab" | "find" | "clear" | "zoom-in" | "zoom-out" | "zoom-reset";

export interface TerminalCommandEvent {
  seq: number;
  winId: string;
  action: TerminalCommandAction;
}

export interface WindowRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface WindowPayload {
  console?: boolean;
  command?: string;
  cwd?: string;
  path?: string;
}

export interface DesktopWindow {
  id: string;
  appId: AppId;
  title: string;
  x: number;
  y: number;
  width: number;
  height: number;
  zIndex: number;
  minimized: boolean;
  snap: SnapMode;
  restoreRect?: WindowRect;
  payload?: WindowPayload;
}

export const MENUBAR_HEIGHT = 25;
export const DOCK_RESERVE = 84;
const EDGE_PAD = 14;

export interface WmContextValue {
  windows: DesktopWindow[];
  activeId: Accessor<string | null>;
  spotlightOpen: Accessor<boolean>;
  launchpadOpen: Accessor<boolean>;
  controlOpen: Accessor<boolean>;
  snapPreview: Accessor<SnapMode>;
  theme: Accessor<ThemeMode>;
  wallpaper: Accessor<WallpaperMode>;
  brightness: Accessor<number>;
  terminalProfile: Accessor<TerminalProfileId>;
  terminalFontSize: Accessor<number>;
  termCommand: Accessor<TerminalCommandEvent | null>;
  desktopMenu: Accessor<{ x: number; y: number } | null>;

  openApp(appId: AppId, opts?: { title?: string; payload?: WindowPayload; forceNew?: boolean }): string;
  closeWindow(id: string): void;
  focusWindow(id: string): void;
  unfocusAll(): void;
  minimizeWindow(id: string): void;
  toggleMaximize(id: string): void;
  snapWindow(id: string, mode: SnapMode): void;
  updateRect(id: string, rect: Partial<WindowRect>): void;
  setWindowTitle(id: string, title: string): void;
  cycleWindows(): void;

  setSpotlightOpen(open: boolean): void;
  toggleSpotlight(): void;
  setLaunchpadOpen(open: boolean): void;
  toggleLaunchpad(): void;
  setControlOpen(open: boolean): void;
  toggleControl(): void;
  setSnapPreview(mode: SnapMode): void;
  setThemeMode(mode: ThemeMode): void;
  toggleTheme(): void;
  setWallpaperMode(mode: WallpaperMode): void;
  setBrightness(pct: number): void;
  setTerminalProfile(profile: TerminalProfileId): void;
  setTerminalFontSize(px: number): void;
  dispatchTerminalCommand(action: TerminalCommandAction, winId?: string): void;
  setDesktopMenu(pos: { x: number; y: number } | null): void;
}

const WmContext = createContext<WmContextValue>();

function initialTheme(): ThemeMode {
  const saved = localStorage.getItem("tidemark.theme");
  if (saved === "light" || saved === "dark") return saved;
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

function initialWallpaper(): WallpaperMode {
  const saved = localStorage.getItem("tidemark.wallpaper");
  if (saved === "auto" || saved === "light" || saved === "dark") return saved;
  return "auto";
}

function initialTermProfile(): TerminalProfileId {
  const saved = localStorage.getItem("tidemark.termProfile");
  if (saved === "pro" || saved === "basic" || saved === "homebrew" || saved === "ocean") return saved;
  return "pro";
}

function initialFontSize(): number {
  const saved = Number(localStorage.getItem("tidemark.termFontSize"));
  return saved >= 10 && saved <= 22 ? saved : 13;
}

function workArea(): { width: number; height: number } {
  return {
    width: Math.max(360, window.innerWidth),
    height: Math.max(300, window.innerHeight - MENUBAR_HEIGHT - DOCK_RESERVE),
  };
}

export const WmProvider: ParentComponent = (props) => {
  const [windows, setWindows] = createStore<DesktopWindow[]>([]);
  const [activeId, setActiveId] = createSignal<string | null>(null);
  const [spotlightOpen, setSpotlightOpen] = createSignal(false);
  const [launchpadOpen, setLaunchpadOpen] = createSignal(false);
  const [controlOpen, setControlOpen] = createSignal(false);
  const [snapPreview, setSnapPreview] = createSignal<SnapMode>("none");
  const [theme, setTheme] = createSignal<ThemeMode>(initialTheme());
  const [wallpaper, setWallpaper] = createSignal<WallpaperMode>(initialWallpaper());
  const [brightness, setBrightnessSignal] = createSignal<number>(100);
  const [terminalProfile, setTermProfileSignal] = createSignal<TerminalProfileId>(initialTermProfile());
  const [terminalFontSize, setTermFontSizeSignal] = createSignal<number>(initialFontSize());
  const [termCommand, setTermCommand] = createSignal<TerminalCommandEvent | null>(null);
  const [desktopMenu, setDesktopMenu] = createSignal<{ x: number; y: number } | null>(null);

  let nextId = 1;
  let topZ = 10;
  let cmdSeq = 0;

  const applyTheme = (mode: ThemeMode) => {
    document.documentElement.dataset.theme = mode;
    localStorage.setItem("tidemark.theme", mode);
  };
  applyTheme(theme());

  const setThemeMode = (mode: ThemeMode) => {
    setTheme(mode);
    applyTheme(mode);
  };

  const setWallpaperMode = (mode: WallpaperMode) => {
    setWallpaper(mode);
    localStorage.setItem("tidemark.wallpaper", mode);
  };

  const setBrightness = (pct: number) => {
    setBrightnessSignal(Math.max(40, Math.min(100, Math.round(pct))));
  };

  const setTerminalProfile = (p: TerminalProfileId) => {
    setTermProfileSignal(p);
    localStorage.setItem("tidemark.termProfile", p);
  };

  const setTerminalFontSize = (px: number) => {
    const clamped = Math.max(10, Math.min(22, Math.round(px)));
    setTermFontSizeSignal(clamped);
    localStorage.setItem("tidemark.termFontSize", String(clamped));
  };

  const dispatchTerminalCommand = (action: TerminalCommandAction, targetId?: string) => {
    const winId =
      targetId ??
      (() => {
        const active = windows.find((w) => w.id === activeId() && w.appId === "terminal");
        if (active) return active.id;
        return windows.find((w) => w.appId === "terminal")?.id;
      })();
    if (!winId) {
      if (action === "new-tab") openApp("terminal", { title: "dev — -bash", forceNew: true });
      return;
    }
    setTermCommand({ seq: ++cmdSeq, winId, action });
  };

  const bringToFront = (id: string) => {
    setDesktopMenu(null);
    const z = ++topZ;
    setWindows((draft) => {
      const w = draft.find((item) => item.id === id);
      if (!w) return;
      w.zIndex = z;
      w.minimized = false;
    });
    setActiveId(id);
  };

  const openApp: WmContextValue["openApp"] = (appId, opts = {}) => {
    const def = APPS[appId];
    setSpotlightOpen(false);
    setLaunchpadOpen(false);
    setControlOpen(false);
    setDesktopMenu(null);

    if (def.singleton && !opts.forceNew) {
      const existing = windows.find((w) => w.appId === appId);
      if (existing) {
        bringToFront(existing.id);
        return existing.id;
      }
    }

    const area = workArea();
    const w = Math.min(def.defaultSize.width, area.width - EDGE_PAD * 2);
    const h = Math.min(def.defaultSize.height, area.height - EDGE_PAD * 2);
    const cascade = (windows.length % 7) * 28;
    const baseX = Math.max(EDGE_PAD, Math.round((area.width - w) / 2) - 24 + cascade);
    const baseY = MENUBAR_HEIGHT + Math.max(EDGE_PAD, Math.round((area.height - h) / 2) - 18 + cascade);
    const x = Math.min(baseX, Math.max(EDGE_PAD, area.width - w - EDGE_PAD));
    const y = Math.min(baseY, Math.max(MENUBAR_HEIGHT + EDGE_PAD, MENUBAR_HEIGHT + area.height - h - EDGE_PAD));

    const id = `win-${nextId++}`;
    const z = ++topZ;
    setWindows((draft) => {
      draft.push({
        id,
        appId,
        title: opts.title ?? def.title,
        x,
        y,
        width: w,
        height: h,
        zIndex: z,
        minimized: false,
        snap: "none",
        payload: opts.payload,
      });
    });
    setActiveId(id);
    return id;
  };

  const closeWindow = (id: string) => {
    setWindows((draft) => {
      const idx = draft.findIndex((w) => w.id === id);
      if (idx >= 0) draft.splice(idx, 1);
    });
    if (activeId() === id) {
      const visible = windows.filter((w) => !w.minimized);
      visible.sort((a, b) => b.zIndex - a.zIndex);
      setActiveId(visible[0]?.id ?? null);
    }
  };

  const minimizeWindow = (id: string) => {
    setWindows((draft) => {
      const w = draft.find((item) => item.id === id);
      if (w) w.minimized = true;
    });
    if (activeId() === id) {
      const visible = windows.filter((w) => !w.minimized && w.id !== id);
      visible.sort((a, b) => b.zIndex - a.zIndex);
      setActiveId(visible[0]?.id ?? null);
    }
  };

  const snapWindow = (id: string, mode: SnapMode) => {
    const area = workArea();
    setWindows((draft) => {
      const w = draft.find((item) => item.id === id);
      if (!w) return;
      if (mode === "none") {
        if (w.restoreRect) {
          w.x = w.restoreRect.x;
          w.y = w.restoreRect.y;
          w.width = w.restoreRect.width;
          w.height = w.restoreRect.height;
          w.restoreRect = undefined;
        }
        w.snap = "none";
        return;
      }
      if (w.snap === "none") {
        w.restoreRect = { x: w.x, y: w.y, width: w.width, height: w.height };
      }
      w.snap = mode;
      w.minimized = false;
      const gap = 8;
      if (mode === "maximized") {
        w.x = gap;
        w.y = MENUBAR_HEIGHT + gap;
        w.width = area.width - gap * 2;
        w.height = area.height - gap * 2;
      } else if (mode === "left") {
        w.x = gap;
        w.y = MENUBAR_HEIGHT + gap;
        w.width = Math.floor((area.width - gap * 3) / 2);
        w.height = area.height - gap * 2;
      } else if (mode === "right") {
        const half = Math.floor((area.width - gap * 3) / 2);
        w.x = gap * 2 + half;
        w.y = MENUBAR_HEIGHT + gap;
        w.width = area.width - gap * 3 - half;
        w.height = area.height - gap * 2;
      }
    });
    bringToFront(id);
  };

  const toggleMaximize = (id: string) => {
    const w = windows.find((item) => item.id === id);
    if (!w) return;
    snapWindow(id, w.snap === "maximized" ? "none" : "maximized");
  };

  const updateRect = (id: string, rect: Partial<WindowRect>) => {
    setWindows((draft) => {
      const w = draft.find((item) => item.id === id);
      if (!w) return;
      if (rect.x !== undefined) w.x = rect.x;
      if (rect.y !== undefined) w.y = Math.max(MENUBAR_HEIGHT, rect.y);
      if (rect.width !== undefined) w.width = rect.width;
      if (rect.height !== undefined) w.height = rect.height;
      w.snap = "none";
    });
  };

  const setWindowTitle = (id: string, title: string) => {
    setWindows((draft) => {
      const w = draft.find((item) => item.id === id);
      if (w) w.title = title;
    });
  };

  const cycleWindows = () => {
    const visible = windows.filter((w) => !w.minimized);
    if (visible.length <= 1) return;
    const sorted = [...visible].sort((a, b) => a.zIndex - b.zIndex);
    bringToFront(sorted[0].id);
  };

  onSettled(() => {
    // Open Terminal.app immediately on arrival so tidemark.sh drops straight into Linux
    // Uses a native resizable PTY via tidemark-agentd when ready (falls back to hvc0 console if unavailable).
    openApp("terminal", {
      title: "dev — -bash",
    });

    const onKeyDown = (e: KeyboardEvent) => {
      const meta = e.metaKey || e.ctrlKey;
      const activeWin = windows.find((w) => w.id === activeId() && !w.minimized);
      const isTerm = activeWin?.appId === "terminal";

      // Spotlight: Alt+Space, Ctrl+Shift+O, or Cmd/Ctrl+K (when not inside Terminal where Cmd+K clears scrollback)
      if (
        (e.altKey && e.code === "Space") ||
        (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "o") ||
        (meta && !e.shiftKey && e.key.toLowerCase() === "k" && !isTerm)
      ) {
        e.preventDefault();
        setControlOpen(false);
        setLaunchpadOpen(false);
        setDesktopMenu(null);
        setSpotlightOpen((v) => !v);
        return;
      }

      if (e.key === "Escape") {
        if (desktopMenu()) {
          setDesktopMenu(null);
          return;
        }
        if (spotlightOpen()) {
          setSpotlightOpen(false);
          return;
        }
        if (launchpadOpen()) {
          setLaunchpadOpen(false);
          return;
        }
        if (controlOpen()) {
          setControlOpen(false);
          return;
        }
      }

      // Terminal-specific macOS shortcuts (Alt+T / Ctrl+Shift+T = new tab, Ctrl+Shift+F / Cmd+F = find,
      // Cmd+K = clear scrollback, Cmd+= / Cmd+- / Cmd+0 = font zoom)
      if (isTerm && activeWin) {
        if (
          (e.altKey && !meta && e.key.toLowerCase() === "t") ||
          (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "t")
        ) {
          e.preventDefault();
          dispatchTerminalCommand("new-tab", activeWin.id);
          return;
        }
        if ((e.metaKey && e.key.toLowerCase() === "f") || (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "f")) {
          e.preventDefault();
          dispatchTerminalCommand("find", activeWin.id);
          return;
        }
        if (e.metaKey && !e.shiftKey && e.key.toLowerCase() === "k") {
          e.preventDefault();
          dispatchTerminalCommand("clear", activeWin.id);
          return;
        }
        if (meta && (e.key === "=" || e.key === "+")) {
          e.preventDefault();
          dispatchTerminalCommand("zoom-in", activeWin.id);
          return;
        }
        if (meta && e.key === "-") {
          e.preventDefault();
          dispatchTerminalCommand("zoom-out", activeWin.id);
          return;
        }
        if (meta && e.key === "0") {
          e.preventDefault();
          dispatchTerminalCommand("zoom-reset", activeWin.id);
          return;
        }
      }

      if (e.altKey && !e.ctrlKey && !e.metaKey && e.key.toLowerCase() === "n") {
        e.preventDefault();
        openApp("terminal", { title: "dev — -bash", forceNew: true });
        return;
      }
      if (e.altKey && !e.ctrlKey && !e.metaKey && e.key.toLowerCase() === "w") {
        e.preventDefault();
        cycleWindows();
        return;
      }
      if (e.altKey && !e.ctrlKey && !e.metaKey && activeWin) {
        if (e.key === "ArrowLeft") {
          e.preventDefault();
          snapWindow(activeWin.id, "left");
        } else if (e.key === "ArrowRight") {
          e.preventDefault();
          snapWindow(activeWin.id, "right");
        } else if (e.key === "ArrowUp") {
          e.preventDefault();
          snapWindow(activeWin.id, "maximized");
        } else if (e.key === "ArrowDown") {
          e.preventDefault();
          snapWindow(activeWin.id, "none");
        }
      }
    };

    const onResize = () => {
      const area = workArea();
      setWindows((draft) => {
        for (const w of draft) {
          if (w.snap === "maximized") {
            w.x = 8;
            w.y = MENUBAR_HEIGHT + 8;
            w.width = area.width - 16;
            w.height = area.height - 16;
          } else if (w.snap === "left") {
            w.x = 8;
            w.y = MENUBAR_HEIGHT + 8;
            w.width = Math.floor((area.width - 24) / 2);
            w.height = area.height - 16;
          } else if (w.snap === "right") {
            const half = Math.floor((area.width - 24) / 2);
            w.x = 16 + half;
            w.y = MENUBAR_HEIGHT + 8;
            w.width = area.width - 24 - half;
            w.height = area.height - 16;
          } else {
            w.x = Math.min(w.x, Math.max(EDGE_PAD, area.width - 120));
            w.y = Math.min(w.y, Math.max(MENUBAR_HEIGHT, MENUBAR_HEIGHT + area.height - 80));
          }
        }
      });
    };

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", onResize);
    };
  });

  const value: WmContextValue = {
    windows,
    activeId,
    spotlightOpen,
    launchpadOpen,
    controlOpen,
    snapPreview,
    theme,
    wallpaper,
    brightness,
    terminalProfile,
    terminalFontSize,
    termCommand,
    desktopMenu,

    openApp,
    closeWindow,
    focusWindow: bringToFront,
    unfocusAll: () => {
      setActiveId(null);
      setDesktopMenu(null);
    },
    minimizeWindow,
    toggleMaximize,
    snapWindow,
    updateRect,
    setWindowTitle,
    cycleWindows,

    setSpotlightOpen,
    toggleSpotlight: () => {
      setControlOpen(false);
      setLaunchpadOpen(false);
      setDesktopMenu(null);
      setSpotlightOpen((v) => !v);
    },
    setLaunchpadOpen,
    toggleLaunchpad: () => {
      setControlOpen(false);
      setSpotlightOpen(false);
      setDesktopMenu(null);
      setLaunchpadOpen((v) => !v);
    },
    setControlOpen,
    toggleControl: () => {
      setSpotlightOpen(false);
      setLaunchpadOpen(false);
      setDesktopMenu(null);
      setControlOpen((v) => !v);
    },
    setSnapPreview,
    setThemeMode,
    toggleTheme: () => setThemeMode(theme() === "dark" ? "light" : "dark"),
    setWallpaperMode,
    setBrightness,
    setTerminalProfile,
    setTerminalFontSize,
    dispatchTerminalCommand,
    setDesktopMenu,
  };

  return <WmContext value={value}>{props.children}</WmContext>;
};

export function useWm(): WmContextValue {
  const ctx = useContext(WmContext);
  if (!ctx) throw new Error("useWm must be used inside WmProvider");
  return ctx;
}
