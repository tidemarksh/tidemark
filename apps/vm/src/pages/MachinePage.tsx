// The machine tab: runs one machine and shows its screen or its text terminal (as ESXi opens a browser console in a
// window of its own). The tab holds the machine's lock while it runs; closing the tab stops the machine.

import { WTerm } from "@wterm/dom";
import "@wterm/dom/src/terminal.css";
import { useParams } from "@solidjs/router";
import { For, Loading, Show, createMemo, createSignal, createStore, onSettled, useContext } from "solid-js";
import { type Machine, type MachineState, type VmSummary, VmStatusChannel, acquireVmLock } from "@tidemarksh/machine";
import { createMachine } from "@tidemarksh/system";

import { UserMachine } from "@tidemarksh/user/machine";
import { lightFiles, machineFiles, machineKind } from "../wasm.ts";
import { AppContext } from "../app.tsx";
import { StateBadge } from "../components/StateBadge.tsx";
import { POWER_OFF_HINT, SHUT_DOWN_HINT, START_ASKED, nicsText } from "../format.ts";
import {
  FitIcon,
  FullScreenIcon,
  KeysIcon,
  LogIcon,
  MenuIcon,
  PasteIcon,
  PauseIcon,
  PowerOffIcon,
  ResetIcon,
  ResumeIcon,
  ScreenIcon,
  ScreenshotIcon,
  ShutDownIcon,
  StartIcon,
  SuspendIcon,
  TerminalIcon,
} from "../icons.ts";

const encoder = new TextEncoder();
/** How many log lines the tab keeps. */
const KEPT_LOG_LINES = 500;
/** How often a running machine sends a preview of its screen to the other tabs. */
const PREVIEW_MS = 2_000;
/** The preview's largest width in pixels (the screen's own size up to this), and how many terminal lines it carries. */
const PREVIEW_WIDTH = 1280;
const PREVIEW_LINES = 40;

export function MachinePage() {
  const app = useContext(AppContext);
  const params = useParams<{ id: string }>();
  const vm = createMemo(() => app.store.getVm(params.id));

  return (
    <Loading fallback={<p class="muted page">Loading...</p>}>
      <Show when={vm()} fallback={<p class="page">No such machine.</p>}>
        {(found) => <MachineView vm={found()} />}
      </Show>
    </Loading>
  );
}

type TabState = MachineState | "waiting" | "busy";

function MachineView(props: { vm: VmSummary }) {
  const app = useContext(AppContext);
  const [state, setState] = createSignal<TabState>("waiting");
  const [view, setView] = createSignal<"screen" | "terminal">(() =>
    props.vm.config.display === "screen" ? "screen" : "terminal",
  );
  /** false once the machine says it has no screen */
  const [screenPresent, setScreenPresent] = createSignal(true);
  const [log, setLog] = createStore<string[]>([]);
  const [showLog, setShowLog] = createSignal(false);
  let canvas: HTMLCanvasElement | undefined;
  let stage: HTMLDivElement | undefined;
  let terminalHost: HTMLDivElement | undefined;
  let powerMenu: HTMLDivElement | undefined;
  let machine: Machine | undefined;

  const active = () => {
    const current = state();
    return current !== "stopped" && current !== "suspended" && current !== "waiting" && current !== "busy";
  };

  onSettled(() => {
    const config = props.vm.config;
    const channel = new VmStatusChannel();
    const announce = (state: MachineState) =>
      channel.post({
        id: config.id,
        state,
        cpus: config.cpu.count,
        memoryMib: config.memoryMib,
        relay: machine?.relayLink ?? null,
      });
    // wterm keeps the terminal's rows as DOM text (selection, find, screen readers, and tests read them) and follows
    // its element's size by itself; a hidden terminal reports no size, which is not passed on to the machine.
    const terminal = new WTerm(terminalHost!, {
      cursorBlink: true,
      onData: (data) => machine?.console.write(encoder.encode(data)),
      onResize: (cols, rows) => {
        if (cols > 0 && rows > 0) machine?.console.resize(cols, rows);
      },
    });
    const cleanups: (() => void)[] = [];
    let disposed = false;

    // A preview for the management tab: the screen scaled down, or the terminal's last lines for a machine without
    // a screen. Sent while the machine runs or is paused.
    const sendPreview = async () => {
      const current = machine?.state;
      if (current !== "running" && current !== "paused") return;
      if (config.display === "terminal") {
        // (the capture fails when the terminal changes during it: this preview is skipped, the next one comes)
        const text = await terminal.readText().catch(() => undefined);
        if (text === undefined) return;
        channel.postPreview({ id: config.id, text: text.trimEnd().split("\n").slice(-PREVIEW_LINES).join("\n") });
        return;
      }
      if (canvas === undefined || canvas.width === 0 || canvas.height === 0) return;
      const width = Math.min(PREVIEW_WIDTH, canvas.width);
      const height = Math.round((canvas.height * width) / canvas.width);
      const scaled = new OffscreenCanvas(width, height);
      scaled.getContext("2d")!.drawImage(canvas, 0, 0, width, height);
      channel.postPreview({ id: config.id, image: await scaled.convertToBlob({ type: "image/jpeg", quality: 0.8 }) });
    };
    const previewTimer = setInterval(() => void sendPreview(), PREVIEW_MS);
    cleanups.push(() => clearInterval(previewTimer));
    let lock: { release(): void } | undefined;

    void (async () => {
      await terminal.init();
      lock = await acquireVmLock(config.id);
      if (disposed) {
        lock?.release();
        return;
      }
      if (lock === undefined) {
        setState("busy");
        return;
      }
      document.title = `${config.name} - Tidemark`;
      const kind = machineKind(config.machine);
      // (a light machine is Linux on Tidemark's own kernel: the program product's)
      const running = kind.light
        ? new UserMachine(config, lightFiles(kind), app.store)
        : createMachine(config, { files: machineFiles(), store: app.store });
      machine = running;
      cleanups.push(
        running.onState((next) => {
          setState(next);
          announce(next);
        }),
        running.onRelayLink(() => announce(running.state)),
        running.onLog((line) =>
          setLog((draft) => {
            draft.push(`${new Date().toLocaleTimeString()}  ${line}`);
            if (draft.length > KEPT_LOG_LINES) draft.splice(0, draft.length - KEPT_LOG_LINES);
          }),
        ),
        running.console.onOutput((bytes) => terminal.write(bytes)),
        channel.onQuery(() => {
          announce(running.state);
          void sendPreview();
        }),
        channel.onCommand(config.id, (command) => {
          if (command === "power-button") running.powerButton();
          if (command === "power-off") running.powerOff();
          if (command === "reset") running.reset();
          if (command === "suspend") void running.suspend();
        }),
      );
      running.display.attach(canvas!);
      showDisplay(running);
      running.console.resize(terminal.cols, terminal.rows);
      setState(running.state);
      // (opened as a console, the machine stays stopped; opened to start it, it starts)
      if (startAsked()) await startMachine();
    })();

    // A virtio GPU's driver takes a new size at once: the screen follows the window (the standard VGA takes it only
    // when the guest next sets a mode, so there it is the Fit to window button).
    if (props.vm.config.screenDevice === "virtio" && stage !== undefined) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const observer = new ResizeObserver(() => {
        clearTimeout(timer);
        timer = setTimeout(() => {
          if (stage !== undefined && stage.clientWidth > 0 && stage.clientHeight > 0) {
            machine?.display.requestSize(stage.clientWidth, stage.clientHeight);
          }
        }, 300);
      });
      observer.observe(stage);
      cleanups.push(() => {
        clearTimeout(timer);
        observer.disconnect();
      });
    }

    // A Start from another tab, when this one is already open, changes its address.
    const onHashChange = () => {
      if (startAsked()) void startMachine();
    };
    window.addEventListener("hashchange", onHashChange);
    cleanups.push(() => window.removeEventListener("hashchange", onHashChange));

    // Closing the tab stops the machine at once; the browser asks first while it runs.
    const onBeforeUnload = (event: BeforeUnloadEvent) => {
      if (machine !== undefined && machine.state !== "stopped" && machine.state !== "suspended") {
        event.preventDefault();
      }
    };
    const onPageHide = () => {
      if (machine !== undefined) announce("stopped");
    };
    window.addEventListener("beforeunload", onBeforeUnload);
    window.addEventListener("pagehide", onPageHide);

    return () => {
      disposed = true;
      window.removeEventListener("beforeunload", onBeforeUnload);
      window.removeEventListener("pagehide", onPageHide);
      for (const cleanup of cleanups) cleanup();
      if (machine !== undefined) announce("stopped");
      machine?.dispose();
      terminal.destroy();
      lock?.release();
      channel.close();
    };
  });

  /** The screen as the machine has it: the guest is told the screen prefers the window's size (it takes it when it
   *  sets its mode); a machine without a screen shows only its terminal. */
  const showDisplay = (target: Machine) => {
    setScreenPresent(target.display.present);
    if (!target.display.present) setView("terminal");
    else if (stage !== undefined && stage.clientWidth > 0)
      target.display.requestSize(stage.clientWidth, stage.clientHeight);
  };

  /** Whether the address asks to start the machine; the asking is taken away, so a reload does not start it. */
  const startAsked = (): boolean => {
    const [path, query = ""] = location.hash.split("?");
    if (!new URLSearchParams(query).has(START_ASKED)) return false;
    history.replaceState(history.state, "", path);
    return true;
  };

  /** Start the stopped machine with the saved settings: they may have changed while this tab stood open. */
  const startMachine = async () => {
    const target = machine;
    if (target === undefined || active()) return;
    const saved = await app.store.getVm(props.vm.config.id);
    await app.store.markStarted(props.vm.config.id);
    await target.start(saved?.config);
    showDisplay(target);
  };

  const power = (action: (target: Machine) => void) => {
    powerMenu?.hidePopover();
    if (machine !== undefined) action(machine);
  };

  const fitToWindow = () => {
    if (machine === undefined || stage === undefined) return;
    machine.display.requestSize(stage.clientWidth, stage.clientHeight);
  };

  const screenshot = async () => {
    if (machine === undefined) return;
    const blob = await machine.display.screenshot();
    const link = document.createElement("a");
    link.href = URL.createObjectURL(blob);
    link.download = `${props.vm.config.name}-${new Date().toISOString().replaceAll(":", "-")}.png`;
    link.click();
    URL.revokeObjectURL(link.href);
  };

  const paste = async () => {
    const text = await navigator.clipboard.readText();
    machine?.console.write(encoder.encode(text));
  };

  // (motion of the captured pointer not yet sent: what is left of a pixel after scaling to the screen)
  let rest = { x: 0, y: 0 };
  const pointer = (event: PointerEvent) => {
    if (machine === undefined || canvas === undefined) return;
    const box = canvas.getBoundingClientRect();
    if (document.pointerLockElement === canvas) {
      // the guest takes motion only (a PS/2 mouse): the browser's Esc lets the pointer go
      rest = {
        x: rest.x + (event.movementX * canvas.width) / box.width,
        y: rest.y + (event.movementY * canvas.height) / box.height,
      };
      const [dx, dy] = [Math.trunc(rest.x), Math.trunc(rest.y)];
      rest = { x: rest.x - dx, y: rest.y - dy };
      machine.input.move(dx, dy, event.buttons);
      return;
    }
    if (!machine.display.absolutePointer) {
      if (event.type === "pointerdown") void canvas.requestPointerLock();
      return;
    }
    const x = Math.round(((event.clientX - box.left) * canvas.width) / box.width);
    const y = Math.round(((event.clientY - box.top) * canvas.height) / box.height);
    machine.input.pointer(x, y, event.buttons);
  };

  return (
    <div class="machine">
      <header class="machine-bar on-bar">
        <strong class="name">{props.vm.config.name}</strong>
        <StateBadge
          state={state() === "waiting" || state() === "busy" ? "stopped" : (state() as MachineState)}
          label={state() === "waiting" ? "Opening" : state() === "busy" ? "Running in another tab" : undefined}
        />
        <span class="spacer" />
        <button type="button" popovertarget="power-menu" disabled={state() === "busy" || state() === "waiting"}>
          <ShutDownIcon />
          Power
          <MenuIcon />
        </button>
        <div id="power-menu" popover class="menu" ref={(element) => (powerMenu = element)}>
          <button type="button" class="item" disabled={active()} onClick={() => power(() => void startMachine())}>
            <StartIcon />
            Start
          </button>
          <button
            type="button"
            class="item"
            title={SHUT_DOWN_HINT}
            disabled={!active()}
            onClick={() => power((target) => target.powerButton())}
          >
            <ShutDownIcon />
            Shut down
          </button>
          <button type="button" class="item" disabled={!active()} onClick={() => power((target) => target.reset())}>
            <ResetIcon />
            Reset
          </button>
          <button
            type="button"
            class="item danger"
            title={POWER_OFF_HINT}
            disabled={!active()}
            onClick={() => power((target) => target.powerOff())}
          >
            <PowerOffIcon />
            Power off
          </button>
        </div>
        <button
          type="button"
          disabled={state() !== "running" && state() !== "paused"}
          onClick={() => (state() === "paused" ? machine?.resume() : machine?.pause())}
        >
          {state() === "paused" ? <ResumeIcon /> : <PauseIcon />}
          {state() === "paused" ? "Resume" : "Pause"}
        </button>
        <button type="button" disabled={!active()} onClick={() => void machine?.suspend()}>
          <SuspendIcon />
          Suspend
        </button>
        <button type="button" disabled={state() !== "running"} onClick={() => machine?.sendCtrlAltDel()}>
          <KeysIcon />
          Ctrl+Alt+Del
        </button>
        <span class="separator" />
        <div class="segmented" role="group" aria-label="View">
          <button
            type="button"
            class={{ selected: view() === "screen" }}
            disabled={!screenPresent()}
            title={screenPresent() ? undefined : "This machine has no screen yet: its console is the terminal"}
            onClick={() => setView("screen")}
          >
            <ScreenIcon />
            Screen
          </button>
          <button type="button" class={{ selected: view() === "terminal" }} onClick={() => setView("terminal")}>
            <TerminalIcon />
            Terminal
          </button>
        </div>
        <button type="button" disabled={view() !== "screen"} onClick={fitToWindow}>
          <FitIcon />
          Fit to window
        </button>
        <button type="button" disabled={view() !== "screen"} onClick={() => void screenshot()}>
          <ScreenshotIcon />
          Screenshot
        </button>
        <button type="button" onClick={() => void stage?.requestFullscreen()}>
          <FullScreenIcon />
          Full screen
        </button>
        <button
          type="button"
          disabled={state() !== "running"}
          onClick={() => void paste()}
          title="Type the clipboard's text"
        >
          <PasteIcon />
          Paste text
        </button>
      </header>
      <Show when={state() === "busy"}>
        <p class="notice">
          This machine is already running in another tab. Close this tab, or switch to the other one.
        </p>
      </Show>
      <div class="stage" ref={(element) => (stage = element)}>
        <canvas
          class={["screen", { hidden: view() !== "screen" }]}
          tabindex={0}
          ref={(element) => (canvas = element)}
          onKeyDown={(event) => {
            event.preventDefault();
            machine?.input.key(event.code, true);
          }}
          onKeyUp={(event) => {
            event.preventDefault();
            machine?.input.key(event.code, false);
          }}
          onPointerMove={pointer}
          onPointerDown={pointer}
          onPointerUp={pointer}
          onWheel={(event) => machine?.input.wheel(event.deltaY)}
          onBlur={() => machine?.input.releaseAll()}
        />
        <div class={["terminal", { hidden: view() !== "terminal" }]} ref={(element) => (terminalHost = element)} />
      </div>
      <footer class="machine-status on-bar">
        <span>Network: {nicsText(props.vm.config.nics, app.networks())}</span>
        <span class="spacer" />
        <button type="button" onClick={() => setShowLog((shown) => !shown)}>
          <LogIcon />
          {showLog() ? "Hide log" : "Show log"}
        </button>
      </footer>
      <Show when={showLog()}>
        <pre class="log">
          <For each={log}>{(line) => <>{line + "\n"}</>}</For>
        </pre>
      </Show>
    </div>
  );
}
