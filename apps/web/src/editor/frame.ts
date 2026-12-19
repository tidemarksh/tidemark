export interface HostSocket {
  send(bytes: Uint8Array): void;
  close(code?: number): void;
  onMessage(listener: (bytes: Uint8Array) => void): void;
  onClose(listener: (code: number, reason: string) => void): void;
}

export interface EditorHost {
  /** Resolves once Code OSS server is listening inside the guest (starting it on demand if needed). */
  ready: Promise<void>;
  /** Open a WebSocket to the guest's TCP port through the SDK. */
  socket(port: number, path: string, host: string): Promise<HostSocket>;
  /** Return the portal URL for a guest TCP port. */
  portal(port: number): string;
}

export const HOST_NAME = "tidemarkEditorHost";
