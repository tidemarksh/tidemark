// The firmware's boot order (`design/screen-ja.md` 4.5): the kinds of devices it tries, in order. A kind can be moved
// up or down, or left out.

import { For } from "solid-js";
import { BOOT_DEVICES, type BootDevice } from "@tidemarksh/runtime";

import { EarlierIcon, LaterIcon } from "../icons.ts";

const LABELS: Record<BootDevice, string> = { disk: "Disks", cdrom: "CD/DVD drives", network: "Network (PXE)" };

export function BootOrderFields(props: { order: BootDevice[]; onChange: (order: BootDevice[]) => void }) {
  // the kinds in use, in order, then the ones left out
  const rows = () => [...props.order, ...BOOT_DEVICES.filter((kind) => !props.order.includes(kind))];
  const move = (kind: BootDevice, by: number) => {
    const order = [...props.order];
    const at = order.indexOf(kind);
    const to = at + by;
    if (at < 0 || to < 0 || to >= order.length) return;
    [order[at], order[to]] = [order[to], order[at]];
    props.onChange(order);
  };
  const toggle = (kind: BootDevice, on: boolean) =>
    props.onChange(on ? [...props.order, kind] : props.order.filter((other) => other !== kind));
  return (
    <fieldset class="field">
      <legend>Boot order</legend>
      <For each={rows()} keyed={false}>
        {(kind) => (
          <div class="field-row">
            <label>
              <input
                type="checkbox"
                checked={props.order.includes(kind())}
                onChange={(event) => toggle(kind(), event.currentTarget.checked)}
              />
              {LABELS[kind()]}
            </label>
            <button
              type="button"
              title="Earlier"
              disabled={props.order.indexOf(kind()) <= 0}
              onClick={() => move(kind(), -1)}
            >
              <EarlierIcon />
            </button>
            <button
              type="button"
              title="Later"
              disabled={!props.order.includes(kind()) || props.order.indexOf(kind()) === props.order.length - 1}
              onClick={() => move(kind(), 1)}
            >
              <LaterIcon />
            </button>
          </div>
        )}
      </For>
      <span class="hint">The firmware tries these in this order. With an empty disk, it goes on to the next.</span>
    </fieldset>
  );
}
