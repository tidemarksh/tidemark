// Built-in multi-tab Browser for Linux guest servers & Portals:
//  - Production (`tidemark.sh`): embeds isolated `https://{name}-portal.tidemark.sh/` directly in an iframe
//    (COEP/CORP same-site enabled), giving native SPA/Cookie/WebSocket fidelity right inside the desktop window.
//  - Local dev / LAN (`https://192.168.x.x:5180/`): fetches directly through `vm.port(port).fetch()` and renders
//    inside a sandboxed srcdoc iframe with bridged link & form navigation — zero wildcard DNS needed!
//  - Always offers a Pop-out (↗) button to open any port in a full host browser tab.

import {
  AlertCircle,
  ChevronLeft,
  ChevronRight,
  ExternalLink,
  Globe,
  Home,
  Loader2,
  Lock,
  Play,
  Plus,
  RotateCw,
  X,
} from "@lucide/solid";
import { For, Match, Show, Switch, createMemo, createSignal, onSettled } from "solid-js";

import { type GuestUrl, formatGuestUrl, parseGuestAddress } from "../runtime/browser-fetch.ts";
import { useRuntime } from "../runtime/machine.tsx";

interface BrowserTab {
  id: string;
  title: string;
  /** null = Start Page (Quick Launch + Listening Ports) */
  url: GuestUrl | null;
  history: (GuestUrl | null)[];
  histIdx: number;
  loading: boolean;
  error: string | null;
  srcdoc: string | null;
  portalSrc: string | null;
  status: number | null;
  reloadNonce: number;
}

// Render guest HTTP servers directly via `vm.port(port).fetch()` inside the in-window browser
// so it works instantaneously in every browser without cross-origin iframe Storage Partitioning
// or Service Worker delays. Top-level isolated Portals (`https://{name}-portal.tidemark.sh/`)
// remain one click away via the Pop-out (↗) button (or `?portal-iframe=1` for testing).
const USE_PORTAL_IFRAME = new URLSearchParams(location.search).has("portal-iframe");

function makeStartTab(id: string): BrowserTab {
  return {
    id,
    title: "Start Page",
    url: null,
    history: [null],
    histIdx: 0,
    loading: false,
    error: null,
    srcdoc: null,
    portalSrc: null,
    status: null,
    reloadNonce: 0,
  };
}

export function PortsApp() {
  const rt = useRuntime();

  let tabSeq = 1;
  const firstTab = makeStartTab(`btab-${tabSeq++}`);
  const [tabs, setTabs] = createSignal<BrowserTab[]>([firstTab]);
  const [activeId, setActiveId] = createSignal<string>(firstTab.id);
  const [addressInput, setAddressInput] = createSignal("");
  const [busy, setBusy] = createSignal<string | null>(null);
  const [notice, setNotice] = createSignal<string | null>(null);

  const activeTab = createMemo(() => tabs().find((t) => t.id === activeId()) ?? tabs()[0]);
  const listeningPorts = createMemo(() => (rt.stats()?.ports ?? []).filter((p) => !p.internal));

  const patchTab = (id: string, fn: (t: BrowserTab) => BrowserTab) => {
    setTabs((prev) => prev.map((t) => (t.id === id ? fn(t) : t)));
  };

  const syncAddressFromTab = (t: BrowserTab | undefined) => {
    setAddressInput(t?.url ? formatGuestUrl(t.url) : "");
  };

  const selectTab = (id: string) => {
    setActiveId(id);
    syncAddressFromTab(tabs().find((t) => t.id === id));
  };

  const buildPortalHref = (target: GuestUrl): string => {
    const base = new URL(rt.openPort(target.port));
    const p = target.path.startsWith("/") ? target.path : `/${target.path}`;
    const u = new URL(p, base.origin);
    for (const [k, v] of base.searchParams) {
      if (!u.searchParams.has(k)) u.searchParams.set(k, v);
    }
    return u.href;
  };

  const loadIntoTab = async (
    tabId: string,
    target: GuestUrl | null,
    opts?: { pushHistory?: boolean; method?: string; body?: string },
  ) => {
    const push = opts?.pushHistory ?? true;

    if (target === null) {
      patchTab(tabId, (t) => {
        const history = push ? [...t.history.slice(0, t.histIdx + 1), null] : t.history;
        const histIdx = push ? history.length - 1 : t.histIdx;
        return {
          ...t,
          title: "Start Page",
          url: null,
          history,
          histIdx,
          loading: false,
          error: null,
          srcdoc: null,
          portalSrc: null,
          status: null,
        };
      });
      if (activeId() === tabId) setAddressInput("");
      return;
    }

    const normalized: GuestUrl = {
      port: target.port,
      path: target.path.startsWith("/") ? target.path : `/${target.path}`,
    };

    patchTab(tabId, (t) => {
      const history = push ? [...t.history.slice(0, t.histIdx + 1), normalized] : t.history;
      const histIdx = push ? history.length - 1 : t.histIdx;
      return {
        ...t,
        title: `localhost:${normalized.port}`,
        url: normalized,
        history,
        histIdx,
        loading: true,
        error: null,
        reloadNonce: t.reloadNonce + 1,
      };
    });
    if (activeId() === tabId) setAddressInput(formatGuestUrl(normalized));

    if (USE_PORTAL_IFRAME) {
      try {
        const portalSrc = buildPortalHref(normalized);
        patchTab(tabId, (t) => ({
          ...t,
          portalSrc,
          srcdoc: null,
          loading: false,
          error: null,
        }));
      } catch (e) {
        patchTab(tabId, (t) => ({
          ...t,
          loading: false,
          error: e instanceof Error ? e.message : String(e),
        }));
      }
      return;
    }

    try {
      const rendered = await rt.fetchPage(tabId, normalized, { method: opts?.method, body: opts?.body });
      patchTab(tabId, (t) => {
        // Ignore stale response if tab navigated elsewhere while fetching
        if (!t.url || t.url.port !== normalized.port) return t;
        return {
          ...t,
          title: rendered.title || `localhost:${rendered.url.port}`,
          url: rendered.url,
          srcdoc: rendered.srcdoc,
          portalSrc: null,
          status: rendered.status,
          loading: false,
          error: null,
        };
      });
      if (activeId() === tabId) setAddressInput(formatGuestUrl(rendered.url));
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      patchTab(tabId, (t) => ({
        ...t,
        loading: false,
        error: `Could not connect to localhost:${normalized.port} (${msg})`,
        srcdoc: null,
        portalSrc: null,
      }));
    }
  };

  const openUrlInTab = (target: GuestUrl, opts?: { newTab?: boolean }) => {
    const cur = activeTab();
    if (opts?.newTab || (cur && cur.url !== null && cur.url.port !== target.port)) {
      const id = `btab-${tabSeq++}`;
      const fresh = makeStartTab(id);
      setTabs((prev) => [...prev, fresh]);
      setActiveId(id);
      void loadIntoTab(id, target, { pushHistory: true });
      return;
    }
    if (cur) void loadIntoTab(cur.id, target, { pushHistory: true });
  };

  const addBlankTab = () => {
    const id = `btab-${tabSeq++}`;
    const fresh = makeStartTab(id);
    setTabs((prev) => [...prev, fresh]);
    selectTab(id);
  };

  const closeTab = (id: string) => {
    const list = tabs();
    if (list.length <= 1) {
      void loadIntoTab(id, null, { pushHistory: true });
      return;
    }
    const idx = list.findIndex((t) => t.id === id);
    const next = list.filter((t) => t.id !== id);
    setTabs(next);
    if (activeId() === id) {
      const target = next[Math.max(0, idx - 1)];
      selectTab(target.id);
    }
  };

  const goBack = () => {
    const t = activeTab();
    if (!t || t.histIdx <= 0) return;
    const nextIdx = t.histIdx - 1;
    const dest = t.history[nextIdx];
    patchTab(t.id, (cur) => ({ ...cur, histIdx: nextIdx }));
    void loadIntoTab(t.id, dest, { pushHistory: false });
  };

  const goForward = () => {
    const t = activeTab();
    if (!t || t.histIdx >= t.history.length - 1) return;
    const nextIdx = t.histIdx + 1;
    const dest = t.history[nextIdx];
    patchTab(t.id, (cur) => ({ ...cur, histIdx: nextIdx }));
    void loadIntoTab(t.id, dest, { pushHistory: false });
  };

  const reloadActive = () => {
    const t = activeTab();
    if (!t || !t.url) return;
    void loadIntoTab(t.id, t.url, { pushHistory: false });
  };

  const popOutExternal = (target?: GuestUrl | null) => {
    const u = target ?? activeTab()?.url;
    if (!u) return;
    try {
      window.open(buildPortalHref(u), "_blank", "noopener");
    } catch {
      window.open(rt.openPort(u.port), "_blank", "noopener");
    }
  };

  // Listen for link clicks / form submissions bridged from sandboxed srcdoc iframes
  onSettled(() => {
    const onMessage = (ev: MessageEvent) => {
      const d = ev.data as
        | {
            type?: string;
            tabId?: string;
            dest?: { port?: number; path?: string; external?: string };
            method?: string;
            body?: string;
            title?: string;
          }
        | undefined;
      if (!d || typeof d !== "object") return;
      if (d.type === "tm-browser-title" && d.tabId && d.title) {
        patchTab(d.tabId, (t) => ({ ...t, title: d.title! }));
      } else if (d.type === "tm-browser-nav" && d.tabId && d.dest) {
        if (d.dest.external) {
          window.open(d.dest.external, "_blank", "noopener");
        } else if (typeof d.dest.port === "number" && typeof d.dest.path === "string") {
          void loadIntoTab(d.tabId, { port: d.dest.port, path: d.dest.path }, { method: d.method, body: d.body });
        }
      }
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  });

  const handleAddressSubmit = (e: SubmitEvent) => {
    e.preventDefault();
    const raw = addressInput().trim();
    if (!raw) {
      const cur = activeTab();
      if (cur) void loadIntoTab(cur.id, null);
      return;
    }
    const parsed = parseGuestAddress(raw);
    if (!parsed) {
      setNotice("Enter a Linux port or localhost URL (e.g. 8080 or localhost:8080/path).");
      return;
    }
    setNotice(null);
    const cur = activeTab();
    if (cur) void loadIntoTab(cur.id, parsed, { pushHistory: true });
  };

  const waitAndOpen = async (port: number, label: string) => {
    for (let i = 0; i < 20; i++) {
      try {
        await rt.fetchPage("probe", { port, path: "/" });
        setNotice(null);
        openUrlInTab({ port, path: "/" });
        return;
      } catch {
        await new Promise((r) => setTimeout(r, 400));
      }
    }
    setNotice(`${label} started on :${port} — click Open below if it is still warming up.`);
  };

  const launchNginx = async () => {
    setBusy("nginx");
    setNotice("Starting nginx:alpine via Docker…");
    try {
      const r = await rt.exec("/bin/sh", [
        "-c",
        "docker rm -f web >/dev/null 2>&1 || true; docker run -d --rm --name web -p 8080:80 nginx:alpine",
      ]);
      if (r.code === 0) {
        await waitAndOpen(8080, "nginx");
      } else {
        setNotice(`docker failed: ${r.stderr.trim()}`);
      }
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  const launchPythonHttp = async () => {
    setBusy("python");
    setNotice("Starting Python HTTP server on :8081…");
    try {
      const r = await rt.exec("/bin/sh", [
        "-c",
        "systemctl stop tidemark-http-8081.service >/dev/null 2>&1 || true; systemctl reset-failed tidemark-http-8081.service >/dev/null 2>&1 || true; systemd-run --unit=tidemark-http-8081 --property=WorkingDirectory=/home/dev /usr/bin/python3 -m http.server 8081",
      ]);
      if (r.code !== 0) {
        setNotice(`Python HTTP failed: ${r.stderr.trim()}`);
        return;
      }
      await waitAndOpen(8081, "Python HTTP");
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  const launchNodeInfo = async () => {
    setBusy("node");
    setNotice("Starting Node.js ISA demo server on :8082…");
    const code = `
const http = require("http"), os = require("os");
http.createServer((req, res) => {
  res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
  res.end(\`<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Node.js on \${os.arch()}</title><style>
    body{font-family:-apple-system,BlinkMacSystemFont,sans-serif;background:#0f172a;color:#f8fafc;margin:0;padding:48px 40px;line-height:1.6}
    .card{max-width:560px;background:rgba(255,255,255,0.06);border:1px solid rgba(255,255,255,0.12);border-radius:16px;padding:28px 32px}
    h1{margin:0 0 8px;font-size:24px}
    .badge{display:inline-block;padding:3px 10px;border-radius:999px;background:#0284c7;font-size:12px;font-weight:600}
    code{background:rgba(255,255,255,0.1);padding:2px 6px;border-radius:5px}
  </style></head><body><div class="card">
    <span class="badge">\${os.arch()} · Linux \${os.release()}</span>
    <h1>Served from Linux in WebAssembly</h1>
    <p>Path: <code>\${req.url}</code> · CPUs: <b>\${os.cpus().length}</b> · Uptime: <b>\${Math.round(os.uptime())}s</b></p>
    <p><a href="/hello" style="color:#38bdf8">Test in-window navigation → /hello</a></p>
  </div></body></html>\`);
}).listen(8082, "0.0.0.0");
`.trim();
    try {
      const r = await rt.exec("/bin/sh", [
        "-c",
        `systemctl stop tidemark-node-8082.service >/dev/null 2>&1 || true; systemctl reset-failed tidemark-node-8082.service >/dev/null 2>&1 || true; cat <<'EOF' > /tmp/tidemark-demo-8082.js\n${code}\nEOF\nsystemd-run --unit=tidemark-node-8082 /usr/local/bin/node /tmp/tidemark-demo-8082.js || systemd-run --unit=tidemark-node-8082 /usr/bin/node /tmp/tidemark-demo-8082.js`,
      ]);
      if (r.code !== 0) {
        setNotice(`Node.js failed: ${r.stderr.trim()}`);
        return;
      }
      await waitAndOpen(8082, "Node.js");
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div class="mac-safari">
      {/* Unified browser toolbar with Traffic Lights inline + nav controls + URL pill */}
      <div class="mac-unified-bar with-tl browser-bar mac-drag-region">
        <div class="mac-nav-group">
          <button
            type="button"
            class="mac-icon-btn"
            disabled={!activeTab() || activeTab()!.histIdx <= 0}
            title="Back"
            onClick={goBack}
          >
            <ChevronLeft size={15} />
          </button>
          <button
            type="button"
            class="mac-icon-btn"
            disabled={!activeTab() || activeTab()!.histIdx >= activeTab()!.history.length - 1}
            title="Forward"
            onClick={goForward}
          >
            <ChevronRight size={15} />
          </button>
          <button type="button" class="mac-icon-btn" disabled={!activeTab()?.url} title="Reload" onClick={reloadActive}>
            <RotateCw size={13} class={activeTab()?.loading ? "spin" : undefined} />
          </button>
          <button
            type="button"
            class="mac-icon-btn"
            title="Start Page"
            onClick={() => {
              const cur = activeTab();
              if (cur) void loadIntoTab(cur.id, null);
            }}
          >
            <Home size={13} />
          </button>
        </div>

        <form class="mac-url-pill browser-url" onSubmit={handleAddressSubmit}>
          <Show when={activeTab()?.url} fallback={<Globe size={12} class="muted" />}>
            <Lock size={12} class="muted" />
          </Show>
          <input
            type="text"
            value={addressInput()}
            onInput={(e) => setAddressInput(e.currentTarget.value)}
            placeholder="localhost:8080 or port number…"
            aria-label="Browser address"
          />
          <Show when={activeTab()?.loading}>
            <Loader2 size={12} class="spin muted" />
          </Show>
          <button type="submit" class="mac-btn primary compact-go">
            Go
          </button>
        </form>

        <div class="mac-browser-actions">
          <button
            type="button"
            class="mac-icon-btn"
            disabled={!activeTab()?.url}
            title="Open in New Browser Tab (Portal)"
            onClick={() => popOutExternal()}
          >
            <ExternalLink size={14} />
          </button>
        </div>
      </div>

      {/* Browser Tab Strip */}
      <div class="mac-browser-tabs" role="tablist">
        <For each={tabs()} keyed={(t) => t.id}>
          {(tab) => (
            <div
              role="tab"
              aria-selected={activeId() === tab().id ? "true" : "false"}
              class={["mac-browser-tab", { active: activeId() === tab().id }]}
              onClick={() => selectTab(tab().id)}
            >
              <Globe size={11} class="muted" />
              <span class="truncate">{tab().title}</span>
              <button
                type="button"
                class="mac-browser-tab-close"
                aria-label="Close tab"
                onClick={(e) => {
                  e.stopPropagation();
                  closeTab(tab().id);
                }}
              >
                <X size={10} />
              </button>
            </div>
          )}
        </For>
        <button type="button" class="mac-browser-tab-add" title="New Tab" onClick={addBlankTab}>
          <Plus size={13} />
        </button>
      </div>

      {/* Active Tab Content */}
      <div class="mac-browser-viewport">
        <Switch>
          <Match when={rt.phase() !== "ready"}>
            <div class="mac-empty">
              <Loader2 size={20} class="spin muted" />
              <p>{rt.bootMessage()}</p>
            </div>
          </Match>

          <Match when={activeTab()?.url === null}>
            <div class="mac-scroll">
              <div class="mac-section-title">Quick Launch in Linux</div>
              <div class="mac-card-grid-3">
                <button
                  type="button"
                  class="mac-launch-card"
                  disabled={busy() !== null}
                  onClick={() => void launchNginx()}
                >
                  <div class="mac-launch-top">
                    <strong>Docker · nginx</strong>
                    <span class="mac-pill">:8080</span>
                  </div>
                  <p>Starts nginx:alpine via Docker and opens it right here</p>
                  <span class="mac-link-cta">
                    {busy() === "nginx" ? <Loader2 size={12} class="spin" /> : <Play size={12} />} Launch &amp; Open
                  </span>
                </button>

                <button
                  type="button"
                  class="mac-launch-card"
                  disabled={busy() !== null}
                  onClick={() => void launchPythonHttp()}
                >
                  <div class="mac-launch-top">
                    <strong>Python HTTP</strong>
                    <span class="mac-pill">:8081</span>
                  </div>
                  <p>Serves /home/dev with python3 -m http.server</p>
                  <span class="mac-link-cta">
                    {busy() === "python" ? <Loader2 size={12} class="spin" /> : <Play size={12} />} Launch &amp; Open
                  </span>
                </button>

                <button
                  type="button"
                  class="mac-launch-card"
                  disabled={busy() !== null}
                  onClick={() => void launchNodeInfo()}
                >
                  <div class="mac-launch-top">
                    <strong>Node.js ISA Page</strong>
                    <span class="mac-pill">:8082</span>
                  </div>
                  <p>Live guest architecture &amp; interactive link demo</p>
                  <span class="mac-link-cta">
                    {busy() === "node" ? <Loader2 size={12} class="spin" /> : <Play size={12} />} Launch &amp; Open
                  </span>
                </button>
              </div>

              <Show when={notice()}>{(n) => <div class="mac-notice">{n()}</div>}</Show>

              <div class="mac-section-title">Listening Guest Ports</div>
              <div class="mac-group-box">
                <Show
                  when={listeningPorts().length > 0}
                  fallback={
                    <div class="mac-empty compact">
                      <Globe size={18} class="muted" />
                      <p>No servers listening yet. Launch one above or start any server in Terminal.</p>
                    </div>
                  }
                >
                  <table class="mac-table">
                    <thead>
                      <tr>
                        <th>Port</th>
                        <th>Process</th>
                        <th>Bind Address</th>
                        <th class="right">Action</th>
                      </tr>
                    </thead>
                    <tbody>
                      <For each={listeningPorts()} keyed={(p) => p.port}>
                        {(item) => (
                          <tr>
                            <td class="mono-num">
                              <strong>:{item().port}</strong>
                            </td>
                            <td>
                              {item().process}
                              <Show when={item().pid !== null}>
                                <span class="muted"> ({item().pid})</span>
                              </Show>
                            </td>
                            <td class="mono-num muted">{item().address}</td>
                            <td class="right">
                              <div class="mac-inline-actions">
                                <button
                                  type="button"
                                  class="mac-btn primary"
                                  onClick={() => openUrlInTab({ port: item().port, path: "/" })}
                                >
                                  Open
                                </button>
                                <button
                                  type="button"
                                  class="mac-icon-btn"
                                  title="Open in external tab"
                                  onClick={() => popOutExternal({ port: item().port, path: "/" })}
                                >
                                  <ExternalLink size={12} />
                                </button>
                              </div>
                            </td>
                          </tr>
                        )}
                      </For>
                    </tbody>
                  </table>
                </Show>
              </div>
            </div>
          </Match>

          <Match when={activeTab()?.error !== null}>
            <div class="mac-browser-err">
              <AlertCircle size={26} class="muted" />
              <h3>Can’t Open Page</h3>
              <p class="muted">{activeTab()?.error}</p>
              <div class="mac-btn-row">
                <button type="button" class="mac-btn primary" onClick={reloadActive}>
                  <RotateCw size={12} /> Try Again
                </button>
                <button
                  type="button"
                  class="mac-btn"
                  onClick={() => {
                    const cur = activeTab();
                    if (cur) void loadIntoTab(cur.id, null);
                  }}
                >
                  Start Page
                </button>
              </div>
            </div>
          </Match>

          <Match when={activeTab()?.portalSrc !== null}>
            <iframe
              class="mac-browser-frame"
              title={activeTab()?.title ?? "Portal"}
              src={activeTab()!.portalSrc!}
              allow="clipboard-read; clipboard-write"
            />
          </Match>

          <Match when={activeTab()?.srcdoc !== null}>
            <iframe
              class="mac-browser-frame"
              title={activeTab()?.title ?? "Guest Preview"}
              sandbox="allow-scripts allow-forms allow-modals allow-popups"
              srcdoc={activeTab()!.srcdoc!}
            />
          </Match>

          <Match when={activeTab()?.loading}>
            <div class="mac-empty">
              <Loader2 size={20} class="spin muted" />
              <p>Loading {activeTab()?.url ? formatGuestUrl(activeTab()!.url!) : ""}…</p>
            </div>
          </Match>
        </Switch>
      </div>
    </div>
  );
}
