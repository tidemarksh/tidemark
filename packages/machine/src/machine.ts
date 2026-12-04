// A running machine, as the web UI drives it. The real machine (`VmMachine` in vm/machine.ts) runs the engine and the
// devices in wasm workers; it boots a kernel directly. FakeMachine stands in for machines that boot through the
// firmware, which is not implemented yet, with the same interface.

import type { VmConfig } from "./config.ts";

export type MachineState =
  | "stopped"
  | "starting"
  | "running"
  | "paused"
  | "suspending"
  | "suspended"
  | "stopping"
  | "error";

import type { GuestConnection, GuestDatagrams } from "./portal.ts";
import type { RelayLink } from "@tidemarksh/net";

export type { RelayLink };

export interface MachineConsole {
  onOutput(listener: (bytes: Uint8Array) => void): () => void;
  write(bytes: Uint8Array): void;
  resize(columns: number, rows: number): void;
}

/** The bytes to and from the guest agent (qemu-ga) on the machine's port `org.qemu.guest_agent.0`. */
export interface AgentPort {
  send(bytes: Uint8Array): void;
  onData(listener: (bytes: Uint8Array) => void): () => void;
}

export interface MachineDisplay {
  /** The machine has a screen (false: only its serial console, the text terminal, shows anything). */
  readonly present: boolean;
  /** The guest takes the pointer's position (its tablet driver runs). False: it takes only motion (a PS/2 mouse); the
   *  page captures the pointer (Pointer Lock) and sends its motion with `MachineInput.move`. */
  readonly absolutePointer: boolean;
  attach(canvas: HTMLCanvasElement): void;
  requestSize(width: number, height: number): void;
  screenshot(): Promise<Blob>;
}

export interface MachineInput {
  /** A key by its `KeyboardEvent.code`. */
  key(code: string, down: boolean): void;
  /** The pointer in screen pixels, with the pressed buttons as in `MouseEvent.buttons`. */
  pointer(x: number, y: number, buttons: number): void;
  /** Motion of the captured pointer, in screen pixels, with the pressed buttons. */
  move(dx: number, dy: number, buttons: number): void;
  wheel(delta: number): void;
  /** Release every key and button (the page lost focus). */
  releaseAll(): void;
}

export interface Machine {
  readonly state: MachineState;
  onState(listener: (state: MachineState) => void): () => void;
  onLog(listener: (line: string) => void): () => void;
  /** The connection to the relay, while the machine runs with a network that goes out to the internet; null
   *  otherwise. */
  readonly relayLink: RelayLink | null;
  onRelayLink(listener: (link: RelayLink | null) => void): () => void;
  /** Start a stopped machine, with `config` if it is given: the saved settings, which may have changed since the
   *  machine was made (its tab may stay open while it is stopped). */
  start(config?: VmConfig): Promise<void>;
  /** The ACPI power button: the guest shuts itself down. */
  powerButton(): void;
  /** Stop at once, as if the power cord were pulled. */
  powerOff(): void;
  reset(): void;
  pause(): void;
  resume(): void;
  /** Save the machine's state, then stop. */
  suspend(): Promise<void>;
  sendCtrlAltDel(): void;
  readonly console: MachineConsole;
  readonly agent: AgentPort;
  /** Connect to the guest's TCP `port` (the portal's way to the guest's servers). */
  connect(port: number): Promise<GuestConnection>;
  /** Exchange datagrams with the guest's UDP `port`. */
  connectUdp(port: number): Promise<GuestDatagrams>;
  readonly display: MachineDisplay;
  readonly input: MachineInput;
  dispose(): void;
}

type Listener<T> = (value: T) => void;

class Emitter<T> {
  private readonly listeners = new Set<Listener<T>>();
  on(listener: Listener<T>): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }
  emit(value: T): void {
    for (const listener of this.listeners) listener(value);
  }
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** How long the fake takes for each step, in milliseconds. */
const FAKE_DELAY = { bootLine: 120, shutdown: 400, suspend: 600 } as const;
const PROMPT = "fake:~$ ";

/**
 * A stand-in for a machine. It pretends to boot (it prints a boot log), echoes what is typed in the console, answers
 * a few commands, and draws a test picture on the display that shows the last key and pointer position.
 */
export class FakeMachine implements Machine {
  private currentState: MachineState = "stopped";
  private readonly states = new Emitter<MachineState>();
  private readonly logs = new Emitter<string>();
  private readonly output = new Emitter<Uint8Array>();
  private readonly timers = new Set<ReturnType<typeof setTimeout>>();
  private line = "";
  private canvas: HTMLCanvasElement | undefined;
  private width = 1024;
  private height = 768;
  private columns = 80;
  private rows = 25;
  private lastKey = "";
  private pointerAt = { x: 0, y: 0, buttons: 0 };

  constructor(private config: VmConfig) {}

  get state(): MachineState {
    return this.currentState;
  }

  onState(listener: (state: MachineState) => void): () => void {
    return this.states.on(listener);
  }

  onLog(listener: (line: string) => void): () => void {
    return this.logs.on(listener);
  }

  /** (the stand-in machine has no network) */
  readonly relayLink = null;

  onRelayLink(): () => void {
    return () => {};
  }

  private setState(state: MachineState): void {
    this.currentState = state;
    this.logs.emit(`state: ${state}`);
    this.states.emit(state);
    this.draw();
  }

  private print(text: string): void {
    this.output.emit(encoder.encode(text));
  }

  private later(delay: number, action: () => void): void {
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      action();
    }, delay);
    this.timers.add(timer);
  }

  private cancelTimers(): void {
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
  }

  async start(config?: VmConfig): Promise<void> {
    if (this.currentState !== "stopped" && this.currentState !== "suspended") return;
    if (config !== undefined) this.config = config;
    this.setState("starting");
    const { cpu, memoryMib, firmware, name } = this.config;
    const bootLog = [
      `Tidemark fake machine "${name}"\r\n`,
      `${firmware === "uefi" ? "UEFI" : "BIOS"} firmware (fake), ${cpu.count} vCPU ${cpu.model}, ${memoryMib} MiB\r\n`,
      `Network cards: ${this.config.nics.map((nic) => nic.mac).join(", ") || "none"}\r\n`,
      "Booting...\r\n",
      "This is a stand-in: nothing runs yet. Type text and press Enter; try 'help'.\r\n",
    ];
    bootLog.forEach((text, index) => this.later(FAKE_DELAY.bootLine * (index + 1), () => this.print(text)));
    this.later(FAKE_DELAY.bootLine * (bootLog.length + 1), () => {
      this.setState("running");
      this.print(PROMPT);
    });
  }

  powerButton(): void {
    if (this.currentState !== "running" && this.currentState !== "paused") return;
    this.cancelTimers();
    this.setState("stopping");
    this.print("\r\nPower button pressed: shutting down.\r\n");
    this.later(FAKE_DELAY.shutdown, () => this.setState("stopped"));
  }

  powerOff(): void {
    this.cancelTimers();
    this.line = "";
    this.setState("stopped");
  }

  reset(): void {
    if (this.currentState === "stopped" || this.currentState === "suspended") return;
    this.powerOff();
    this.print("\r\n--- reset ---\r\n");
    void this.start();
  }

  pause(): void {
    if (this.currentState === "running") this.setState("paused");
  }

  resume(): void {
    if (this.currentState === "paused") this.setState("running");
  }

  async suspend(): Promise<void> {
    if (this.currentState !== "running" && this.currentState !== "paused") return;
    this.cancelTimers();
    this.setState("suspending");
    await new Promise<void>((resolve) => this.later(FAKE_DELAY.suspend, resolve));
    this.setState("suspended");
  }

  sendCtrlAltDel(): void {
    if (this.currentState === "running") this.print("\r\n[Ctrl+Alt+Del]\r\n" + PROMPT);
  }

  // (a stand-in runs no guest: no agent answers, no port is reached)
  readonly agent: AgentPort = { send: () => {}, onData: () => () => {} };
  connect(): Promise<GuestConnection> {
    return Promise.reject(new Error("a stand-in machine has no guest to connect to"));
  }
  connectUdp(): Promise<GuestDatagrams> {
    return Promise.reject(new Error("a stand-in machine has no guest to connect to"));
  }

  readonly console: MachineConsole = {
    onOutput: (listener) => this.output.on(listener),
    write: (bytes) => {
      if (this.currentState !== "running") return;
      for (const char of decoder.decode(bytes)) this.type(char);
    },
    resize: (columns, rows) => {
      this.columns = columns;
      this.rows = rows;
      this.logs.emit(`console size: ${columns}x${rows}`);
    },
  };

  private type(char: string): void {
    if (char === "\r" || char === "\n") {
      const command = this.line.trim();
      this.line = "";
      this.print("\r\n" + this.answer(command) + PROMPT);
    } else if (char === "\u007f" || char === "\b") {
      if (this.line.length > 0) {
        this.line = this.line.slice(0, -1);
        this.print("\b \b");
      }
    } else if (char >= " ") {
      this.line += char;
      this.print(char);
    }
  }

  private answer(command: string): string {
    switch (command) {
      case "":
        return "";
      case "help":
        return "Commands: help, size, uname, clear\r\n";
      case "size":
        return `${this.columns}x${this.rows}\r\n`;
      case "uname":
        return "Tidemark fake machine\r\n";
      case "clear":
        return "\u001b[2J\u001b[H";
      default:
        return `${command}: this machine is a stand-in and runs nothing\r\n`;
    }
  }

  readonly display: MachineDisplay = {
    present: true,
    absolutePointer: true,
    attach: (canvas) => {
      this.canvas = canvas;
      this.draw();
    },
    requestSize: (width, height) => {
      this.width = Math.max(320, Math.round(width));
      this.height = Math.max(200, Math.round(height));
      this.logs.emit(`display size: ${this.width}x${this.height}`);
      this.draw();
    },
    screenshot: () =>
      new Promise<Blob>((resolve, reject) => {
        if (this.canvas === undefined) return reject(new Error("No display is attached."));
        this.canvas.toBlob((blob) => (blob ? resolve(blob) : reject(new Error("The screenshot failed."))), "image/png");
      }),
  };

  readonly input: MachineInput = {
    key: (code, down) => {
      if (down) this.lastKey = code;
      this.draw();
    },
    pointer: (x, y, buttons) => {
      this.pointerAt = { x, y, buttons };
      this.draw();
    },
    move: () => {},
    wheel: () => {},
    releaseAll: () => {
      this.pointerAt = { ...this.pointerAt, buttons: 0 };
      this.draw();
    },
  };

  /** The test picture: colour bars, the machine's name and state, the last key and the pointer. */
  private draw(): void {
    const canvas = this.canvas;
    if (canvas === undefined) return;
    canvas.width = this.width;
    canvas.height = this.height;
    const context = canvas.getContext("2d");
    if (context === null) return;
    const bars = ["#c0c0c0", "#c0c000", "#00c0c0", "#00c000", "#c000c0", "#c00000", "#0000c0"];
    const barWidth = this.width / bars.length;
    bars.forEach((colour, index) => {
      context.fillStyle = colour;
      context.fillRect(index * barWidth, 0, barWidth + 1, this.height * 0.6);
    });
    context.fillStyle = "#101418";
    context.fillRect(0, this.height * 0.6, this.width, this.height * 0.4);
    context.fillStyle = "#e8eaed";
    context.font = "20px monospace";
    const lines = [
      `${this.config.name} (fake display)`,
      `state: ${this.currentState}   ${this.width}x${this.height}`,
      `last key: ${this.lastKey || "-"}`,
      `pointer: ${this.pointerAt.x},${this.pointerAt.y}  buttons: ${this.pointerAt.buttons}`,
    ];
    lines.forEach((text, index) => context.fillText(text, 24, this.height * 0.6 + 40 + index * 30));
  }

  dispose(): void {
    this.cancelTimers();
    this.canvas = undefined;
  }
}
