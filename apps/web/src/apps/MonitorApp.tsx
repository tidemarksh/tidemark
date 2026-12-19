// Authentic macOS Activity Monitor with single 50px Unified Toolbar (Traffic Lights inline + centered tabs).

import { Pause, Play, RotateCcw } from "@lucide/solid";
import { For, Match, Show, Switch, createMemo, createSignal } from "solid-js";

import { useRuntime } from "../runtime/machine.tsx";

function formatMb(kb: number): string {
  return `${(kb / 1024).toFixed(0)} MiB`;
}

function formatUptime(sec: number): string {
  const s = Math.floor(sec);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rem = s % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${rem}s`;
  return `${rem}s`;
}

export function MonitorApp() {
  const rt = useRuntime();
  const [tab, setTab] = createSignal<"cpu" | "services" | "logs">("cpu");

  const mem = createMemo(() => {
    const m = rt.stats()?.memory;
    if (!m || m.totalKb === 0) return { used: 0, total: 0, cached: 0, pct: 0 };
    return {
      used: m.usedKb,
      total: m.totalKb,
      cached: m.cachedKb,
      pct: Math.round((m.usedKb / m.totalKb) * 100),
    };
  });

  const spark = createMemo(() => {
    const pts = rt.cpuHistory;
    if (pts.length < 2) return "";
    const w = 150;
    const h = 34;
    const step = w / (pts.length - 1);
    return pts
      .map((v, i) => `${i === 0 ? "M" : "L"}${(i * step).toFixed(1)},${(h - (Math.min(100, v) / 100) * h).toFixed(1)}`)
      .join(" ");
  });

  return (
    <div class="mac-monitor">
      <div class="mac-unified-bar with-tl mac-drag-region">
        <span class="mac-unified-title">System Monitor</span>

        <div class="mac-seg center-seg">
          <button type="button" class={["mac-seg-btn", { active: tab() === "cpu" }]} onClick={() => setTab("cpu")}>
            CPU
          </button>
          <button
            type="button"
            class={["mac-seg-btn", { active: tab() === "services" }]}
            onClick={() => setTab("services")}
          >
            Services
          </button>
          <button type="button" class={["mac-seg-btn", { active: tab() === "logs" }]} onClick={() => setTab("logs")}>
            Console
          </button>
        </div>

        <div class="mac-toolbar-right">
          <Show
            when={rt.vmState() === "paused"}
            fallback={
              <button
                type="button"
                class="mac-btn"
                disabled={rt.vmState() !== "running"}
                onClick={() => rt.pauseMachine()}
              >
                <Pause size={12} /> Pause
              </button>
            }
          >
            <button type="button" class="mac-btn primary" onClick={() => rt.resumeMachine()}>
              <Play size={12} /> Resume
            </button>
          </Show>
          <button type="button" class="mac-btn" onClick={() => void rt.restartMachine()}>
            <RotateCcw size={12} /> Restart
          </button>
        </div>
      </div>

      <div class="mac-monitor-body">
        <Switch>
          <Match when={tab() === "cpu"}>
            <table class="mac-table striped">
              <thead>
                <tr>
                  <th>Process Name</th>
                  <th class="right">PID</th>
                  <th>User</th>
                  <th>State</th>
                  <th class="right">Memory</th>
                </tr>
              </thead>
              <tbody>
                <For each={rt.stats()?.processes ?? []} keyed={(p) => p.pid}>
                  {(p) => (
                    <tr>
                      <td title={p().cmdline}>
                        <strong>{p().name}</strong>
                      </td>
                      <td class="right mono-num muted">{p().pid}</td>
                      <td class="muted">{p().user || "root"}</td>
                      <td class="mono-num muted">{p().state}</td>
                      <td class="right mono-num">{(p().rssKb / 1024).toFixed(1)} MiB</td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </Match>

          <Match when={tab() === "services"}>
            <div class="mac-scroll">
              <div class="mac-group-box">
                <div class="mac-setting-row">
                  <div>
                    <strong>tidemark-agentd (C)</strong>
                    <div class="muted">Native multi-PTY, filesystem &amp; telemetry daemon (:7681)</div>
                  </div>
                  <span class="mac-pill ok">{rt.daemonAvailable() ? "Active" : "Fallback"}</span>
                </div>
                <div class="mac-setting-row">
                  <div>
                    <strong>Docker Engine</strong>
                    <div class="muted">
                      {rt.services().dockerActive
                        ? "Running"
                        : rt.services().dockerSocketActive
                          ? "Socket-activated on demand"
                          : "Stopped"}
                    </div>
                  </div>
                  <Show
                    when={rt.services().dockerInstalled && !rt.services().dockerActive}
                    fallback={<span class="mac-pill ok">{rt.services().dockerActive ? "Running" : "Ready"}</span>}
                  >
                    <button type="button" class="mac-btn" onClick={() => void rt.startService("docker")}>
                      Start Now
                    </button>
                  </Show>
                </div>
                <div class="mac-setting-row">
                  <div>
                    <strong>Code OSS Server</strong>
                    <div class="muted">
                      {rt.services().codeOssActive
                        ? "Running on :8000"
                        : rt.services().codeOssInstalled
                          ? "Installed (starts on demand when Code OSS opens)"
                          : "Bundled on x86_64 & aarch64"}
                    </div>
                  </div>
                  <Show
                    when={rt.services().codeOssInstalled && !rt.services().codeOssActive}
                    fallback={<span class="mac-pill">{rt.services().codeOssActive ? "Running" : "x86_64 / aarch64"}</span>}
                  >
                    <button type="button" class="mac-btn" onClick={() => void rt.startService("code-oss")}>
                      Start Now
                    </button>
                  </Show>
                </div>
              </div>
            </div>
          </Match>

          <Match when={tab() === "logs"}>
            <pre class="mac-log-view">{rt.logs.length > 0 ? rt.logs.join("\n") : "No machine logs yet."}</pre>
          </Match>
        </Switch>
      </div>

      <footer class="mac-monitor-footer">
        <div class="mac-mf-col">
          <div class="mac-mf-kv">
            <span>CPU Load</span>
            <strong class="mono-num">{(rt.stats()?.cpuPercent ?? 0).toFixed(1)}%</strong>
          </div>
          <div class="mac-mf-kv">
            <span>Cores</span>
            <strong class="mono-num">{rt.stats()?.cpus ?? 4} vCPU</strong>
          </div>
        </div>

        <div class="mac-mf-graph">
          <svg viewBox="0 0 150 34" preserveAspectRatio="none">
            <Show when={spark()}>
              <path d={spark()} fill="none" stroke="#30d158" stroke-width="1.8" />
            </Show>
          </svg>
        </div>

        <div class="mac-mf-col">
          <div class="mac-mf-kv">
            <span>Memory Used</span>
            <strong class="mono-num">
              {formatMb(mem().used)} / {formatMb(mem().total)}
            </strong>
          </div>
          <div class="mac-mf-kv">
            <span>Cached</span>
            <strong class="mono-num">{formatMb(mem().cached)}</strong>
          </div>
        </div>

        <div class="mac-mf-col">
          <div class="mac-mf-kv">
            <span>Architecture</span>
            <strong class="mono-num">{rt.archInfo().short}</strong>
          </div>
          <div class="mac-mf-kv">
            <span>Uptime</span>
            <strong class="mono-num">{rt.stats() ? formatUptime(rt.stats()!.uptimeSec) : "—"}</strong>
          </div>
        </div>
      </footer>
    </div>
  );
}
