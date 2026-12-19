// Authentic macOS application catalog & Spotlight Linux recipes.

export type AppId = "files" | "terminal" | "editor" | "ports" | "monitor" | "about";

export interface AppDefinition {
  id: AppId;
  title: string;
  subtitle: string;
  singleton?: boolean;
  defaultSize: { width: number; height: number };
  minSize: { width: number; height: number };
  pinned: boolean;
}

export interface LinuxRecipe {
  id: string;
  title: string;
  subtitle: string;
  category: "Servers & Containers" | "Runtimes & Tools" | "System";
  command: string;
}

export const APPS: Record<AppId, AppDefinition> = {
  files: {
    id: "files",
    title: "Files",
    subtitle: "Browse, edit, upload & download Linux files",
    singleton: true,
    defaultSize: { width: 880, height: 560 },
    minSize: { width: 560, height: 380 },
    pinned: true,
  },
  terminal: {
    id: "terminal",
    title: "Terminal",
    subtitle: "Interactive Debian Linux shell (multi-PTY)",
    singleton: false,
    defaultSize: { width: 760, height: 480 },
    minSize: { width: 420, height: 260 },
    pinned: true,
  },
  editor: {
    id: "editor",
    title: "Code OSS",
    subtitle: "Visual Studio Code workbench on Linux",
    singleton: true,
    defaultSize: { width: 1080, height: 680 },
    minSize: { width: 640, height: 420 },
    pinned: true,
  },
  ports: {
    id: "ports",
    title: "Browser",
    subtitle: "Built-in browser for Linux ports & portals",
    singleton: true,
    defaultSize: { width: 920, height: 600 },
    minSize: { width: 520, height: 380 },
    pinned: true,
  },
  monitor: {
    id: "monitor",
    title: "System Monitor",
    subtitle: "Live CPU, memory, processes & VM power",
    singleton: true,
    defaultSize: { width: 800, height: 540 },
    minSize: { width: 520, height: 380 },
    pinned: true,
  },
  about: {
    id: "about",
    title: "Settings",
    subtitle: "Architecture (ISA), Appearance, SDK & About",
    singleton: true,
    defaultSize: { width: 780, height: 560 },
    minSize: { width: 540, height: 400 },
    pinned: true,
  },
};

export const DOCK_APPS: AppDefinition[] = [
  APPS.files,
  APPS.terminal,
  APPS.editor,
  APPS.ports,
  APPS.monitor,
  APPS.about,
];

export const LINUX_RECIPES: LinuxRecipe[] = [
  {
    id: "docker-nginx",
    title: "Docker · nginx",
    subtitle: "Start nginx:alpine container on port 8080",
    category: "Servers & Containers",
    command:
      "docker rm -f web >/dev/null 2>&1 || true; docker run -d --rm --name web -p 8080:80 nginx:alpine && docker ps && echo '\nOpen localhost:8080 in Browser from the Dock.' && exec bash -l",
  },
  {
    id: "python-http",
    title: "Python HTTP Server",
    subtitle: "Serve /home/dev/tutorial on port 8081",
    category: "Servers & Containers",
    command:
      "cd /home/dev/tutorial 2>/dev/null || cd ~; echo 'Serving on :8081 — open localhost:8081 in Browser from the Dock'; python3 -m http.server 8081",
  },
  {
    id: "htop",
    title: "htop",
    subtitle: "Interactive Linux process viewer",
    category: "System",
    command: "htop; exec bash -l",
  },
  {
    id: "uname-info",
    title: "System & Architecture Info",
    subtitle: "Inspect kernel, ISA & CPU features",
    category: "System",
    command: "uname -a && echo '' && (lscpu 2>/dev/null | head -n 16 || cat /proc/cpuinfo | head -n 20); exec bash -l",
  },
  {
    id: "python-repl",
    title: "Python 3",
    subtitle: "Interactive Python 3 REPL",
    category: "Runtimes & Tools",
    command: "python3; exec bash -l",
  },
  {
    id: "node-repl",
    title: "Node.js",
    subtitle: "Interactive Node.js REPL",
    category: "Runtimes & Tools",
    command: "node; exec bash -l",
  },
  {
    id: "tmux",
    title: "tmux",
    subtitle: "Terminal multiplexer session",
    category: "Runtimes & Tools",
    command: "tmux new -A -s main; exec bash -l",
  },
  {
    id: "tutorial-shell",
    title: "4-Language Tutorial",
    subtitle: "Explore Go / Rust / Node / Python servers",
    category: "Runtimes & Tools",
    command: "cd /home/dev/tutorial 2>/dev/null || cd ~; ls -la; exec bash -l",
  },
];
