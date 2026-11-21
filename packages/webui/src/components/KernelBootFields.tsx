// Booting a Linux kernel directly: on or off, and the kernel's URL, the initial RAM disk's URL and the command line.
// The same fields serve the creation dialog (under Advanced) and the machine's settings.

import { Show } from "solid-js";
import type { KernelBoot } from "@tidemarksh/runtime";

/** A new setting: the serial port as the console. */
export const NEW_KERNEL_BOOT: KernelBoot = { kernel: "", initrd: "", cmdline: "console=ttyS0" };

/** Edits are reported field by field, so the caller changes its store in place. */
export function KernelBootFields(props: {
  boot: KernelBoot | null;
  onToggle: (on: boolean) => void;
  onEdit: (change: Partial<KernelBoot>) => void;
}) {
  const edit = (change: Partial<KernelBoot>) => props.onEdit(change);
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
          Instead of the firmware: the kernel and its initial RAM disk are read from their URLs at every start. The
          console is the serial port (Text terminal).
        </span>
      </label>
      <Show when={props.boot}>
        {(boot) => (
          <div class="nested-fields">
            <label class="field">
              <span>Kernel URL</span>
              <input
                type="url"
                placeholder="https://.../vmlinuz"
                value={boot().kernel}
                onInput={(event) => edit({ kernel: event.currentTarget.value })}
              />
            </label>
            <label class="field">
              <span>Initial RAM disk URL</span>
              <input
                type="url"
                placeholder="Optional"
                value={boot().initrd}
                onInput={(event) => edit({ initrd: event.currentTarget.value })}
              />
            </label>
            <label class="field">
              <span>Command line</span>
              <input
                class="mono"
                value={boot().cmdline}
                onInput={(event) => edit({ cmdline: event.currentTarget.value })}
              />
            </label>
          </div>
        )}
      </Show>
    </fieldset>
  );
}
