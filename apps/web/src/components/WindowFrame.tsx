// Authentic macOS Sequoia WindowFrame:
//  - Unified/Sidebar apps (Finder, System Settings, Safari, Activity Monitor) use ONE unified 48-52px top bar
//    with Traffic Lights floating cleanly inside the top-left of the sidebar/toolbar (zero double headers!).
//  - Terminal & Code OSS use the classic sleek 28px macOS titlebar (with folder proxy icon & quick +Tab on Terminal).

import { Folder, Plus } from "@lucide/solid";
import { type ParentProps, Show } from "solid-js";

import { APPS } from "../wm/catalog.ts";
import { type DesktopWindow, MENUBAR_HEIGHT, type SnapMode, useWm } from "../wm/store.tsx";

type ResizeDir = "n" | "s" | "e" | "w" | "ne" | "nw" | "se" | "sw";

const UNIFIED_APPS = new Set(["files", "about", "ports", "monitor"]);

export function WindowFrame(props: ParentProps<{ win: DesktopWindow }>) {
  const wm = useWm();
  const isActive = () => wm.activeId() === props.win.id;
  const def = () => APPS[props.win.appId];
  const isUnified = () => UNIFIED_APPS.has(props.win.appId);
  const isTerminal = () => props.win.appId === "terminal";

  const beginDrag = (e: PointerEvent, captureEl: HTMLElement) => {
    if (e.button !== 0) return;
    wm.focusWindow(props.win.id);

    const startX = e.clientX;
    const startY = e.clientY;
    let origX = props.win.x;
    let origY = props.win.y;
    let restored = false;

    captureEl.setPointerCapture(e.pointerId);

    const onMove = (ev: PointerEvent) => {
      const dx = ev.clientX - startX;
      const dy = ev.clientY - startY;
      if (!restored && props.win.snap !== "none" && (Math.abs(dx) > 5 || Math.abs(dy) > 5)) {
        const w = props.win.restoreRect?.width ?? def().defaultSize.width;
        const h = props.win.restoreRect?.height ?? def().defaultSize.height;
        origX = Math.max(8, Math.min(ev.clientX - w / 2, window.innerWidth - w - 8));
        origY = Math.max(MENUBAR_HEIGHT, ev.clientY - 16);
        wm.updateRect(props.win.id, { x: origX, y: origY, width: w, height: h });
        restored = true;
        return;
      }
      wm.updateRect(props.win.id, {
        x: origX + dx,
        y: Math.max(MENUBAR_HEIGHT, origY + dy),
      });

      let snap: SnapMode = "none";
      if (ev.clientY <= MENUBAR_HEIGHT + 8) snap = "maximized";
      else if (ev.clientX <= 12) snap = "left";
      else if (ev.clientX >= window.innerWidth - 12) snap = "right";
      wm.setSnapPreview(snap);
    };

    const onUp = () => {
      captureEl.removeEventListener("pointermove", onMove);
      captureEl.removeEventListener("pointerup", onUp);
      captureEl.removeEventListener("pointercancel", onUp);
      const pending = wm.snapPreview();
      wm.setSnapPreview("none");
      if (pending !== "none") wm.snapWindow(props.win.id, pending);
    };

    captureEl.addEventListener("pointermove", onMove);
    captureEl.addEventListener("pointerup", onUp);
    captureEl.addEventListener("pointercancel", onUp);
    e.preventDefault();
  };

  const handleContainerPointerDown = (e: PointerEvent & { currentTarget: HTMLElement }) => {
    wm.focusWindow(props.win.id);
    if (!isUnified()) return;
    const target = e.target as HTMLElement;
    if (target.closest("button, input, textarea, a, select, .traffic-lights")) return;
    const dragRegion = target.closest(".mac-drag-region") as HTMLElement | null;
    if (dragRegion) beginDrag(e, dragRegion);
  };

  const handleContainerDblClick = (e: MouseEvent) => {
    if (!isUnified()) return;
    const target = e.target as HTMLElement;
    if (target.closest("button, input, textarea, a, .traffic-lights")) return;
    if (target.closest(".mac-drag-region")) wm.toggleMaximize(props.win.id);
  };

  const startResize = (dir: ResizeDir) => (e: PointerEvent & { currentTarget: HTMLElement }) => {
    if (e.button !== 0) return;
    wm.focusWindow(props.win.id);
    const startX = e.clientX;
    const startY = e.clientY;
    const orig = { x: props.win.x, y: props.win.y, w: props.win.width, h: props.win.height };
    const min = def().minSize;

    const el = e.currentTarget;
    el.setPointerCapture(e.pointerId);

    const onMove = (ev: PointerEvent) => {
      const dx = ev.clientX - startX;
      const dy = ev.clientY - startY;
      let { x, y, w, h } = orig;

      if (dir.includes("e")) w = Math.max(min.width, orig.w + dx);
      if (dir.includes("s")) h = Math.max(min.height, orig.h + dy);
      if (dir.includes("w")) {
        const nw = Math.max(min.width, orig.w - dx);
        x = orig.x + (orig.w - nw);
        w = nw;
      }
      if (dir.includes("n")) {
        const maxTop = orig.y + orig.h - min.height;
        const ny = Math.max(MENUBAR_HEIGHT, Math.min(maxTop, orig.y + dy));
        h = orig.h + (orig.y - ny);
        y = ny;
      }
      wm.updateRect(props.win.id, { x, y, width: w, height: h });
    };

    const onUp = () => {
      el.removeEventListener("pointermove", onMove);
      el.removeEventListener("pointerup", onUp);
      el.removeEventListener("pointercancel", onUp);
    };

    el.addEventListener("pointermove", onMove);
    el.addEventListener("pointerup", onUp);
    el.addEventListener("pointercancel", onUp);
    e.preventDefault();
    e.stopPropagation();
  };

  const trafficLights = (
    <div class="traffic-lights">
      <button
        type="button"
        class="tl close"
        aria-label="Close"
        onClick={(e) => {
          e.stopPropagation();
          wm.closeWindow(props.win.id);
        }}
      >
        <svg width="6" height="6" viewBox="0 0 6 6" aria-hidden="true">
          <path d="M1 1l4 4M5 1L1 5" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
        </svg>
      </button>
      <button
        type="button"
        class="tl minimize"
        aria-label="Minimize"
        onClick={(e) => {
          e.stopPropagation();
          wm.minimizeWindow(props.win.id);
        }}
      >
        <svg width="6" height="6" viewBox="0 0 6 6" aria-hidden="true">
          <path d="M1 3h4" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
        </svg>
      </button>
      <button
        type="button"
        class="tl zoom"
        aria-label="Zoom"
        onClick={(e) => {
          e.stopPropagation();
          wm.toggleMaximize(props.win.id);
        }}
      >
        <svg width="6" height="6" viewBox="0 0 6 6" aria-hidden="true">
          <path
            d="M1.2 4.8L4.8 1.2M2.2 1.2h2.6v2.6M3.8 4.8H1.2V2.2"
            fill="none"
            stroke="currentColor"
            stroke-width="1.1"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </button>
    </div>
  );

  return (
    <section
      class={[
        "mac-window",
        {
          active: isActive(),
          inactive: !isActive(),
          minimized: props.win.minimized,
          maximized: props.win.snap === "maximized",
          "is-terminal": isTerminal(),
          "term-light": isTerminal() && wm.terminalProfile() === "basic",
          "is-unified": isUnified(),
        },
      ]}
      style={{
        left: `${props.win.x}px`,
        top: `${props.win.y}px`,
        width: `${props.win.width}px`,
        height: `${props.win.height}px`,
        "z-index": props.win.zIndex,
      }}
      onPointerDown={handleContainerPointerDown}
      onDblClick={handleContainerDblClick}
      aria-label={props.win.title}
    >
      <Show when={!isUnified()} fallback={<div class="mac-tl-overlay">{trafficLights}</div>}>
        <header
          class="mac-titlebar"
          onPointerDown={(e) => {
            if ((e.target as HTMLElement).closest("button, .traffic-lights")) return;
            beginDrag(e, e.currentTarget);
          }}
          onDblClick={() => wm.toggleMaximize(props.win.id)}
        >
          {trafficLights}
          <div class="mac-titlebar-text">
            <Show when={isTerminal()}>
              <Folder size={13} class="mac-proxy-icon" />
            </Show>
            <span>{props.win.title}</span>
          </div>
          <div class="mac-titlebar-right">
            <Show when={isTerminal()}>
              <button
                type="button"
                class="mac-titlebar-plus"
                title="New Tab (⌥T)"
                onClick={(e) => {
                  e.stopPropagation();
                  wm.dispatchTerminalCommand("new-tab", props.win.id);
                }}
              >
                <Plus size={13} />
              </button>
            </Show>
          </div>
        </header>
      </Show>

      <div class="mac-win-body">{props.children}</div>

      <div class="resize-handle n" onPointerDown={startResize("n")} />
      <div class="resize-handle s" onPointerDown={startResize("s")} />
      <div class="resize-handle e" onPointerDown={startResize("e")} />
      <div class="resize-handle w" onPointerDown={startResize("w")} />
      <div class="resize-handle ne" onPointerDown={startResize("ne")} />
      <div class="resize-handle nw" onPointerDown={startResize("nw")} />
      <div class="resize-handle se" onPointerDown={startResize("se")} />
      <div class="resize-handle sw" onPointerDown={startResize("sw")} />
    </section>
  );
}
