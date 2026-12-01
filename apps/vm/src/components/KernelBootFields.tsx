// Booting a Linux kernel directly: on or off, the kernel and the initial RAM disk (boot files in the storage), and the
// command line. The creation dialog may also take files from this device, imported when the machine is created (as
// its ISO is); the machine's settings choose among the boot files already imported (Storage).

import { For, Show } from "solid-js";
import { type KindInfo as MachineKind } from "@tidemarksh/sdk";
import { type KernelBoot } from "../store/config.ts";
import { type ImageSummary } from "../store/store.ts";

/** A new setting for a machine of this kind: its serial port as the console. */
export function newKernelBoot(kind: MachineKind): KernelBoot {
  return { kernel: "", initrd: null, cmdline: kind.kernelConsole };
}

/** The value of the choice "a file on this device" (not an image id). */
export const FROM_DEVICE = "device";
const NO_INITRD = "none";

export type BootFileSlot = "kernel" | "initrd";

/** Edits are reported field by field, so the caller changes its store in place. */
export function KernelBootFields(props: {
  boot: KernelBoot | null;
  /** the boot files in the storage */
  bootFiles: ImageSummary[];
  onToggle: (on: boolean) => void;
  onEdit: (change: Partial<KernelBoot>) => void;
  /** given: a file on this device may be chosen, and is reported here */
  onDeviceFile?: (slot: BootFileSlot, file: File | null) => void;
}) {
  const choices = (slot: BootFileSlot) => (
    <>
      <Show when={props.bootFiles.length > 0}>
        <optgroup label="Imported boot files">
          <For each={props.bootFiles} keyed={(file) => file.id}>
            {(file) => <option value={file().id}>{file().name}</option>}
          </For>
        </optgroup>
      </Show>
      <Show when={props.onDeviceFile}>
        <option value={FROM_DEVICE}>A file on this device...</option>
      </Show>
      <Show when={slot === "initrd"}>
        <option value={NO_INITRD}>None</option>
      </Show>
    </>
  );
  const devicePicker = (slot: BootFileSlot, value: string | null) => (
    <Show when={props.onDeviceFile && value === FROM_DEVICE}>
      <input type="file" onChange={(event) => props.onDeviceFile?.(slot, event.currentTarget.files?.[0] ?? null)} />
    </Show>
  );
  return (
    <fieldset class="field">
      <legend>Boot</legend>
      <label>
        <input
          type="checkbox"
          checked={props.boot !== null}
          onChange={(event) => props.onToggle(event.currentTarget.checked)}
        />
        Boot a Linux kernel directly
        <span class="hint">
          Instead of the firmware: the kernel and its initial RAM disk are given the command line. The console is the
          serial port (Text terminal).
          {props.onDeviceFile ? "" : " Import kernels and initial RAM disks on the Storage page."}
        </span>
      </label>
      <Show when={props.boot}>
        {(boot) => (
          <div class="nested-fields">
            <label class="field">
              <span>Kernel</span>
              <select value={boot().kernel} onChange={(event) => props.onEdit({ kernel: event.currentTarget.value })}>
                <option value="" disabled>
                  Choose...
                </option>
                {choices("kernel")}
              </select>
              {devicePicker("kernel", boot().kernel)}
            </label>
            <label class="field">
              <span>Initial RAM disk</span>
              <select
                value={boot().initrd ?? NO_INITRD}
                onChange={(event) => {
                  const value = event.currentTarget.value;
                  props.onEdit({ initrd: value === NO_INITRD ? null : value });
                }}
              >
                {choices("initrd")}
              </select>
              {devicePicker("initrd", boot().initrd)}
            </label>
            <label class="field">
              <span>Command line</span>
              <input
                class="mono"
                value={boot().cmdline}
                onInput={(event) => props.onEdit({ cmdline: event.currentTarget.value })}
              />
            </label>
          </div>
        )}
      </Show>
    </fieldset>
  );
}
