// The machine's files and shells for the editor: each operation is a command the page that runs the machine answers
// (`tidemark.fs`, `tidemark.shell`), as the page's SDK reaches the guest (its agent, its ports).
const vscode = require("vscode");

const call = (command, ...args) => vscode.commands.executeCommand(command, ...args);
const enc = new TextEncoder();

// Bytes cross the commands as base64.
const toB64 = (bytes) => {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
};
const fromB64 = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

const TYPE = { file: vscode.FileType.File, directory: vscode.FileType.Directory, link: vscode.FileType.SymbolicLink };

class MachineFiles {
  constructor() {
    this.changed = new vscode.EventEmitter();
    this.onDidChangeFile = this.changed.event;
  }
  watch() {
    return new vscode.Disposable(() => {});
  }
  async stat(uri) {
    const s = await call("tidemark.fs", "stat", uri.path);
    if (s === null) throw vscode.FileSystemError.FileNotFound(uri);
    return { type: TYPE[s.type] ?? vscode.FileType.Unknown, size: s.size, mtime: s.mtime, ctime: s.mtime };
  }
  async readDirectory(uri) {
    const entries = await call("tidemark.fs", "list", uri.path);
    if (entries === null) throw vscode.FileSystemError.FileNotFound(uri);
    return entries.map(([name, type]) => [name, TYPE[type] ?? vscode.FileType.Unknown]);
  }
  async readFile(uri) {
    const text = await call("tidemark.fs", "read", uri.path);
    if (text === null) throw vscode.FileSystemError.FileNotFound(uri);
    return fromB64(text);
  }
  async writeFile(uri, content) {
    await call("tidemark.fs", "write", uri.path, toB64(content));
    this.changed.fire([{ type: vscode.FileChangeType.Changed, uri }]);
  }
  async createDirectory(uri) {
    await call("tidemark.fs", "mkdir", uri.path);
  }
  async delete(uri) {
    await call("tidemark.fs", "delete", uri.path);
    this.changed.fire([{ type: vscode.FileChangeType.Deleted, uri }]);
  }
  async rename(from, to) {
    await call("tidemark.fs", "rename", from.path, to.path);
  }
}

/** A shell of the machine: the page connects to the guest's shell server and passes the bytes. */
function shell() {
  const written = new vscode.EventEmitter();
  const closed = new vscode.EventEmitter();
  let id = null;
  let open = true;
  const pump = async () => {
    while (open) {
      const piece = await call("tidemark.shell", "read", id);
      if (piece === null) {
        open = false;
        closed.fire();
        return;
      }
      if (piece !== "") written.fire(new TextDecoder().decode(fromB64(piece)));
    }
  };
  return {
    onDidWrite: written.event,
    onDidClose: closed.event,
    async open(size) {
      id = await call("tidemark.shell", "open", size?.columns ?? 80, size?.rows ?? 24);
      void pump();
    },
    handleInput(data) {
      if (id !== null) void call("tidemark.shell", "write", id, toB64(enc.encode(data)));
    },
    setDimensions(size) {
      if (id !== null) void call("tidemark.shell", "size", id, size.columns, size.rows);
    },
    close() {
      open = false;
      if (id !== null) void call("tidemark.shell", "close", id);
    },
  };
}

exports.activate = (context) => {
  context.subscriptions.push(
    vscode.workspace.registerFileSystemProvider("tidemark", new MachineFiles(), { isCaseSensitive: true }),
    vscode.window.registerTerminalProfileProvider("tidemark.shell", {
      provideTerminalProfile: () => new vscode.TerminalProfile({ name: "machine", pty: shell() }),
    }),
  );
};
