// Authentic macOS Dock with 60fps damped-spring magnification wave (adapted from PuruVJ/macos-web MIT),
// fixed-slot center measurement (zero jitter), click bounce, and frosted tooltips with caret.

import { For, createSignal, onSettled } from "solid-js";

import { type AppId, DOCK_APPS } from "../wm/catalog.ts";
import { useWm } from "../wm/store.tsx";
import { MacAppIcon } from "./MacIcons.tsx";

const BASE = 50;
const LIMIT = BASE * 5.6;

function targetWidthForDistance(dist: number): number {
  const d = Math.abs(dist);
  if (d >= LIMIT) return BASE;
  // PuruVJ/macos-web 7-point piecewise smooth magnification curve
  const stops = [0, LIMIT / 2, LIMIT / 1.25, LIMIT];
  const scales = [1.74, 1.36, 1.1, 1.0];
  for (let i = 0; i < stops.length - 1; i++) {
    if (d <= stops[i + 1]) {
      const t = (d - stops[i]) / (stops[i + 1] - stops[i]);
      const s = scales[i] + (scales[i + 1] - scales[i]) * t;
      return BASE * s;
    }
  }
  return BASE;
}

interface DockIconProps {
  kind: AppId | "launchpad" | "vm";
  label: string;
  running?: boolean;
  mouseX: () => number | null;
  href?: string;
  onClick?: (e: MouseEvent) => void;
}

function DockIcon(props: DockIconProps) {
  let slotRef: HTMLElement | undefined;
  let glyphRef: HTMLSpanElement | undefined;
  const [bouncing, setBouncing] = createSignal(false);

  // Smooth 60fps damped spring driving icon width directly on DOM (zero reactive re-render overhead!)
  onSettled(() => {
    let current = BASE;
    let velocity = 0;
    let rafId = 0;
    const stiffness = 0.22;
    const damping = 0.58;

    const tick = () => {
      const mx = props.mouseX();
      let target = BASE;
      if (mx !== null && slotRef) {
        const rect = slotRef.getBoundingClientRect();
        const center = rect.left + rect.width / 2;
        target = targetWidthForDistance(mx - center);
      }
      const force = (target - current) * stiffness;
      velocity = (velocity + force) * damping;
      current += velocity;
      if (Math.abs(target - current) < 0.08 && Math.abs(velocity) < 0.08) {
        current = target;
        velocity = 0;
      }
      if (glyphRef) {
        const px = `${current.toFixed(2)}px`;
        glyphRef.style.width = px;
        glyphRef.style.height = px;
      }
      rafId = requestAnimationFrame(tick);
    };

    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  });

  const triggerBounce = () => {
    if (props.running) return;
    setBouncing(true);
    window.setTimeout(() => setBouncing(false), 540);
  };

  const inner = (
    <>
      <span class="mac-dock-tooltip">{props.label}</span>
      <span
        ref={(el) => (glyphRef = el)}
        class={["mac-dock-glyph", { bouncing: bouncing() }]}
        style={{ width: `${BASE}px`, height: `${BASE}px` }}
      >
        <MacAppIcon kind={props.kind} size={96} fill />
      </span>
      <span class={["mac-dock-dot", { visible: Boolean(props.running) }]} />
    </>
  );

  if (props.href) {
    return (
      <a
        ref={(el) => (slotRef = el)}
        class="mac-dock-btn"
        href={props.href}
        target="_blank"
        rel="noopener"
        aria-label={props.label}
      >
        {inner}
      </a>
    );
  }

  return (
    <button
      ref={(el) => (slotRef = el)}
      type="button"
      class="mac-dock-btn"
      aria-label={props.label}
      onClick={(e) => {
        triggerBounce();
        props.onClick?.(e);
      }}
    >
      {inner}
    </button>
  );
}

export function Dock() {
  const wm = useWm();
  const [mouseX, setMouseX] = createSignal<number | null>(null);

  const handleAppClick = (appId: AppId, e: MouseEvent) => {
    if (appId === "terminal" && e.shiftKey) {
      wm.openApp("terminal", { title: "dev — -bash", forceNew: true });
      return;
    }
    const open = wm.windows.filter((w) => w.appId === appId);
    if (open.length === 0) {
      wm.openApp(appId, appId === "terminal" ? { title: "dev — -bash", payload: { console: true } } : undefined);
      return;
    }
    const active = open.find((w) => w.id === wm.activeId() && !w.minimized);
    if (active && open.length === 1) {
      wm.minimizeWindow(active.id);
    } else if (active && open.length > 1) {
      const idx = open.findIndex((w) => w.id === active.id);
      wm.focusWindow(open[(idx + 1) % open.length].id);
    } else {
      const top = [...open].sort((a, b) => b.zIndex - a.zIndex)[0];
      wm.focusWindow(top.id);
    }
  };

  return (
    <nav class="mac-dock-wrap" aria-label="Dock">
      <div class="mac-dock" onMouseMove={(e) => setMouseX(e.clientX)} onMouseLeave={() => setMouseX(null)}>
        <DockIcon
          kind="files"
          label="Files"
          running={wm.windows.some((w) => w.appId === "files")}
          mouseX={mouseX}
          onClick={(e) => handleAppClick("files", e)}
        />
        <DockIcon
          kind="launchpad"
          label="Applications"
          running={wm.launchpadOpen()}
          mouseX={mouseX}
          onClick={() => wm.toggleLaunchpad()}
        />

        <For each={DOCK_APPS.filter((a) => a.id !== "files")} keyed={(a) => a.id}>
          {(app) => (
            <DockIcon
              kind={app().id}
              label={app().title}
              running={wm.windows.some((w) => w.appId === app().id)}
              mouseX={mouseX}
              onClick={(e) => handleAppClick(app().id, e)}
            />
          )}
        </For>

        <span class="mac-dock-divider" aria-hidden="true" />

        <DockIcon kind="vm" label="VM Manager" mouseX={mouseX} href="https://vm.tidemark.sh/" />
      </div>
    </nav>
  );
}
