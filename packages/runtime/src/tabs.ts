// Coordination between the tabs of this browser. Each running machine lives in its own tab ("machine tab"); the
// management tab only shows them.
//
// - A machine tab holds the Web Lock `tidemark-vm-<id>` while the machine runs, so no second tab runs it, and the
//   lock is released by the browser when the tab closes or crashes.
// - Machine tabs announce state changes on the BroadcastChannel `tidemark-vms`, and the management tab sends
//   commands (shut down, power off, ...) to a machine tab on the same channel.

import type { MachineState } from "./machine.ts";

const LOCK_PREFIX = "tidemark-vm-";
const CHANNEL = "tidemark-vms";

export interface VmLock {
  release(): void;
}

/** Take the machine's lock, or `undefined` when another tab holds it. */
export async function acquireVmLock(id: string): Promise<VmLock | undefined> {
  return new Promise((resolve) => {
    void navigator.locks.request(LOCK_PREFIX + id, { ifAvailable: true }, (lock) => {
      if (lock === null) {
        resolve(undefined);
        return;
      }
      // The lock is held until the promise returned here settles.
      return new Promise<void>((release) => resolve({ release: () => release() }));
    });
  });
}

/** Ids of the machines whose lock some tab holds: the machines running now. */
export async function runningVmIds(): Promise<Set<string>> {
  const snapshot = await navigator.locks.query();
  const ids = new Set<string>();
  for (const lock of snapshot.held ?? []) {
    if (lock.name?.startsWith(LOCK_PREFIX)) ids.add(lock.name.slice(LOCK_PREFIX.length));
  }
  return ids;
}

export interface VmStatus {
  id: string;
  state: MachineState;
  /** What the running machine was given, so other tabs can add up what all running machines use. */
  cpus: number;
  memoryMib: number;
}

export type VmCommandName = "power-button" | "power-off" | "reset" | "suspend";

export interface VmCommand {
  id: string;
  command: VmCommandName;
}

/** A small picture of a running machine's screen, or the last lines of its text terminal, for other tabs to show. */
export interface VmPreview {
  id: string;
  image?: Blob;
  text?: string;
}

type ChannelMessage =
  | ({ type: "status" } & VmStatus)
  | ({ type: "command" } & VmCommand)
  | ({ type: "preview" } & VmPreview)
  | { type: "query" };

export class VmStatusChannel {
  private readonly channel = new BroadcastChannel(CHANNEL);

  post(status: VmStatus): void {
    this.channel.postMessage({ type: "status", ...status } satisfies ChannelMessage);
  }

  /** Ask every machine tab to announce its status again (a tab that opens late hears the running machines). */
  query(): void {
    this.channel.postMessage({ type: "query" } satisfies ChannelMessage);
  }

  /** Hear the requests to announce. Returns a function that stops listening. */
  onQuery(listener: () => void): () => void {
    return this.listen((message) => {
      if (message.type === "query") listener();
    });
  }

  sendCommand(command: VmCommand): void {
    this.channel.postMessage({ type: "command", ...command } satisfies ChannelMessage);
  }

  /** Hear the states other tabs announce. Returns a function that stops listening. */
  subscribe(listener: (status: VmStatus) => void): () => void {
    return this.listen((message) => {
      if (message.type === "status") {
        listener({ id: message.id, state: message.state, cpus: message.cpus, memoryMib: message.memoryMib });
      }
    });
  }

  postPreview(preview: VmPreview): void {
    this.channel.postMessage({ type: "preview", ...preview } satisfies ChannelMessage);
  }

  /** Hear the previews other tabs send. Returns a function that stops listening. */
  onPreview(listener: (preview: VmPreview) => void): () => void {
    return this.listen((message) => {
      if (message.type === "preview") listener({ id: message.id, image: message.image, text: message.text });
    });
  }

  /** Hear the commands sent to machine `id`. Returns a function that stops listening. */
  onCommand(id: string, listener: (command: VmCommandName) => void): () => void {
    return this.listen((message) => {
      if (message.type === "command" && message.id === id) listener(message.command);
    });
  }

  private listen(listener: (message: ChannelMessage) => void): () => void {
    const handler = (event: MessageEvent<ChannelMessage>) => listener(event.data);
    this.channel.addEventListener("message", handler);
    return () => this.channel.removeEventListener("message", handler);
  }

  close(): void {
    this.channel.close();
  }
}
