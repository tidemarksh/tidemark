// A machine's network cards: one row per card (the network it is plugged into, its MAC address), add and remove.
// The same editor serves the creation dialog and the machine's hardware settings.

import { For, Show } from "solid-js";
import { LIMITS, newMac, type Nic } from "../store/config.ts";
import { type NetworkSummary } from "../store/store.ts";

import { AddIcon, RemoveIcon } from "../icons.ts";

export function NicEditor(props: {
  nics: Nic[];
  networks: NetworkSummary[];
  /** MAC addresses used by other machines, so a new card gets one of its own. */
  otherMacs: string[];
  /** Edits are reported one by one, so the caller changes its store in place (a new array would redraw every row). */
  onAdd: (nic: Nic) => void;
  onPlug: (index: number, network: string) => void;
  onRemove: (index: number) => void;
}) {
  const add = () => {
    const taken = [...props.otherMacs, ...props.nics.map((nic) => nic.mac)];
    props.onAdd({ network: props.networks[0]?.config.id ?? "", mac: newMac(taken) });
  };

  return (
    <div class="nics">
      <Show when={props.nics.length > 0} fallback={<p class="muted">No network cards: the machine has no network.</p>}>
        <table class="grid">
          <thead>
            <tr>
              <th>Card</th>
              <th>Network</th>
              <th>MAC address</th>
              <th />
            </tr>
          </thead>
          <tbody>
            <For each={props.nics}>
              {(nic, index) => (
                <tr>
                  <td>eth{index()}</td>
                  <td>
                    <select value={nic.network} onChange={(event) => props.onPlug(index(), event.currentTarget.value)}>
                      <For each={props.networks} keyed={(network) => network.config.id}>
                        {(network) => (
                          <option value={network().config.id}>
                            {network().config.name} ({network().config.subnet})
                          </option>
                        )}
                      </For>
                    </select>
                  </td>
                  <td class="mono">{nic.mac}</td>
                  <td class="actions">
                    <button type="button" onClick={() => props.onRemove(index())}>
                      <RemoveIcon />
                      Remove
                    </button>
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </Show>
      <div class="toolbar">
        <button
          type="button"
          disabled={props.nics.length >= LIMITS.maxNics || props.networks.length === 0}
          onClick={add}
        >
          <AddIcon />
          Add network card
        </button>
      </div>
    </div>
  );
}
