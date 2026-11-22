import { For, Loading, Show, createMemo, createSignal, useContext } from "solid-js";
import type { MachineState, VmSummary } from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { CreateVmDialog, type Start, startForFile } from "../components/CreateVmDialog.tsx";
import { StateBadge } from "../components/StateBadge.tsx";
import { POWER_OFF_HINT, SHUT_DOWN_HINT, formatBytes, formatDate, openMachineTab } from "../format.ts";
import { ConsoleIcon, CreateIcon, DeleteIcon, PowerOffIcon, ShutDownIcon, StartIcon, SuspendIcon } from "../icons.ts";

export function VmListPage() {
  const app = useContext(AppContext);
  const [selectedId, setSelectedId] = createSignal<string>();
  /** The create dialog: closed, opened by its button, or opened by a dropped file (an ISO or an image). */
  const [creating, setCreating] = createSignal<false | { start: Start; file: File } | true>(false);
  const [dragging, setDragging] = createSignal(false);
  const selected = createMemo(() => app.vms().find((vm) => vm.config.id === selectedId()));
  const stateOf = (vm: VmSummary | undefined): MachineState =>
    vm === undefined ? "stopped" : (app.running[vm.config.id] ?? "stopped");
  const isRunning = () => stateOf(selected()) !== "stopped" && stateOf(selected()) !== "suspended";

  const remove = async (vm: VmSummary) => {
    if (!window.confirm(`Delete "${vm.config.name}" and its disks? This cannot be undone.`)) return;
    await app.runTask(`Delete ${vm.config.name}`, () => app.store.deleteVm(vm.config.id)).catch(() => {});
    setSelectedId(undefined);
    app.reload();
  };

  return (
    <section
      class={["page", { dragging: dragging() }]}
      onDragOver={(event) => {
        if (!event.dataTransfer?.types.includes("Files") || creating() !== false) return;
        event.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={(event) => {
        const file = event.dataTransfer?.files[0];
        setDragging(false);
        if (file === undefined || creating() !== false) return;
        event.preventDefault();
        setCreating({ start: startForFile(file), file });
      }}
    >
      <Loading
        fallback={
          <>
            <h1>Virtual machines</h1>
            <p class="muted">Loading...</p>
          </>
        }
      >
        <div class="header-row">
          <h1>Virtual machines</h1>
          <div class="toolbar">
            <button type="button" disabled={selected() === undefined} onClick={() => openMachineTab(selectedId()!)}>
              {isRunning() ? <ConsoleIcon /> : <StartIcon />}
              {isRunning() ? "Open console" : "Start"}
            </button>
            <button
              type="button"
              title={SHUT_DOWN_HINT}
              disabled={!isRunning()}
              onClick={() => app.sendCommand(selectedId()!, "power-button")}
            >
              <ShutDownIcon />
              Shut down
            </button>
            <button
              type="button"
              title={POWER_OFF_HINT}
              disabled={!isRunning()}
              onClick={() => app.sendCommand(selectedId()!, "power-off")}
            >
              <PowerOffIcon />
              Power off
            </button>
            <button type="button" disabled={!isRunning()} onClick={() => app.sendCommand(selectedId()!, "suspend")}>
              <SuspendIcon />
              Suspend
            </button>
            <button
              type="button"
              class="danger"
              disabled={selected() === undefined || isRunning()}
              onClick={() => void remove(selected()!)}
            >
              <DeleteIcon />
              Delete
            </button>
            <span class="separator" />
            <button type="button" class="primary" onClick={() => setCreating(true)}>
              <CreateIcon />
              Create VM
            </button>
          </div>
        </div>
        <table class="grid">
          <thead>
            <tr>
              <th>Name</th>
              <th>State</th>
              <th>OS</th>
              <th>vCPUs</th>
              <th>Memory</th>
              <th>Disk</th>
              <th>Firmware</th>
              <th>Last started</th>
            </tr>
          </thead>
          <tbody>
            <For
              each={app.vms()}
              keyed={(vm) => vm.config.id}
              fallback={
                <tr>
                  <td colspan={8} class="empty">
                    No machines yet. Use "Create VM" to make one, or drop an ISO or a disk image here.
                  </td>
                </tr>
              }
            >
              {(vm) => (
                <tr
                  class={{ selected: selectedId() === vm().config.id }}
                  onClick={() => setSelectedId(vm().config.id)}
                  onDblClick={() => openMachineTab(vm().config.id)}
                >
                  <td>
                    <a href={`#/vms/${vm().config.id}`}>{vm().config.name}</a>
                  </td>
                  <td>
                    <StateBadge state={stateOf(vm())} />
                  </td>
                  <td>{vm().config.osType === "linux" ? "Linux" : "Other"}</td>
                  <td>{vm().config.cpu.count}</td>
                  <td>{vm().config.memoryMib} MiB</td>
                  <td>
                    <Show when={vm().config.disks.length > 0} fallback="-">
                      {formatBytes(vm().diskUsedBytes)} / {formatBytes(vm().diskCapacityBytes)}
                    </Show>
                  </td>
                  <td>{vm().config.firmware.toUpperCase()}</td>
                  <td>{formatDate(vm().record.lastStartedAt)}</td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </Loading>
      <Show when={creating()}>
        {(opened) => (
          <CreateVmDialog
            initial={opened() === true ? undefined : (opened() as { start: Start; file: File })}
            onClose={() => setCreating(false)}
          />
        )}
      </Show>
    </section>
  );
}
