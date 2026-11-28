// The thread's way to its page: a Web Worker's own messages, or Node.js's worker_threads' parent port (in the tests).

export interface Port {
  post(message: unknown): void;
  listen(on: (message: unknown) => void): void;
}

interface NodeParentPort {
  postMessage(message: unknown): void;
  on(event: "message", on: (message: unknown) => void): void;
}

export async function parentPort(): Promise<Port> {
  const node = (globalThis as { process?: { versions?: { node?: string } } }).process?.versions?.node;
  if (node) {
    // (a name in a variable: the browser's build does not look for the module)
    const name = "node:worker_threads";
    const { parentPort: p } = (await import(/* @vite-ignore */ name)) as { parentPort: NodeParentPort };
    return { post: (m) => p.postMessage(m), listen: (on) => p.on("message", on) };
  }
  const self = globalThis as unknown as {
    postMessage(message: unknown): void;
    onmessage: ((event: { data: unknown }) => void) | null;
  };
  return {
    post: (m) => self.postMessage(m),
    listen: (on) => {
      self.onmessage = (e) => on(e.data);
    },
  };
}
