// What the editor's frame (main.ts) and the page that has the machine (host.ts) agree on: the object the page offers,
// and its name.

export interface HostSocket {
  send(bytes: Uint8Array): void;
  close(code?: number): void;
  onMessage(listener: (bytes: Uint8Array) => void): void;
  onClose(listener: (code: number, reason: string) => void): void;
}

export interface EditorHost {
  /** settled once the editor's server in the guest answers */
  ready: Promise<void>;
  /** a WebSocket to the guest's `port`, at `path`, with `host` as its Host */
  socket(port: number, path: string, host: string): Promise<HostSocket>;
  /** the address of the guest's `port` in a portal: one a port, kept (the same origin each time) */
  portal(port: number): string;
}

/** The page's object the editor's frame reads (`parent.tidemarkEditorHost`). */
export const HOST_NAME = "tidemarkEditorHost";
