// Virtual networks: the switches of this browser that machines plug their network cards into.

import { For, Loading, Show, createMemo, createSignal, useContext } from "solid-js";
import { type MachineState, type RelayLink } from "@tidemarksh/sdk";
import { parseSubnet, subnetPlan } from "../store/network.ts";
import { type NetworkSummary, type VmSummary } from "../store/store.ts";

import { AppContext } from "../app.tsx";
import { NetworkDialog } from "../components/NetworkDialog.tsx";
import { RelaySettingsPanel } from "../components/RelaySettingsPanel.tsx";
import { StateBadge } from "../components/StateBadge.tsx";
import { nicsText } from "../format.ts";
import { CreateIcon, DeleteIcon, EditIcon } from "../icons.ts";

export function NetworkPage() {
  const app = useContext(AppContext);
  const [selectedId, setSelectedId] = createSignal<string>();
  const [dialog, setDialog] = createSignal<"create" | "edit">();
  const selected = createMemo(() => app.networks().find((network) => network.config.id === selectedId()));
  const stateOf = (vm: VmSummary): MachineState => app.stateOf(vm);
  const machineNames = (network: NetworkSummary) =>
    network.usedBy
      .map((id) => app.vms().find((vm) => vm.config.id === id)?.config.name ?? id)
      .sort((a, b) => a.localeCompare(b))
      .join(", ") || "-";
  const gateway = (network: NetworkSummary) => {
    const subnet = parseSubnet(network.config.subnet);
    return network.config.services && subnet !== undefined ? subnetPlan(subnet).gateway : "-";
  };

  const remove = async (network: NetworkSummary) => {
    if (!window.confirm(`Delete the network "${network.config.name}"?`)) return;
    await app
      .runTask(`Delete network ${network.config.name}`, () => app.store.deleteNetwork(network.config.id))
      .catch(() => {});
    setSelectedId(undefined);
    app.reload();
  };

  return (
    <section class="page">
      <Loading
        fallback={
          <>
            <h1>Network</h1>
            <p class="muted">Loading...</p>
          </>
        }
      >
        <div class="header-row">
          <h1>Network</h1>
          <div class="toolbar">
            <button type="button" disabled={selected() === undefined} onClick={() => setDialog("edit")}>
              <EditIcon />
              Edit
            </button>
            <button
              type="button"
              class="danger"
              disabled={selected() === undefined || selected()!.usedBy.length > 0}
              title={
                selected() !== undefined && selected()!.usedBy.length > 0 ? "Machines are plugged into it" : undefined
              }
              onClick={() => void remove(selected()!)}
            >
              <DeleteIcon />
              Delete
            </button>
            <span class="separator" />
            <button type="button" class="primary" onClick={() => setDialog("create")}>
              <CreateIcon />
              Create network
            </button>
          </div>
        </div>
        <p class="hint">
          A network is a switch in this browser: the machines plugged into it reach each other, in any tab.
        </p>
        <table class="grid">
          <thead>
            <tr>
              <th>Name</th>
              <th>Subnet</th>
              <th>Gateway</th>
              <th>Services</th>
              <th>Internet</th>
              <th>Machines</th>
            </tr>
          </thead>
          <tbody>
            <For each={app.networks()} keyed={(network) => network.config.id}>
              {(network) => (
                <tr
                  class={{ selected: selectedId() === network().config.id }}
                  onClick={() => setSelectedId(network().config.id)}
                  onDblClick={() => {
                    setSelectedId(network().config.id);
                    setDialog("edit");
                  }}
                >
                  <td>{network().config.name}</td>
                  <td>{network().config.subnet}</td>
                  <td>{gateway(network())}</td>
                  <td>{network().config.services ? "DHCP, DNS, gateway" : "Off"}</td>
                  <td>{network().config.internet ? "Through the relay" : "Off"}</td>
                  <td>{machineNames(network())}</td>
                </tr>
              )}
            </For>
          </tbody>
        </table>

        <div class="header-row">
          <h2>Machines</h2>
        </div>
        <table class="grid">
          <thead>
            <tr>
              <th>Machine</th>
              <th>State</th>
              <th>Networks</th>
              <th>Relay</th>
            </tr>
          </thead>
          <tbody>
            <For
              each={app.vms()}
              keyed={(vm) => vm.config.id}
              fallback={
                <tr>
                  <td colspan={4} class="empty">
                    No machines yet.
                  </td>
                </tr>
              }
            >
              {(vm) => (
                <tr>
                  <td>
                    <a href={`#/vms/${vm().config.id}`}>{vm().config.name}</a>
                  </td>
                  <td>
                    <StateBadge state={stateOf(vm())} />
                  </td>
                  <td>{nicsText(vm().config.nics, app.networks())}</td>
                  <td>
                    <RelayLinkText link={app.relayLinks[vm().config.id]} />
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>

        <div class="header-row">
          <h2>Relay</h2>
        </div>
        <RelaySettingsPanel />
        <Show when={dialog()}>
          {(kind) => (
            <NetworkDialog
              network={kind() === "edit" ? selected()?.config : undefined}
              onClose={() => setDialog(undefined)}
            />
          )}
        </Show>
      </Loading>
    </section>
  );
}

/** A running machine's connection to the relay, in words ("-": it has none, or it is not running). */
function RelayLinkText(props: { link: RelayLink | undefined }) {
  const text = () => {
    const link = props.link;
    if (link === undefined) return { text: "-" };
    if (link.state === "unset") return { text: "No relay set", tone: "warning-text" };
    if (link.state === "connecting") return { text: "Connecting..." };
    if (link.state === "connected") return { text: `Connected (Wisp v${link.version})`, tone: "ok-text" };
    if (link.state === "refused") return { text: `Refused: ${link.reason}`, tone: "error-text" };
    return { text: "Not connected; trying again", tone: "warning-text" };
  };
  return <span class={text().tone}>{text().text}</span>;
}
