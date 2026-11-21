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
import {
  type HostInfo,
  type ImageSummary,
  type NetworkSummary,
  type MachineState,
  type VmCommandName,
  type VmStore,
  type VmSummary,
  VmStatusChannel,
  hostInfo,
  runningVmIds,
} from "@tidemarksh/runtime";

export interface Task {
  id: number;
  title: string;
  /** Fraction done from 0 to 1, or undefined when it cannot be told. */
  progress: number | undefined;
  state: "running" | "done" | "failed";
  detail: string;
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
  tasks: Task[];
  runTask<T>(title: string, work: (progress: Progress) => Promise<T>): Promise<T>;
  sendCommand(id: string, command: VmCommandName): void;
}

export const AppContext = createContext<AppState>();

let nextTaskId = 1;
/** How many finished tasks the task bar keeps. */
const KEPT_TASKS = 8;

export const AppProvider: ParentComponent<{ store: VmStore }> = (props) => {
  // Lazy: the machine tab never reads the lists, so it never loads them.
  const vms = createMemo(() => props.store.listVms(), { lazy: true });
  const images = createMemo(() => props.store.listImages(), { lazy: true });
  const networks = createMemo(() => props.store.listNetworks(), { lazy: true });
  const [running, setRunning] = createStore<Record<string, MachineState>>({});
  const [tasks, setTasks] = createStore<Task[]>([]);
  const channel = new VmStatusChannel();

  const reload = () => {
    void refresh(vms);
    void refresh(images);
    void refresh(networks);
  };

  onSettled(() => {
    const stop = channel.subscribe((status) => {
      setRunning((draft) => {
        if (status.state === "stopped") delete draft[status.id];
        else draft[status.id] = status.state;
      });
      // A start or a stop changes what the list shows (the last start time).
      if (status.state === "running" || status.state === "stopped") void refresh(vms);
    });
    void runningVmIds().then((ids) =>
      setRunning((draft) => {
        for (const id of ids) draft[id] ??= "running";
      }),
    );
    return () => {
      stop();
      channel.close();
    };
  });

  const runTask = async <T,>(title: string, work: (progress: Progress) => Promise<T>): Promise<T> => {
    const id = nextTaskId++;
    setTasks((draft) => {
      draft.unshift({ id, title, progress: undefined, state: "running", detail: "" });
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
      update({ state: "done", progress: 1 });
      return result;
    } catch (error) {
      update({ state: "failed", detail: error instanceof Error ? error.message : String(error) });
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
    tasks,
    runTask,
    sendCommand: (id, command) => channel.sendCommand({ id, command }),
  };

  return <AppContext value={state}>{props.children}</AppContext>;
};
