// Coordination between the tabs of this browser. Each running machine lives in its own tab ("machine tab"); the
// management tab only shows them.
//
// - A machine tab holds the Web Lock `tidemark-vm-<id>` while it is open (the machine running or not), so no second
//   tab opens it, and the lock is released by the browser when the tab closes or crashes.
// - Machine tabs announce state changes on the BroadcastChannel `tidemark-vms`, and the management tab sends
//   commands (shut down, power off, ...) to a machine tab on the same channel.

import type { MachineState, RelayLink } from "@tidemarksh/sdk";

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

/** Take the machine's lock, waiting at most `ms` (a tab that held it may be closing); `undefined`: another tab still
 *  holds it. */
export async function waitVmLock(id: string, ms: number): Promise<VmLock | undefined> {
  return new Promise((resolve) => {
    navigator.locks
      .request(LOCK_PREFIX + id, { signal: AbortSignal.timeout(ms) }, () => {
        // The lock is held until the promise returned here settles.
        return new Promise<void>((release) => resolve({ release: () => release() }));
      })
      .catch(() => resolve(undefined));
  });
}

export interface VmStatus {
  id: string;
  state: MachineState;
  /** What the running machine was given, so other tabs can add up what all running machines use. */
  cpus: number;
  memoryMib: number;
  /** its connection to the relay (null: it has no network that goes out to the internet, or it is not running) */
  relay?: RelayLink | null;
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
        listener({
          id: message.id,
          state: message.state,
          cpus: message.cpus,
          memoryMib: message.memoryMib,
          relay: message.relay,
        });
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
