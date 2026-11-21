import type { MachineState } from "@tidemarksh/runtime";

import { STATE_LABELS } from "../format.ts";

/** A machine's state as a coloured dot and its name, the same wherever a state is shown. */
export function StateBadge(props: { state: MachineState; label?: string }) {
  return (
    <span class="status">
      <span class={["dot", props.state]} />
      {props.label ?? STATE_LABELS[props.state]}
    </span>
  );
}
