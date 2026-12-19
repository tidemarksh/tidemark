// Reactive VM controller for Tidemark Web OS with first-class multi-ISA switching
// (x86_64-light, aarch64-light, riscv64-light), fast prepared snapshot resume,
// graceful cloud-image fallback, console multiplexing, live telemetry, and on-demand services.

import {
  type Accessor,
  type ParentComponent,
  createContext,
  createSignal,
  createStore,
  onSettled,
  useContext,
} from "solid-js";
import {
  type Machine,
  type MachineState,
  type RelayLink,
  createMachine,
  openPortal,
  opfs,
  prepared,
} from "@tidemarksh/sdk";

import { offerEditorHost } from "../editor/host.ts";
import { portalSite } from "../portal-site.ts";
import { type GuestUrl, type RenderedPage, fetchGuestPage } from "./browser-fetch.ts";
import { ASSETS, PREPARED, RELAY } from "../site.ts";
import {
  GuestAgentClient,
  type GuestIdentity,
  type GuestStats,
  type PtyConnection,
  type ServiceStatus,
} from "./agent.ts";

export type IsaArch = "x86_64" | "aarch64" | "riscv64";

export interface ArchDescriptor {
  id: IsaArch;
  label: string;
  short: string;
  cpuModel: string;
  kind: string;
  preparedDir: string;
  cloudImage: string;
  supportsCodeOss: boolean;
}

export const ARCHES: Record<IsaArch, ArchDescriptor> = {
  x86_64: {
    id: "x86_64",
    label: "x86-64",
    short: "x86_64",
    cpuModel: "x86-64-v2",
    kind: "x86_64-light",
    preparedDir: "web-x86_64",
    cloudImage: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2",
    supportsCodeOss: true,
  },
  aarch64: {
    id: "aarch64",
    label: "Arm64",
    short: "aarch64",
    cpuModel: "Armv8.0-A",
    kind: "aarch64-light",
    preparedDir: "web-aarch64",
    cloudImage: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.qcow2",
    supportsCodeOss: false,
  },
  riscv64: {
    id: "riscv64",
    label: "RISC-V 64",
    short: "riscv64",
    cpuModel: "RVA23",
    kind: "riscv64-light",
    preparedDir: "web-riscv64",
    cloudImage: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-generic-riscv64.qcow2",
    supportsCodeOss: false,
  },
};

export const ARCH_LIST: ArchDescriptor[] = [ARCHES.x86_64, ARCHES.aarch64, ARCHES.riscv64];

export type BootPhase = "idle" | "fetching" | "resuming" | "booting" | "ready" | "error";

export interface RuntimeContextValue {
  arch: Accessor<IsaArch>;
  archInfo: Accessor<ArchDescriptor>;
  vmState: Accessor<MachineState>;
  phase: Accessor<BootPhase>;
  bootMessage: Accessor<string>;
  bootElapsedMs: Accessor<number | null>;
  bootSource: Accessor<"prepared" | "cloud" | null>;
  errorMessage: Accessor<string | null>;
  identity: Accessor<GuestIdentity | null>;
  stats: Accessor<GuestStats | null>;
  cpuHistory: number[];
  relay: Accessor<RelayLink | null>;
  logs: string[];
  daemonAvailable: Accessor<boolean>;
  services: Accessor<ServiceStatus>;
  bootGeneration: Accessor<number>;

  switchArch(next: IsaArch): Promise<void>;
  restartMachine(): Promise<void>;
  pauseMachine(): void;
  resumeMachine(): void;

  /** Primary serial console (`hvc0`) fan-out so any terminal can attach & replay recent output. */
  attachConsole(onOutput: (chunk: Uint8Array) => void): { send: (text: string) => void; detach: () => void };
  /** Sync the guest's `hvc0` tty dimensions (`stty size`) with the visible Terminal viewport. */
  resizeConsole(cols: number, rows: number): void;
  /** Open an independent PTY session over `tidemark-agentd` (when available). */
  openPty(opts: { cols: number; rows: number; cwd?: string; cmd?: string }): Promise<PtyConnection>;
  /** Direct access to the GuestAgentClient (files, stats, services). */
  agent(): GuestAgentClient | null;
  /** Execute a one-shot command via qemu-guest-agent. */
  exec(path: string, args?: string[]): Promise<{ code: number; stdout: string; stderr: string }>;
  /** Open a guest TCP port in an isolated Portal browser tab. */
  openPort(port: number): string;
  /** Fetch a guest HTTP page directly for the built-in browser (used in dev / LAN preview). */
  fetchPage(tabId: string, target: GuestUrl, opts?: { method?: string; body?: string }): Promise<RenderedPage>;
  /** Start an on-demand service (`code-oss` or `docker`). */
  startService(service: "code-oss" | "docker"): Promise<void>;
}

const RuntimeContext = createContext<RuntimeContextValue>();

const MAX_LOG_LINES = 250;
const MAX_CONSOLE_REPLAY = 64 * 1024;
const MAX_CPU_HISTORY = 36;
const EDITOR_PORT = 8000;
const decoder = new TextDecoder();

function initialArch(): IsaArch {
  const param = new URLSearchParams(location.search).get("arch");
  if (param === "x86_64" || param === "aarch64" || param === "riscv64") return param;
  const saved = localStorage.getItem("tidemark.arch");
  if (saved === "x86_64" || saved === "aarch64" || saved === "riscv64") return saved;
  return "x86_64";
}

const EMPTY_SERVICES: ServiceStatus = {
  codeOssInstalled: false,
  codeOssActive: false,
  dockerInstalled: false,
  dockerActive: false,
  dockerSocketActive: false,
};

async function preparedExists(url: string): Promise<boolean> {
  try {
    const r = await fetch(url);
    if (!r.ok) return false;
    const ct = r.headers.get("content-type") ?? "";
    if (!ct.includes("json")) return false;
    const data = (await r.json()) as { version?: number; kind?: string };
    return data?.version === 1 && typeof data?.kind === "string";
  } catch {
    return false;
  }
}

export const RuntimeProvider: ParentComponent = (props) => {
  const [arch, setArch] = createSignal<IsaArch>(initialArch());
  const [vmState, setVmState] = createSignal<MachineState>("stopped");
  const [phase, setPhase] = createSignal<BootPhase>("idle");
  const [bootMessage, setBootMessage] = createSignal("Initializing Tidemark runtime…");
  const [bootElapsedMs, setBootElapsedMs] = createSignal<number | null>(null);
  const [bootSource, setBootSource] = createSignal<"prepared" | "cloud" | null>(null);
  const [errorMessage, setErrorMessage] = createSignal<string | null>(null);
  const [identity, setIdentity] = createSignal<GuestIdentity | null>(null);
  const [stats, setStats] = createSignal<GuestStats | null>(null);
  const [cpuHistory, setCpuHistory] = createStore<number[]>([]);
  const [relay, setRelay] = createSignal<RelayLink | null>(null);
  const [logs, setLogs] = createStore<string[]>([]);
  const [daemonAvailable, setDaemonAvailable] = createSignal(false);
  const [services, setServices] = createSignal<ServiceStatus>(EMPTY_SERVICES);
  const [bootGeneration, setBootGeneration] = createSignal(0);

  let currentVm: Machine | null = null;
  let currentAgent: GuestAgentClient | null = null;
  let cleanupEditorHost: (() => void) | null = null;
  let statsTimer: number | undefined;
  let activeBootSeq = 0;

  // Primary hvc0 console fan-out + replay ring buffer
  const consoleListeners = new Set<(chunk: Uint8Array) => void>();
  const consoleInputListeners = new Set<(text: string) => void>();
  let consoleReplay: Uint8Array[] = [];
  let consoleReplayBytes = 0;
  let lastConsoleCols = 90;
  let lastConsoleRows = 26;
  const portalUrls = new Map<number, string>();

  const pushLog = (line: string) => {
    setLogs((draft) => {
      draft.push(line);
      if (draft.length > MAX_LOG_LINES) draft.splice(0, draft.length - MAX_LOG_LINES);
    });
  };

  const pushConsole = (chunk: Uint8Array) => {
    const copy = chunk.slice();
    consoleReplay.push(copy);
    consoleReplayBytes += copy.length;
    while (consoleReplayBytes > MAX_CONSOLE_REPLAY && consoleReplay.length > 1) {
      consoleReplayBytes -= consoleReplay.shift()!.length;
    }
    for (const fn of consoleListeners) fn(copy);
  };

  const tearDownCurrent = () => {
    if (statsTimer !== undefined) {
      clearInterval(statsTimer);
      statsTimer = undefined;
    }
    cleanupEditorHost?.();
    cleanupEditorHost = null;
    portalUrls.clear();
    consoleInputListeners.clear();
    consoleReplay = [];
    consoleReplayBytes = 0;
    currentAgent = null;
    if (currentVm) {
      try {
        currentVm.dispose();
      } catch {
        // ignore dispose errors
      }
      currentVm = null;
    }
  };

  const resolvePreparedUrl = async (target: IsaArch): Promise<string | null> => {
    const params = new URLSearchParams(location.search);
    const custom = params.get("prepared");
    if (custom) return custom;

    const primary = `${PREPARED}${ARCHES[target].preparedDir}/`;
    if (await preparedExists(`${primary}machine.json`)) return primary;

    // Dev fallback for x86_64: reuse existing `prepared/demo/` if `web-x86_64` has not been built yet
    if (target === "x86_64") {
      const demo = `${PREPARED}demo/`;
      if (await preparedExists(`${demo}machine.json`)) return demo;
    }
    return null;
  };

  const boot = async (target: IsaArch) => {
    const seq = ++activeBootSeq;
    tearDownCurrent();
    setArch(target);
    localStorage.setItem("tidemark.arch", target);
    const url = new URL(location.href);
    url.searchParams.set("arch", target);
    history.replaceState(null, "", url.toString());

    setBootGeneration((g) => g + 1);
    setErrorMessage(null);
    setIdentity(null);
    setStats(null);
    setCpuHistory(() => []);
    setDaemonAvailable(false);
    setServices(EMPTY_SERVICES);
    setBootElapsedMs(null);
    setBootSource(null);
    setLogs(() => []);
    setPhase("fetching");
    setBootMessage(`Preparing ${ARCHES[target].label} (${ARCHES[target].kind}) snapshot…`);

    const started = performance.now();
    const relayUrl = new URLSearchParams(location.search).get("relay") ?? RELAY;

    try {
      const preparedUrl = await resolvePreparedUrl(target);
      if (seq !== activeBootSeq) return;

      let vm: Machine;
      if (preparedUrl) {
        setBootSource("prepared");
        setPhase("resuming");
        setBootMessage(`Loading ${ARCHES[target].label} memory snapshot…`);
        const options = await prepared(preparedUrl, {
          net: { relay: relayUrl },
          assets: ASSETS,
        });
        if (seq !== activeBootSeq) return;
        vm = await createMachine(options);
      } else {
        setBootSource("cloud");
        setPhase("booting");
        setBootMessage(`No prepared snapshot for ${ARCHES[target].label} yet — booting Debian 13 cloud image…`);
        vm = await createMachine({
          kind: ARCHES[target].kind,
          cpus: 4,
          memoryMib: 2048,
          disks: [
            {
              image: ARCHES[target].cloudImage,
              sizeGib: 16,
              at: opfs(`web/${target}/disk.qcow2`),
            },
          ],
          cloudInit: { user: "dev", password: "dev" },
          net: { relay: relayUrl },
          assets: ASSETS,
        });
      }

      if (seq !== activeBootSeq) {
        vm.dispose();
        return;
      }

      currentVm = vm;
      const agent = new GuestAgentClient(vm);
      currentAgent = agent;

      vm.on("state", (s) => {
        if (seq === activeBootSeq) setVmState(s);
      });
      vm.on("relay", (r) => {
        if (seq === activeBootSeq) setRelay(r);
      });
      vm.on("log", (line) => {
        if (seq === activeBootSeq) pushLog(line);
      });

      vm.attachTerminal({
        write(data) {
          if (seq !== activeBootSeq) return;
          pushConsole(typeof data === "string" ? new TextEncoder().encode(data) : data);
        },
        onData(listener) {
          consoleInputListeners.add(listener);
          return { dispose: () => consoleInputListeners.delete(listener) };
        },
        cols: lastConsoleCols,
        rows: lastConsoleRows,
      });

      cleanupEditorHost = offerEditorHost(vm, EDITOR_PORT, async () => {
        if (!currentAgent) throw new Error("Guest agent not connected yet");
        await currentAgent.startService("code-oss");
        const s = await currentAgent.stats().catch(() => null);
        if (s && seq === activeBootSeq) {
          setStats(s);
          setServices(s.services);
        }
      });

      setBootMessage(`Starting ${ARCHES[target].label} Linux kernel in WebAssembly…`);
      await vm.start();
      if (seq !== activeBootSeq) return;
      vm.resizeTerminal(lastConsoleCols, lastConsoleRows);

      // Wait for either tidemark-agentd or qemu-guest-agent to answer
      setBootMessage(`Connecting to ${ARCHES[target].label} Linux…`);
      let detected: GuestIdentity | null = null;
      for (let attempt = 0; attempt < 180; attempt++) {
        if (seq !== activeBootSeq) return;
        try {
          detected = await agent.detect();
          break;
        } catch {
          await new Promise((r) => setTimeout(r, 250));
        }
      }
      if (seq !== activeBootSeq) return;

      const elapsed = Math.round(performance.now() - started);
      setBootElapsedMs(elapsed);
      setPhase("ready");
      setBootMessage(`Running · up in ${(elapsed / 1000).toFixed(1)}s`);
      setDaemonAvailable(agent.daemonAvailable);
      if (detected) {
        setIdentity(detected);
        setServices(detected.services);
      }

      // Ensure guest hvc0 knows the current browser terminal geometry once awake
      vm.resizeTerminal(lastConsoleCols, lastConsoleRows);
      // Send a fresh newline on hvc0 so the resumed shell prints a clean prompt
      if (preparedUrl) {
        for (const l of consoleInputListeners) l("\r");
      }

      // Start periodic telemetry polling
      const pollStats = async () => {
        if (seq !== activeBootSeq || !currentAgent || vmState() !== "running") return;
        try {
          const s = await currentAgent.stats();
          if (seq !== activeBootSeq) return;
          setStats(s);
          setServices(s.services);
          setCpuHistory((draft) => {
            draft.push(s.cpuPercent);
            if (draft.length > MAX_CPU_HISTORY) draft.splice(0, draft.length - MAX_CPU_HISTORY);
          });
        } catch {
          // transient poll failure while busy
        }
      };
      void pollStats();
      statsTimer = window.setInterval(() => void pollStats(), 2500);
    } catch (err) {
      if (seq !== activeBootSeq) return;
      const msg = err instanceof Error ? err.message : String(err);
      setPhase("error");
      setErrorMessage(msg);
      setBootMessage(`Failed to start ${ARCHES[target].label}`);
      pushLog(`[error] ${msg}`);
    }
  };

  onSettled(() => {
    void boot(arch());
    return () => {
      activeBootSeq++;
      tearDownCurrent();
    };
  });

  const value: RuntimeContextValue = {
    arch,
    archInfo: () => ARCHES[arch()],
    vmState,
    phase,
    bootMessage,
    bootElapsedMs,
    bootSource,
    errorMessage,
    identity,
    stats,
    cpuHistory,
    relay,
    logs,
    daemonAvailable,
    services,
    bootGeneration,

    switchArch: (next) => boot(next),
    restartMachine: () => boot(arch()),
    pauseMachine() {
      currentVm?.pause();
    },
    resumeMachine() {
      currentVm?.resume();
    },

    attachConsole(onOutput) {
      for (const chunk of consoleReplay) onOutput(chunk);
      consoleListeners.add(onOutput);
      return {
        send(text: string) {
          for (const l of consoleInputListeners) l(text);
        },
        detach() {
          consoleListeners.delete(onOutput);
        },
      };
    },

    resizeConsole(cols: number, rows: number) {
      if (cols <= 0 || rows <= 0) return;
      lastConsoleCols = cols;
      lastConsoleRows = rows;
      try {
        currentVm?.resizeTerminal(cols, rows);
      } catch {
        // ignore resize before start
      }
    },

    async openPty(opts) {
      if (!currentAgent) throw new Error("Linux machine is still starting");
      return currentAgent.openPty(opts);
    },

    agent: () => currentAgent,

    async exec(path, args = []) {
      if (!currentVm) throw new Error("Linux machine is not running");
      const r = await currentVm.exec(path, args);
      return {
        code: r.code,
        stdout: decoder.decode(r.stdout),
        stderr: decoder.decode(r.stderr),
      };
    },

    openPort(port: number) {
      if (!currentVm) throw new Error("Linux machine is not running");
      let url = portalUrls.get(port);
      if (!url) {
        url = openPortal(currentVm, port, { site: portalSite }).url;
        portalUrls.set(port, url);
      }
      return url;
    },

    async fetchPage(tabId, target, opts) {
      if (!currentVm) throw new Error("Linux machine is not running");
      return fetchGuestPage(currentVm, tabId, target, opts);
    },

    async startService(service) {
      if (!currentAgent) throw new Error("Linux machine is still starting");
      await currentAgent.startService(service);
      const s = await currentAgent.stats().catch(() => null);
      if (s) {
        setStats(s);
        setServices(s.services);
      }
    },
  };

  return <RuntimeContext value={value}>{props.children}</RuntimeContext>;
};

export function useRuntime(): RuntimeContextValue {
  const ctx = useContext(RuntimeContext);
  if (!ctx) throw new Error("useRuntime must be used inside RuntimeProvider");
  return ctx;
}
