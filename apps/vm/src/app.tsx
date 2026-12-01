// State shared by the pages of the management tab: the store, the lists read from it, which machines run in other
// tabs, and the tasks (imports, creations) in progress.

import {
  type Accessor,
  type ParentComponent,
  createContext,
  createMemo,
  createStore,
  onSettled,
  refresh,
} from "solid-js";
import { type MachineState, type RelayLink } from "@tidemarksh/sdk";
import { type HostInfo, hostInfo } from "./store/host.ts";
import { type ImageSummary, type NetworkSummary, type VmStore, type VmSummary } from "./store/store.ts";
import { type VmCommandName, VmStatusChannel } from "./store/tabs.ts";

import { type Theme, createTheme } from "./theme.ts";

export interface Task {
  id: number;
  title: string;
  /** Fraction done from 0 to 1, or undefined when it cannot be told. */
  progress: number | undefined;
  state: "running" | "done" | "failed";
  detail: string;
  startedAt: string;
  finishedAt: string | null;
}

/** What the running machines were given, added up, at one moment. */
export interface AllocationSample {
  /** Milliseconds since the epoch. */
  t: number;
  machines: number;
  cpus: number;
  memoryMib: number;
}

/** Reports a task's progress: a fraction from 0 to 1 (or undefined), and an optional line of detail. */
export type Progress = (fraction: number | undefined, detail?: string) => void;

export interface AppState {
  store: VmStore;
  host: HostInfo;
  vms: Accessor<VmSummary[]>;
  images: Accessor<ImageSummary[]>;
  networks: Accessor<NetworkSummary[]>;
  /** Read the lists again after a change to the store. */
  reload(): void;
  /** States of the machines running in other tabs, by machine id. A machine not listed is stopped. */
  running: Record<string, MachineState>;
  /** What each running machine was given, by machine id, as its tab announced it. */
  resources: Record<string, { cpus: number; memoryMib: number }>;
  /** The latest preview of each running machine's screen, by machine id: an object URL of a picture, or text. */
  previews: Record<string, { url?: string; text?: string }>;
  /** Each running machine's connection to the relay, as its tab announced it (absent: none). */
  relayLinks: Record<string, RelayLink>;
  /** The totals over time, from when this tab opened: a sample at each start and stop. */
  allocation: AllocationSample[];
  tasks: Task[];
  /** Light or dark, and switching to the other (the choice is saved in this browser). */
  theme: () => Theme;
  toggleTheme(): void;
  runTask<T>(title: string, work: (progress: Progress) => Promise<T>): Promise<T>;
  sendCommand(id: string, command: VmCommandName): void;
  /** A machine's state: as its tab says, or suspended (its state saved) or stopped when no tab runs it. */
  stateOf(vm: VmSummary | undefined): MachineState;
}

export const AppContext = createContext<AppState>();

let nextTaskId = 1;
/** How many tasks the task history keeps, newest first. It lives in this tab: closing the tab clears it. */
const KEPT_TASKS = 100;
/** How long the allocation history reaches back. */
export const ALLOCATION_SPAN_MS = 30 * 60_000;

export const AppProvider: ParentComponent<{ store: VmStore }> = (props) => {
  // Lazy: the machine tab never reads the lists, so it never loads them.
  const vms = createMemo(() => props.store.listVms(), { lazy: true });
  const images = createMemo(() => props.store.listImages(), { lazy: true });
  const networks = createMemo(() => props.store.listNetworks(), { lazy: true });
  const [running, setRunning] = createStore<Record<string, MachineState>>({});
  const [resources, setResources] = createStore<Record<string, { cpus: number; memoryMib: number }>>({});
  const [allocation, setAllocation] = createStore<AllocationSample[]>([]);
  const [previews, setPreviews] = createStore<Record<string, { url?: string; text?: string }>>({});
  const [relayLinks, setRelayLinks] = createStore<Record<string, RelayLink>>({});
  const dropPreview = (id: string) =>
    setPreviews((draft) => {
      if (draft[id]?.url) URL.revokeObjectURL(draft[id].url);
      delete draft[id];
    });
  const sample = (totals: Omit<AllocationSample, "t">) =>
    setAllocation((draft) => {
      const now = Date.now();
      const last = draft.at(-1);
      if (
        last &&
        last.machines === totals.machines &&
        last.cpus === totals.cpus &&
        last.memoryMib === totals.memoryMib
      ) {
        return;
      }
      draft.push({ t: now, ...totals });
      while (draft.length > 1 && draft[1].t < now - ALLOCATION_SPAN_MS) draft.shift();
    });
  const [tasks, setTasks] = createStore<Task[]>([]);
  const theme = createTheme();
  const channel = new VmStatusChannel();

  const reload = () => {
    void refresh(vms);
    void refresh(images);
    void refresh(networks);
  };

  onSettled(() => {
    const totals = (given: Record<string, { cpus: number; memoryMib: number }>) => {
      const all = Object.values(given);
      return {
        machines: all.length,
        cpus: all.reduce((sum, machine) => sum + machine.cpus, 0),
        memoryMib: all.reduce((sum, machine) => sum + machine.memoryMib, 0),
      };
    };
    sample({ machines: 0, cpus: 0, memoryMib: 0 });
    const stop = channel.subscribe((status) => {
      const stopped = status.state === "stopped";
      setRunning((draft) => {
        if (stopped) delete draft[status.id];
        else draft[status.id] = status.state;
      });
      setRelayLinks((draft) => {
        if (stopped || status.relay == null) delete draft[status.id];
        else draft[status.id] = status.relay;
      });
      const next = { ...resources };
      if (stopped) delete next[status.id];
      else next[status.id] = { cpus: status.cpus, memoryMib: status.memoryMib };
      setResources((draft) => {
        const entry = draft[status.id];
        if (stopped) delete draft[status.id];
        else if (entry === undefined) draft[status.id] = { cpus: status.cpus, memoryMib: status.memoryMib };
        else {
          entry.cpus = status.cpus;
          entry.memoryMib = status.memoryMib;
        }
      });
      sample(totals(next));
      if (stopped) dropPreview(status.id);
      // A start or a stop changes what the list shows (the last start time).
      if (status.state === "running" || status.state === "stopped" || status.state === "suspended") void refresh(vms);
    });
    const stopPreviews = channel.onPreview((preview) =>
      setPreviews((draft) => {
        const url = preview.image === undefined ? undefined : URL.createObjectURL(preview.image);
        const entry = draft[preview.id];
        if (entry === undefined) {
          draft[preview.id] = { url, text: preview.text };
          return;
        }
        if (entry.url) URL.revokeObjectURL(entry.url);
        entry.url = url;
        entry.text = preview.text;
      }),
    );
    // Machines already running in other tabs announce what they were given, and send their screens.
    channel.query();
    return () => {
      stop();
      stopPreviews();
      for (const id of Object.keys(previews)) dropPreview(id);
      channel.close();
    };
  });

  const runTask = async <T,>(title: string, work: (progress: Progress) => Promise<T>): Promise<T> => {
    const id = nextTaskId++;
    setTasks((draft) => {
      draft.unshift({
        id,
        title,
        progress: undefined,
        state: "running",
        detail: "",
        startedAt: new Date().toISOString(),
        finishedAt: null,
      });
      draft.splice(KEPT_TASKS);
    });
    const update = (change: Partial<Task>) =>
      setTasks((draft) => {
        const task = draft.find((candidate) => candidate.id === id);
        if (task) Object.assign(task, change);
      });
    try {
      const result = await work((progress, detail) =>
        update({ progress, ...(detail === undefined ? {} : { detail }) }),
      );
      update({ state: "done", progress: 1, finishedAt: new Date().toISOString() });
      return result;
    } catch (error) {
      update({
        state: "failed",
        detail: error instanceof Error ? error.message : String(error),
        finishedAt: new Date().toISOString(),
      });
      throw error;
    }
  };

  const state: AppState = {
    // A getter: props are read where they are used, not at the top of the component.
    get store() {
      return props.store;
    },
    host: hostInfo(),
    vms,
    images,
    networks,
    reload,
    running,
    resources,
    previews,
    relayLinks,
    allocation,
    tasks,
    theme: theme.theme,
    toggleTheme: theme.toggle,
    runTask,
    sendCommand: (id, command) => channel.sendCommand({ id, command }),
    stateOf: (vm) =>
      vm === undefined ? "stopped" : (running[vm.config.id] ?? (vm.record.suspendedAt ? "suspended" : "stopped")),
  };

  return <AppContext value={state}>{props.children}</AppContext>;
};
