// Client for `tidemark-agentd` (port 7681 inside the Linux guest), with graceful fallback to
// `qemu-guest-agent` (`vm.exec` / `vm.readFile` / `vm.writeFile`) when running against an image
// without `tidemark-agentd` (such as `prepared/demo` or a stock Debian cloud image).

import { type GuestWebSocket, type Machine, connectWebSocket } from "@tidemarksh/sdk";

export const AGENT_PORT = 7681;

export interface ServiceStatus {
  codeOssInstalled: boolean;
  codeOssActive: boolean;
  dockerInstalled: boolean;
  dockerActive: boolean;
  dockerSocketActive: boolean;
}

export interface GuestIdentity {
  arch: string;
  kernel: string;
  hostname: string;
  os: string;
  user: string;
  home: string;
  cpus: number;
  services: ServiceStatus;
}

export interface GuestProcess {
  pid: number;
  name: string;
  user: string;
  state: string;
  rssKb: number;
  cmdline: string;
}

export interface GuestListeningPort {
  port: number;
  address: string;
  pid: number | null;
  process: string;
  internal: boolean;
}

export interface GuestStats {
  cpuPercent: number;
  cpus: number;
  memory: {
    totalKb: number;
    availableKb: number;
    usedKb: number;
    cachedKb: number;
  };
  uptimeSec: number;
  load: [number, number, number];
  processes: GuestProcess[];
  ports: GuestListeningPort[];
  services: ServiceStatus;
  ts: number;
}

export interface FsEntry {
  name: string;
  path: string;
  type: "dir" | "file" | "symlink" | "other";
  size: number;
  mtime: number;
  mode: string;
}

export interface PtyConnection {
  send(data: string | Uint8Array): void;
  resize(cols: number, rows: number): void;
  onData(listener: (bytes: Uint8Array) => void): () => void;
  onClose(listener: () => void): () => void;
  close(): void;
}

const decoder = new TextDecoder();
const encoder = new TextEncoder();

export class GuestAgentClient {
  private hasDaemon = false;
  private prevCpuFallback: [number, number] | null = null;

  constructor(private readonly vm: Machine) {}

  get daemonAvailable(): boolean {
    return this.hasDaemon;
  }

  /** Probe `tidemark-agentd` on :7681 first; if guest is still waking, fast-poll before falling back to exec. */
  async detect(preferDaemon = false): Promise<GuestIdentity> {
    const pingDaemon = async (timeoutMs: number): Promise<GuestIdentity | null> => {
      try {
        const r = await this.vm.port(AGENT_PORT).fetch("/api/ping", { signal: AbortSignal.timeout(timeoutMs) });
        if (r.ok) {
          const data = (await r.json()) as GuestIdentity & { ok: boolean };
          if (data.ok) {
            this.hasDaemon = true;
            return data;
          }
        }
      } catch {
        // not reachable yet
      }
      return null;
    };

    if (preferDaemon) {
      // On prepared snapshots tidemark-agentd is already listening in RAM and answers in <10 ms
      // as soon as memory restore completes — fast-polling avoids a 1.5s timeout + multi-second systemctl exec!
      const deadline = performance.now() + 4000;
      while (performance.now() < deadline) {
        const fast = await pingDaemon(350);
        if (fast) return fast;
        await new Promise((r) => setTimeout(r, 100));
      }
    } else {
      const direct = await pingDaemon(800);
      if (direct) return direct;
    }

    // Guest may still be resuming or running a stock image without tidemark-agentd
    const fallback = await this.detectViaExec();
    const afterWake = await pingDaemon(1500);
    if (afterWake) return afterWake;

    this.hasDaemon = false;
    return fallback;
  }

  private async detectViaExec(): Promise<GuestIdentity> {
    const script = [
      "arch=$(uname -m)",
      "kernel=$(uname -r)",
      "host=$(hostname)",
      "os=$(grep '^PRETTY_NAME=' /etc/os-release 2>/dev/null | cut -d= -f2- | tr -d '\"' || echo Linux)",
      "cpus=$(nproc 2>/dev/null || echo 1)",
      "code_inst=$([ -x /opt/code-oss/bin/code-server-oss ] && echo 1 || echo 0)",
      "code_act=$(systemctl is-active --quiet code-oss.service 2>/dev/null && echo 1 || echo 0)",
      "dock_inst=$(command -v docker >/dev/null 2>&1 && echo 1 || echo 0)",
      "dock_act=$(systemctl is-active --quiet docker.service 2>/dev/null && echo 1 || echo 0)",
      "dock_sock=$(systemctl is-active --quiet docker.socket 2>/dev/null && echo 1 || echo 0)",
      'printf "%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n" "$arch" "$kernel" "$host" "$os" "$cpus" "$code_inst" "$code_act" "$dock_inst" "$dock_act" "$dock_sock"',
    ].join("; ");
    const r = await this.vm.exec("/bin/sh", ["-c", script]);
    const lines = decoder.decode(r.stdout).trim().split("\n");
    return {
      arch: lines[0] || "unknown",
      kernel: lines[1] || "unknown",
      hostname: lines[2] || "tidemark",
      os: lines[3] || "Debian GNU/Linux",
      user: "dev",
      home: "/home/dev",
      cpus: Number(lines[4]) || 1,
      services: {
        codeOssInstalled: lines[5] === "1",
        codeOssActive: lines[6] === "1",
        dockerInstalled: lines[7] === "1",
        dockerActive: lines[8] === "1",
        dockerSocketActive: lines[9] === "1",
      },
    };
  }

  async openPty(opts: { cols: number; rows: number; cwd?: string; cmd?: string }): Promise<PtyConnection> {
    if (!this.hasDaemon) {
      throw new Error("Multi-PTY requires tidemark-agentd inside the guest image");
    }
    const q = new URLSearchParams({
      cols: String(opts.cols),
      rows: String(opts.rows),
      cwd: opts.cwd ?? "/home/dev",
    });
    if (opts.cmd) q.set("cmd", opts.cmd);
    const conn = await this.vm.port(AGENT_PORT).connect();
    const ws: GuestWebSocket = await connectWebSocket(conn, `/ws/pty?${q.toString()}`, `127.0.0.1:${AGENT_PORT}`);
    return {
      send(data) {
        ws.send(typeof data === "string" ? encoder.encode(data) : data);
      },
      resize(cols, rows) {
        ws.send(JSON.stringify({ type: "resize", cols, rows }));
      },
      onData(listener) {
        return ws.onMessage((bytes) => listener(bytes));
      },
      onClose(listener) {
        return ws.onClose(() => listener());
      },
      close() {
        ws.close(1000);
      },
    };
  }

  async stats(): Promise<GuestStats> {
    if (this.hasDaemon) {
      const r = await this.vm.port(AGENT_PORT).fetch("/api/stats", { signal: AbortSignal.timeout(4000) });
      if (!r.ok) throw new Error(`stats HTTP ${r.status}`);
      const s = (await r.json()) as GuestStats;
      if (!s.services.codeOssActive && s.ports.some((p) => p.port === 8000)) {
        s.services.codeOssActive = true;
      }
      if (!s.services.dockerActive && s.processes.some((p) => p.name === "dockerd")) {
        s.services.dockerActive = true;
      }
      return s;
    }
    return this.statsViaExec();
  }

  private async statsViaExec(): Promise<GuestStats> {
    const py = `
import json, os, socket, subprocess, shutil, time
with open('/proc/stat') as f: p = [int(x) for x in f.readline().split()[1:9]]
mem = {}
with open('/proc/meminfo') as f:
    for l in f:
        k = l.split()
        if len(k) >= 2: mem[k[0].rstrip(':')] = int(k[1])
with open('/proc/uptime') as f: up = float(f.read().split()[0])
with open('/proc/loadavg') as f: ld = [float(x) for x in f.read().split()[:3]]
ports = {}
for path, v6 in [('/proc/net/tcp', False), ('/proc/net/tcp6', True)]:
    try:
        with open(path) as f:
            next(f, None)
            for l in f:
                c = l.split()
                if len(c) >= 10 and c[3] == '0A':
                    a, pt = c[1].split(':')
                    port = int(pt, 16)
                    addr = '::' if v6 else socket.inet_ntop(socket.AF_INET, bytes.fromhex(a)[::-1])
                    ports[port] = {'port': port, 'address': addr, 'pid': None, 'process': 'tcp', 'internal': port in (7681, 53)}
    except OSError: pass
procs = []
for e in os.scandir('/proc'):
    if not e.name.isdigit(): continue
    try:
        name = open(f'{e.path}/comm').read().strip()
        rss = 0; st = '?'
        for l in open(f'{e.path}/status'):
            if l.startswith('VmRSS:'): rss = int(l.split()[1])
            elif l.startswith('State:'): st = l.split()[1]
        procs.append({'pid': int(e.name), 'name': name, 'user': '', 'state': st, 'rssKb': rss, 'cmdline': name})
    except OSError: pass
procs.sort(key=lambda x: -x['rssKb'])
act = lambda u: subprocess.run(['systemctl','is-active','--quiet',u]).returncode == 0
tot = mem.get('MemTotal', 0); av = mem.get('MemAvailable', mem.get('MemFree', 0))
print(json.dumps({
    'cpuRaw': [p[3]+p[4], sum(p)],
    'cpus': os.cpu_count() or 1,
    'memory': {'totalKb': tot, 'availableKb': av, 'usedKb': max(0, tot-av), 'cachedKb': mem.get('Cached', 0)},
    'uptimeSec': round(up, 1), 'load': ld, 'processes': procs[:35],
    'ports': sorted(ports.values(), key=lambda x: x['port']),
    'services': {
        'codeOssInstalled': os.path.exists('/opt/code-oss/bin/code-server-oss'),
        'codeOssActive': act('code-oss.service'),
        'dockerInstalled': shutil.which('docker') is not None,
        'dockerActive': act('docker.service'),
        'dockerSocketActive': act('docker.socket'),
    },
    'ts': int(time.time()*1000)
}))
`;
    const r = await this.vm.exec("/usr/bin/python3", ["-c", py]);
    if (r.code !== 0) throw new Error(decoder.decode(r.stderr) || "stats failed");
    const raw = JSON.parse(decoder.decode(r.stdout)) as Omit<GuestStats, "cpuPercent"> & { cpuRaw: [number, number] };
    let cpuPercent = 0;
    if (this.prevCpuFallback) {
      const [pi, pt] = this.prevCpuFallback;
      const [ci, ct] = raw.cpuRaw;
      const dt = ct - pt;
      const di = ci - pi;
      if (dt > 0) cpuPercent = Math.round(Math.max(0, Math.min(100, (1 - di / dt) * 100)) * 10) / 10;
    }
    this.prevCpuFallback = raw.cpuRaw;
    return {
      cpuPercent,
      cpus: raw.cpus,
      memory: raw.memory,
      uptimeSec: raw.uptimeSec,
      load: raw.load,
      processes: raw.processes,
      ports: raw.ports,
      services: raw.services,
      ts: raw.ts,
    };
  }

  async listDir(path: string): Promise<{ path: string; entries: FsEntry[] }> {
    if (this.hasDaemon) {
      const r = await this.vm
        .port(AGENT_PORT)
        .fetch(`/api/fs/list?path=${encodeURIComponent(path)}`, { signal: AbortSignal.timeout(5000) });
      if (!r.ok) throw new Error((await r.json().catch(() => ({ error: `HTTP ${r.status}` }))).error);
      return (await r.json()) as { path: string; entries: FsEntry[] };
    }
    const py = `
import json, os, stat, sys
t = os.path.abspath(sys.argv[1])
out = []
for e in os.scandir(t):
    try:
        st = e.stat(follow_symlinks=False)
        k = 'dir' if stat.S_ISDIR(st.st_mode) else ('dir' if stat.S_ISLNK(st.st_mode) and os.path.isdir(e.path) else ('symlink' if stat.S_ISLNK(st.st_mode) else ('file' if stat.S_ISREG(st.st_mode) else 'other')))
        out.append({'name': e.name, 'path': e.path, 'type': k, 'size': st.st_size, 'mtime': int(st.st_mtime*1000), 'mode': stat.filemode(st.st_mode)})
    except OSError: pass
out.sort(key=lambda x: (0 if x['type']=='dir' else 1, x['name'].lower()))
print(json.dumps({'path': t, 'entries': out}))
`;
    const r = await this.vm.exec("/usr/bin/python3", ["-c", py, path]);
    if (r.code !== 0) throw new Error(decoder.decode(r.stderr) || "listDir failed");
    return JSON.parse(decoder.decode(r.stdout)) as { path: string; entries: FsEntry[] };
  }

  async readFile(path: string): Promise<Uint8Array> {
    if (this.hasDaemon) {
      const r = await this.vm
        .port(AGENT_PORT)
        .fetch(`/api/fs/read?path=${encodeURIComponent(path)}`, { signal: AbortSignal.timeout(10000) });
      if (!r.ok) throw new Error(`Cannot read ${path} (HTTP ${r.status})`);
      return new Uint8Array(await r.arrayBuffer());
    }
    return this.vm.readFile(path);
  }

  async writeFile(path: string, data: Uint8Array | string): Promise<void> {
    if (this.hasDaemon) {
      const body = typeof data === "string" ? encoder.encode(data) : new Uint8Array(data);
      const r = await this.vm.port(AGENT_PORT).fetch(`/api/fs/write?path=${encodeURIComponent(path)}`, {
        method: "POST",
        body,
        signal: AbortSignal.timeout(15000),
      });
      if (!r.ok) throw new Error(`Cannot write ${path} (HTTP ${r.status})`);
      return;
    }
    await this.vm.writeFile(path, data);
  }

  async mkdir(path: string): Promise<void> {
    if (this.hasDaemon) {
      const r = await this.vm.port(AGENT_PORT).fetch("/api/fs/mkdir", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ path }),
      });
      if (!r.ok) throw new Error(`mkdir failed (${r.status})`);
      return;
    }
    const r = await this.vm.exec("/bin/mkdir", ["-p", path]);
    if (r.code !== 0) throw new Error(decoder.decode(r.stderr));
  }

  async deletePath(path: string): Promise<void> {
    if (this.hasDaemon) {
      const r = await this.vm.port(AGENT_PORT).fetch("/api/fs/delete", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ path }),
      });
      if (!r.ok) throw new Error(`delete failed (${r.status})`);
      return;
    }
    const r = await this.vm.exec("/bin/rm", ["-rf", path]);
    if (r.code !== 0) throw new Error(decoder.decode(r.stderr));
  }

  async startService(service: "code-oss" | "docker"): Promise<void> {
    const unit = service === "code-oss" ? "code-oss.service" : "docker.service";
    if (this.hasDaemon) {
      try {
        const r = await this.vm.port(AGENT_PORT).fetch("/api/services/start", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ service }),
          signal: AbortSignal.timeout(30000),
        });
        if (r.ok) return;
      } catch {
        // fall through to qemu-guest-agent exec
      }
    }
    const r = await this.vm.exec("/bin/systemctl", ["start", unit]);
    if (r.code !== 0) throw new Error(decoder.decode(r.stderr) || `failed to start ${unit}`);
  }
}
