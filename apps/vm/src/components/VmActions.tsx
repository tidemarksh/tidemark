// What can be done to a machine, the same on the machine list (for the selected one) and on its own page: start it,
// open its console (its tab, without starting it), send its running tab a shut down, power off or suspend, delete it.

import { useContext } from "solid-js";
import { type MachineState } from "@tidemarksh/sdk";
import { type VmSummary } from "../store/store.ts";

import { AppContext } from "../app.tsx";
import { POWER_OFF_HINT, SHUT_DOWN_HINT, openMachineTab } from "../format.ts";
import { ConsoleIcon, DeleteIcon, PowerOffIcon, ShutDownIcon, StartIcon, SuspendIcon } from "../icons.ts";

export function VmActions(props: { vm: VmSummary | undefined; onDeleted?: () => void }) {
  const app = useContext(AppContext);
  const state = (): MachineState => app.stateOf(props.vm);
  const running = () => state() !== "stopped" && state() !== "suspended";
  const id = () => props.vm!.config.id;

  /** Power off a suspended machine: its saved state is discarded (it starts afresh next time). */
  const discard = async (vm: VmSummary) => {
    const question =
      `Power off "${vm.config.name}" and discard its saved state? ` +
      "Its next start boots afresh, as if the power had been cut when it was suspended.";
    if (!window.confirm(question)) return;
    await app
      .runTask(`Discard the saved state of ${vm.config.name}`, () => app.store.discardSuspended(vm.config.id))
      .catch(() => {});
    app.reload();
  };

  const remove = async (vm: VmSummary) => {
    if (!window.confirm(`Delete "${vm.config.name}" and its disks? This cannot be undone.`)) return;
    await app.runTask(`Delete ${vm.config.name}`, () => app.store.deleteVm(vm.config.id)).catch(() => {});
    props.onDeleted?.();
    app.reload();
  };

  return (
    <>
      <button
        type="button"
        disabled={props.vm === undefined || running()}
        onClick={() => openMachineTab(id(), { start: true })}
      >
        <StartIcon />
        Start
      </button>
      <button
        type="button"
        title="Open the machine's tab, without starting it"
        disabled={props.vm === undefined}
        onClick={() => openMachineTab(id())}
      >
        <ConsoleIcon />
        Console
      </button>
      <button
        type="button"
        title={SHUT_DOWN_HINT}
        disabled={!running()}
        onClick={() => app.sendCommand(id(), "power-button")}
      >
        <ShutDownIcon />
        Shut down
      </button>
      <button
        type="button"
        title={state() === "suspended" ? "Discard the saved state: the next start boots afresh." : POWER_OFF_HINT}
        disabled={!running() && state() !== "suspended"}
        onClick={() => (state() === "suspended" ? void discard(props.vm!) : app.sendCommand(id(), "power-off"))}
      >
        <PowerOffIcon />
        Power off
      </button>
      <button type="button" disabled={!running()} onClick={() => app.sendCommand(id(), "suspend")}>
        <SuspendIcon />
        Suspend
      </button>
      <button
        type="button"
        class="danger"
        disabled={props.vm === undefined || running()}
        onClick={() => void remove(props.vm!)}
      >
        <DeleteIcon />
        Delete
      </button>
    </>
  );
}
