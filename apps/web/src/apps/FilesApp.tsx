// Authentic macOS Sequoia Finder:
//  - Full-height translucent frosted Favorites sidebar extending behind Traffic Lights
//  - Single 52px Unified Toolbar with Back/Forward history stack, folder title, path bar, actions
//  - Crisp Finder list + split Quick Look / inline editor + authentic bottom Path & Status Bar

import {
  ChevronLeft,
  ChevronRight,
  Download,
  File as FileIcon,
  FilePlus,
  Folder,
  FolderCode,
  FolderPlus,
  HardDrive,
  Home,
  Loader2,
  RefreshCw,
  Save,
  Settings,
  Trash2,
  Upload,
} from "@lucide/solid";
import { For, Show, createMemo, createSignal, onSettled } from "solid-js";

import type { FsEntry } from "../runtime/agent.ts";
import { useRuntime } from "../runtime/machine.tsx";

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

function isProbablyBinary(bytes: Uint8Array): boolean {
  const sample = bytes.subarray(0, 1024);
  for (let i = 0; i < sample.length; i++) if (sample[i] === 0) return true;
  return false;
}

const FAVORITES = [
  { label: "dev", path: "/home/dev", icon: "home" },
  { label: "tutorial", path: "/home/dev/tutorial", icon: "code" },
  { label: "Linux Root", path: "/", icon: "disk" },
  { label: "etc", path: "/etc", icon: "settings" },
  { label: "tmp", path: "/tmp", icon: "folder" },
] as const;

export function FilesApp() {
  const rt = useRuntime();
  const [history, setHistory] = createSignal<string[]>(["/home/dev"]);
  const [histIdx, setHistIdx] = createSignal(0);
  const cwd = () => history()[histIdx()] ?? "/home/dev";

  const [entries, setEntries] = createSignal<FsEntry[]>([]);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [selectedPath, setSelectedPath] = createSignal<string | null>(null);
  const [fileText, setFileText] = createSignal("");
  const [binaryNotice, setBinaryNotice] = createSignal<string | null>(null);
  const [dirty, setDirty] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [toast, setToast] = createSignal<string | null>(null);
  let uploadInput: HTMLInputElement | undefined;

  const flash = (msg: string) => {
    setToast(msg);
    window.setTimeout(() => setToast((cur) => (cur === msg ? null : cur)), 2200);
  };

  const fetchDir = async (dir: string, pushHistory = false) => {
    const ag = rt.agent();
    if (!ag || rt.phase() !== "ready") return;
    setLoading(true);
    setError(null);
    try {
      const res = await ag.listDir(dir);
      if (pushHistory && res.path !== cwd()) {
        const sliced = history().slice(0, histIdx() + 1);
        sliced.push(res.path);
        setHistory(sliced);
        setHistIdx(sliced.length - 1);
      }
      setEntries(res.entries);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  };

  onSettled(() => {
    if (rt.phase() === "ready") void fetchDir(cwd(), false);
  });

  const canBack = () => histIdx() > 0;
  const canForward = () => histIdx() < history().length - 1;

  const goBack = () => {
    if (!canBack()) return;
    const next = histIdx() - 1;
    setHistIdx(next);
    void fetchDir(history()[next], false);
  };

  const goForward = () => {
    if (!canForward()) return;
    const next = histIdx() + 1;
    setHistIdx(next);
    void fetchDir(history()[next], false);
  };

  const openEntry = async (entry: FsEntry) => {
    if (entry.type === "dir") {
      await fetchDir(entry.path, true);
      return;
    }
    const ag = rt.agent();
    if (!ag) return;
    setSelectedPath(entry.path);
    setBinaryNotice(null);
    setDirty(false);
    try {
      const bytes = await ag.readFile(entry.path);
      if (isProbablyBinary(bytes)) {
        setBinaryNotice(`Binary file (${formatBytes(bytes.length)})`);
        setFileText("");
      } else {
        setFileText(new TextDecoder().decode(bytes));
      }
    } catch (e) {
      setBinaryNotice(e instanceof Error ? e.message : String(e));
      setFileText("");
    }
  };

  const saveFile = async () => {
    const path = selectedPath();
    const ag = rt.agent();
    if (!path || !ag || binaryNotice()) return;
    setSaving(true);
    try {
      await ag.writeFile(path, fileText());
      setDirty(false);
      flash("Saved");
      void fetchDir(cwd(), false);
    } catch (e) {
      flash(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const downloadFile = async (path: string) => {
    const ag = rt.agent();
    if (!ag) return;
    const bytes = await ag.readFile(path);
    const copy = new Uint8Array(bytes.length);
    copy.set(bytes);
    const url = URL.createObjectURL(new Blob([copy]));
    const a = document.createElement("a");
    a.href = url;
    a.download = path.split("/").pop() || "download";
    a.click();
    URL.revokeObjectURL(url);
  };

  const uploadFiles = async (files: FileList | null) => {
    const ag = rt.agent();
    if (!ag || !files || files.length === 0) return;
    for (const file of Array.from(files)) {
      const target = cwd() === "/" ? `/${file.name}` : `${cwd()}/${file.name}`;
      await ag.writeFile(target, new Uint8Array(await file.arrayBuffer()));
    }
    flash(`Uploaded ${files.length}`);
    void fetchDir(cwd(), false);
  };

  const createFolder = async () => {
    const name = window.prompt("New Folder Name:");
    if (!name?.trim()) return;
    const ag = rt.agent();
    if (!ag) return;
    await ag.mkdir(cwd() === "/" ? `/${name.trim()}` : `${cwd()}/${name.trim()}`);
    void fetchDir(cwd(), false);
  };

  const createNewFile = async () => {
    const name = window.prompt("New File Name:");
    if (!name?.trim()) return;
    const ag = rt.agent();
    if (!ag) return;
    const target = cwd() === "/" ? `/${name.trim()}` : `${cwd()}/${name.trim()}`;
    await ag.writeFile(target, "");
    await fetchDir(cwd(), false);
    setSelectedPath(target);
    setBinaryNotice(null);
    setFileText("");
    setDirty(false);
  };

  const removeEntry = async (entry: FsEntry, e: MouseEvent) => {
    e.stopPropagation();
    const ag = rt.agent();
    if (!ag || !window.confirm(`Delete "${entry.name}" permanently?`)) return;
    await ag.deletePath(entry.path);
    if (selectedPath() === entry.path) {
      setSelectedPath(null);
      setFileText("");
    }
    void fetchDir(cwd(), false);
  };

  const folderName = () => (cwd() === "/" ? "Linux Root" : cwd().split("/").pop() || "/");

  const breadcrumbs = createMemo(() => {
    const parts = cwd().split("/").filter(Boolean);
    const crumbs: { label: string; path: string }[] = [{ label: "Linux Root", path: "/" }];
    let acc = "";
    for (const part of parts) {
      acc += `/${part}`;
      crumbs.push({ label: part, path: acc });
    }
    return crumbs;
  });

  return (
    <div class="mac-finder">
      <aside class="mac-sidebar mac-drag-region">
        <div class="mac-sidebar-tl-space" />
        <div class="mac-sidebar-group">Favorites</div>
        <For each={FAVORITES} keyed={(f) => f.path}>
          {(fav) => (
            <button
              type="button"
              class={["mac-sidebar-item", { active: cwd() === fav().path }]}
              onClick={() => void fetchDir(fav().path, true)}
            >
              {fav().icon === "home" ? (
                <Home size={14} class="mac-blue" />
              ) : fav().icon === "code" ? (
                <FolderCode size={14} class="mac-blue" />
              ) : fav().icon === "disk" ? (
                <HardDrive size={14} class="mac-blue" />
              ) : fav().icon === "settings" ? (
                <Settings size={14} class="mac-blue" />
              ) : (
                <Folder size={14} class="mac-blue" />
              )}
              <span>{fav().label}</span>
            </button>
          )}
        </For>
      </aside>

      <div class="mac-finder-main">
        <div class="mac-unified-bar mac-drag-region">
          <div class="mac-nav-group">
            <button type="button" class="mac-tool-btn" disabled={!canBack()} onClick={goBack} title="Back">
              <ChevronLeft size={16} />
            </button>
            <button type="button" class="mac-tool-btn" disabled={!canForward()} onClick={goForward} title="Forward">
              <ChevronRight size={16} />
            </button>
          </div>
          <span class="mac-unified-title">{folderName()}</span>
          <span class="spacer" />
          <input
            type="text"
            class="mac-path-field"
            value={cwd()}
            onKeyDown={(e) => {
              if (e.key === "Enter") void fetchDir(e.currentTarget.value, true);
            }}
          />
          <button type="button" class="mac-tool-btn" onClick={() => void createNewFile()} title="New File">
            <FilePlus size={14} />
          </button>
          <button type="button" class="mac-tool-btn" onClick={() => void createFolder()} title="New Folder">
            <FolderPlus size={14} />
          </button>
          <button type="button" class="mac-tool-btn" onClick={() => uploadInput?.click()} title="Upload">
            <Upload size={14} />
          </button>
          <button type="button" class="mac-tool-btn" onClick={() => void fetchDir(cwd(), false)} title="Refresh">
            <RefreshCw size={14} class={loading() ? "spin" : ""} />
          </button>
          <input
            ref={(el) => (uploadInput = el)}
            type="file"
            multiple
            hidden
            onChange={(e) => {
              void uploadFiles(e.currentTarget.files);
              e.currentTarget.value = "";
            }}
          />
        </div>

        <Show
          when={rt.phase() === "ready"}
          fallback={
            <div class="mac-empty">
              <Loader2 size={20} class="spin muted" />
              <p>{rt.bootMessage()}</p>
            </div>
          }
        >
          <div class="mac-finder-split">
            <div class="mac-finder-list">
              <Show when={error()}>{(err) => <div class="mac-inline-err">{err()}</div>}</Show>
              <For each={entries()} keyed={(e) => e.path}>
                {(entry) => (
                  <div
                    class={["mac-file-row", { selected: selectedPath() === entry().path }]}
                    onClick={() => void openEntry(entry())}
                  >
                    <span class="mac-file-icon">
                      {entry().type === "dir" ? <Folder size={15} class="mac-folder-ico" /> : <FileIcon size={14} />}
                    </span>
                    <span class="mac-file-name">{entry().name}</span>
                    <span class="mac-file-size">{entry().type === "dir" ? "--" : formatBytes(entry().size)}</span>
                    <span class="mac-file-acts">
                      <Show when={entry().type === "file"}>
                        <button
                          type="button"
                          class="mac-mini-ico"
                          title="Download"
                          onClick={(e) => {
                            e.stopPropagation();
                            void downloadFile(entry().path);
                          }}
                        >
                          <Download size={12} />
                        </button>
                      </Show>
                      <button
                        type="button"
                        class="mac-mini-ico"
                        title="Delete"
                        onClick={(e) => void removeEntry(entry(), e)}
                      >
                        <Trash2 size={12} />
                      </button>
                    </span>
                  </div>
                )}
              </For>
            </div>

            <div class="mac-finder-preview">
              <Show
                when={selectedPath()}
                fallback={
                  <div class="mac-empty">
                    <FileIcon size={24} class="muted" />
                    <p>Select a file to view or edit</p>
                  </div>
                }
              >
                {(path) => (
                  <>
                    <div class="mac-preview-bar">
                      <span class="truncate mono-num">{path().split("/").pop()}</span>
                      <span class="spacer" />
                      <Show when={toast()}>{(t) => <span class="mac-toast">{t()}</span>}</Show>
                      <button type="button" class="mac-btn" onClick={() => void downloadFile(path())}>
                        <Download size={12} /> Export
                      </button>
                      <Show when={!binaryNotice()}>
                        <button
                          type="button"
                          class="mac-btn primary"
                          disabled={!dirty() || saving()}
                          onClick={() => void saveFile()}
                        >
                          <Save size={12} /> {saving() ? "Saving…" : dirty() ? "Save" : "Saved"}
                        </button>
                      </Show>
                    </div>
                    <Show
                      when={!binaryNotice()}
                      fallback={
                        <div class="mac-empty">
                          <p>{binaryNotice()}</p>
                        </div>
                      }
                    >
                      <textarea
                        class="mac-code-editor"
                        spellcheck={false}
                        value={fileText()}
                        onInput={(e) => {
                          setFileText(e.currentTarget.value);
                          setDirty(true);
                        }}
                        onKeyDown={(e) => {
                          if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
                            e.preventDefault();
                            void saveFile();
                          }
                        }}
                      />
                    </Show>
                  </>
                )}
              </Show>
            </div>
          </div>

          <footer class="mac-finder-statusbar">
            <div class="mac-pathbar">
              <For each={breadcrumbs()} keyed={(b) => b.path}>
                {(crumb, idx) => (
                  <>
                    <Show when={idx() > 0}>
                      <span class="muted">›</span>
                    </Show>
                    <button type="button" class="mac-pathbar-btn" onClick={() => void fetchDir(crumb().path, true)}>
                      {crumb().label}
                    </button>
                  </>
                )}
              </For>
            </div>
            <span class="muted">{entries().length} items</span>
          </footer>
        </Show>
      </div>
    </div>
  );
}
