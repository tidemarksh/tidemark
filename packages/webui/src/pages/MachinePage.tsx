// The machine tab: runs one machine and shows its screen or its text terminal (as ESXi opens a browser console in a
// window of its own). The tab holds the machine's lock while it runs; closing the tab stops the machine.

import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { useParams } from "@solidjs/router";
import {
  For,
  Loading,
  Show,
  createEffect,
  createMemo,
  createSignal,
  createStore,
  onSettled,
  useContext,
} from "solid-js";
import {
  FakeMachine,
  type Machine,
  type MachineState,
  type VmSummary,
  VmStatusChannel,
  acquireVmLock,
} from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { STATE_LABELS } from "../format.ts";

const encoder = new TextEncoder();
/** How many log lines the tab keeps. */
const KEPT_LOG_LINES = 500;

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
  const [log, setLog] = createStore<string[]>([]);
  const [showLog, setShowLog] = createSignal(false);
  let canvas: HTMLCanvasElement | undefined;
  let stage: HTMLDivElement | undefined;
  let terminalHost: HTMLDivElement | undefined;
  let powerMenu: HTMLDivElement | undefined;
  let machine: Machine | undefined;
  let fit: FitAddon | undefined;

  const active = () => {
    const current = state();
    return current !== "stopped" && current !== "suspended" && current !== "waiting" && current !== "busy";
  };

  onSettled(() => {
    const config = props.vm.config;
    const channel = new VmStatusChannel();
    const terminal = new Terminal({ fontFamily: "ui-monospace, monospace", fontSize: 14, cursorBlink: true });
    const fitter = new FitAddon();
    terminal.loadAddon(fitter);
    terminal.open(terminalHost!);
    fit = fitter;
    const cleanups: (() => void)[] = [];
    let disposed = false;
    let lock: { release(): void } | undefined;

    void (async () => {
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
      const running = new FakeMachine(config);
      machine = running;
      cleanups.push(
        running.onState((next) => {
          setState(next);
          channel.post({ id: config.id, state: next });
        }),
        running.onLog((line) =>
          setLog((draft) => {
            draft.push(`${new Date().toLocaleTimeString()}  ${line}`);
            if (draft.length > KEPT_LOG_LINES) draft.splice(0, draft.length - KEPT_LOG_LINES);
          }),
        ),
        running.console.onOutput((bytes) => terminal.write(bytes)),
        channel.onCommand(config.id, (command) => {
          if (command === "power-button") running.powerButton();
          if (command === "power-off") running.powerOff();
          if (command === "reset") running.reset();
          if (command === "suspend") void running.suspend();
        }),
      );
      const typing = terminal.onData((data) => running.console.write(encoder.encode(data)));
      const resizing = terminal.onResize(({ cols, rows }) => running.console.resize(cols, rows));
      cleanups.push(
        () => typing.dispose(),
        () => resizing.dispose(),
      );
      running.display.attach(canvas!);
      fitter.fit();
      running.console.resize(terminal.cols, terminal.rows);
      setState(running.state);
      await app.store.markStarted(config.id);
      await running.start();
    })();

    const onResize = () => fitter.fit();
    // Closing the tab stops the machine at once; the browser asks first while it runs.
    const onBeforeUnload = (event: BeforeUnloadEvent) => {
      if (machine !== undefined && machine.state !== "stopped" && machine.state !== "suspended") {
        event.preventDefault();
      }
    };
    const onPageHide = () => {
      if (machine !== undefined) channel.post({ id: config.id, state: "stopped" });
    };
    window.addEventListener("resize", onResize);
    window.addEventListener("beforeunload", onBeforeUnload);
    window.addEventListener("pagehide", onPageHide);

    return () => {
      disposed = true;
      window.removeEventListener("resize", onResize);
      window.removeEventListener("beforeunload", onBeforeUnload);
      window.removeEventListener("pagehide", onPageHide);
      for (const cleanup of cleanups) cleanup();
      if (machine !== undefined) channel.post({ id: config.id, state: "stopped" });
      machine?.dispose();
      terminal.dispose();
      lock?.release();
      channel.close();
    };
  });

  // A terminal measures 0 columns while it is hidden; fit it once it is shown.
  createEffect(
    () => view(),
    (shown) => {
      if (shown === "terminal") requestAnimationFrame(() => fit?.fit());
    },
  );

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

  const pointer = (event: PointerEvent) => {
    if (machine === undefined || canvas === undefined) return;
    const box = canvas.getBoundingClientRect();
    const x = Math.round(((event.clientX - box.left) * canvas.width) / box.width);
    const y = Math.round(((event.clientY - box.top) * canvas.height) / box.height);
    machine.input.pointer(x, y, event.buttons);
  };

  return (
    <div class="machine">
      <header class="machine-bar">
        <strong>{props.vm.config.name}</strong>
        <span class="state">
          <span class={["dot", state() === "waiting" || state() === "busy" ? "stopped" : state()]} />{" "}
          {state() === "waiting"
            ? "Opening"
            : state() === "busy"
              ? "Running in another tab"
              : STATE_LABELS[state() as MachineState]}
        </span>
        <span class="separator" />
        <button type="button" popovertarget="power-menu" disabled={state() === "busy" || state() === "waiting"}>
          Power
        </button>
        <div id="power-menu" popover class="menu" ref={(element) => (powerMenu = element)}>
          <button
            type="button"
            disabled={active()}
            onClick={() =>
              power((target) => {
                void app.store.markStarted(props.vm.config.id);
                void target.start();
              })
            }
          >
            Start
          </button>
          <button type="button" disabled={!active()} onClick={() => power((target) => target.powerButton())}>
            Shut down (power button)
          </button>
          <button type="button" disabled={!active()} onClick={() => power((target) => target.reset())}>
            Reset
          </button>
          <button
            type="button"
            class="danger"
            disabled={!active()}
            onClick={() => power((target) => target.powerOff())}
          >
            Power off
          </button>
        </div>
        <button
          type="button"
          disabled={state() !== "running" && state() !== "paused"}
          onClick={() => (state() === "paused" ? machine?.resume() : machine?.pause())}
        >
          {state() === "paused" ? "Resume" : "Pause"}
        </button>
        <button type="button" disabled={!active()} onClick={() => void machine?.suspend()}>
          Suspend and save
        </button>
        <button type="button" disabled={state() !== "running"} onClick={() => machine?.sendCtrlAltDel()}>
          Ctrl+Alt+Del
        </button>
        <span class="separator" />
        <div class="segmented" role="group" aria-label="View">
          <button type="button" class={{ selected: view() === "screen" }} onClick={() => setView("screen")}>
            Screen
          </button>
          <button type="button" class={{ selected: view() === "terminal" }} onClick={() => setView("terminal")}>
            Terminal
          </button>
        </div>
        <button type="button" disabled={view() !== "screen"} onClick={fitToWindow}>
          Fit to window
        </button>
        <button type="button" disabled={view() !== "screen"} onClick={() => void screenshot()}>
          Screenshot
        </button>
        <button type="button" onClick={() => void stage?.requestFullscreen()}>
          Full screen
        </button>
        <button
          type="button"
          disabled={state() !== "running"}
          onClick={() => void paste()}
          title="Type the clipboard's text"
        >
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
      <footer class="machine-status">
        <span>Network: {props.vm.config.network === "none" ? "none" : "this browser's machines"}</span>
        <span class="spacer" />
        <button type="button" onClick={() => setShowLog((shown) => !shown)}>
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
