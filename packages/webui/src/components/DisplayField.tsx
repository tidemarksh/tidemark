// A machine's display, as one list (as Proxmox VE's Display): a screen through the standard VGA or a virtio GPU, or
// the serial terminal only. (An arm64 machine has no standard VGA.)

import { Show } from "solid-js";
import type { Arch, DisplayMode, ScreenDevice } from "@tidemarksh/runtime";

type Choice = "vga" | "virtio" | "virgl" | "terminal";

export function DisplayField(props: {
  arch?: Arch;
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
        <Show when={props.arch !== "arm64"}>
          <option value="vga">Standard VGA</option>
        </Show>
        <option value="virtio">VirtIO-GPU</option>
        <option value="virgl">VirGL GPU</option>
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
