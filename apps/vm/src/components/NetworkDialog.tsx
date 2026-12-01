// Create or edit a virtual network.

import { For, Show, createMemo, createSignal, createStore, onSettled, snapshot, untrack, useContext } from "solid-js";
import {
  NETWORK_LIMITS,
  type NetworkConfig,
  newNetworkConfig,
  parseSubnet,
  subnetPlan,
  validateNetworkConfig,
} from "../store/network.ts";
import { readRelaySettings } from "../store/relay.ts";

import { AppContext } from "../app.tsx";
import { CancelIcon, CreateIcon, SaveIcon } from "../icons.ts";

export function NetworkDialog(props: {
  /** The network to edit; a new one when absent. */
  network?: NetworkConfig;
  onClose: () => void;
}) {
  const app = useContext(AppContext);
  const editing = untrack(() => props.network !== undefined);
  const others = createMemo(() =>
    app
      .networks()
      .map((network) => network.config)
      .filter((config) => config.id !== props.network?.id),
  );
  const [draft, setDraft] = createStore<NetworkConfig>(
    structuredClone(
      untrack(
        () =>
          (props.network && snapshot(props.network)) ??
          newNetworkConfig(
            crypto.randomUUID(),
            "",
            app.networks().map((network) => network.config.subnet),
          ),
      ),
    ),
  );
  const [busy, setBusy] = createSignal(false);
  const validation = createMemo(() => validateNetworkConfig(draft, others()));
  const plan = createMemo(() => {
    const subnet = parseSubnet(draft.subnet);
    return subnet === undefined ? undefined : subnetPlan(subnet);
  });
  let dialog: HTMLDialogElement | undefined;

  onSettled(() => {
    dialog?.showModal();
  });

  const close = () => dialog?.close();

  const save = async () => {
    const config = structuredClone(snapshot(draft)) as NetworkConfig;
    config.name = config.name.trim();
    config.subnet = config.subnet.trim();
    setBusy(true);
    try {
      await app.runTask(`${editing ? "Save" : "Create"} network ${config.name}`, () =>
        editing ? app.store.updateNetwork(config) : app.store.createNetwork(config),
      );
      app.reload();
      close();
    } catch {
      setBusy(false);
    }
  };

  return (
    <dialog class="window form-dialog" ref={(element) => (dialog = element)} onClose={() => props.onClose()}>
      <header>
        <h2>{editing ? "Edit network" : "Create a network"}</h2>
      </header>
      <section class="dialog-body">
        <label class="field">
          <span>Name</span>
          <input
            value={draft.name}
            maxlength={NETWORK_LIMITS.nameLength}
            placeholder="Lab"
            onInput={(event) => setDraft((d) => void (d.name = event.currentTarget.value))}
          />
        </label>
        <label class="field">
          <span>Subnet</span>
          <input
            value={draft.subnet}
            placeholder="10.0.2.0/24"
            onInput={(event) => setDraft((d) => void (d.subnet = event.currentTarget.value))}
          />
          <Show when={plan()}>
            {(shown) => (
              <span class="hint">
                Gateway {shown().gateway}; DHCP hands out {shown().firstLease} to {shown().lastLease}.
              </span>
            )}
          </Show>
        </label>
        <fieldset class="field">
          <legend>Services</legend>
          <label>
            <input
              type="checkbox"
              checked={draft.services}
              onChange={(event) => setDraft((d) => void (d.services = event.currentTarget.checked))}
            />
            Tidemark serves the network
            <span class="hint">DHCP, DNS, and a gateway at the subnet's first address. Off: the guests set it up.</span>
          </label>
          <label>
            <input
              type="checkbox"
              checked={draft.internet}
              onChange={(event) => setDraft((d) => void (d.internet = event.currentTarget.checked))}
            />
            Out to the internet through the relay
            <span class="hint">
              {readRelaySettings() === null
                ? "No relay is set yet: set one below the networks on the Network page."
                : "The guests' connections go out through this browser's relay, which sees where they go."}
            </span>
          </label>
        </fieldset>
        <label class="field">
          <span>Notes</span>
          <textarea
            rows={3}
            value={draft.notes}
            onInput={(event) => setDraft((d) => void (d.notes = event.currentTarget.value))}
          />
        </label>
        <Show when={validation().errors.length + validation().warnings.length > 0}>
          <ul class="messages">
            <For each={validation().errors}>{(message) => <li class="error">{message}</li>}</For>
            <For each={validation().warnings}>{(message) => <li class="warning">{message}</li>}</For>
          </ul>
        </Show>
      </section>
      <footer>
        <button type="button" onClick={close}>
          <CancelIcon />
          Cancel
        </button>
        <button
          type="button"
          class="primary"
          disabled={busy() || validation().errors.length > 0}
          onClick={() => void save()}
        >
          {editing ? <SaveIcon /> : <CreateIcon />}
          {editing ? "Save" : "Create"}
        </button>
      </footer>
    </dialog>
  );
}
