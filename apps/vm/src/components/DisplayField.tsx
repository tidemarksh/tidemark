// A machine's display, as one list (as Proxmox VE's Display): a screen through the standard VGA or a virtio GPU, or
// the serial terminal only, as the machine's kind offers them.

import { Show } from "solid-js";
import { type KindInfo as MachineKind } from "@tidemarksh/sdk";
import { type DisplayMode, type ScreenDevice } from "../store/config.ts";

type Choice = "vga" | "virtio" | "virgl" | "terminal";

export function DisplayField(props: {
  /** the machine's kind: the screens it has */
  kind: MachineKind;
  display: DisplayMode;
  screenDevice: ScreenDevice;
  onChange: (display: DisplayMode, screenDevice: ScreenDevice) => void;
}) {
  const value = (): Choice => (props.display === "terminal" ? "terminal" : props.screenDevice);
  return (
    <label class="field">
      <span>Display</span>
      <select
        value={value()}
        onChange={(event) => {
          const choice = event.currentTarget.value as Choice;
          if (choice === "terminal") props.onChange("terminal", props.screenDevice);
          else props.onChange("screen", choice);
        }}
      >
        <Show when={props.kind.screens.includes("vga")}>
          <option value="vga">Standard VGA</option>
        </Show>
        <Show when={props.kind.screens.includes("virtio")}>
          <option value="virtio">VirtIO-GPU</option>
        </Show>
        <Show when={props.kind.screens.includes("virgl")}>
          <option value="virgl">VirGL GPU</option>
        </Show>
        <option value="terminal">Serial terminal only</option>
      </select>
      <span class="hint">
        {value() === "virtio"
          ? "Follows the window's size by itself; needs the guest's virtio_gpu driver (Linux has it)."
          : value() === "virgl"
            ? "VirtIO-GPU with OpenGL: the guest's Mesa draws through the browser's WebGL2. Suspend is refused while it is in use."
            : value() === "vga"
              ? "Works with every OS and firmware."
              : "No screen: the serial console in a text terminal."}
      </span>
    </label>
  );
}
