// Virtual networks: the switches of this browser that machines plug their network cards into.

import { For, Loading, Show, createMemo, createSignal, useContext } from "solid-js";
import { type MachineState, type NetworkSummary, type VmSummary, parseSubnet, subnetPlan } from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { NetworkDialog } from "../components/NetworkDialog.tsx";
import { StateBadge } from "../components/StateBadge.tsx";
import { nicsText } from "../format.ts";
import { CreateIcon, DeleteIcon, EditIcon } from "../icons.ts";

export function NetworkPage() {
  const app = useContext(AppContext);
  const [selectedId, setSelectedId] = createSignal<string>();
  const [dialog, setDialog] = createSignal<"create" | "edit">();
  const selected = createMemo(() => app.networks().find((network) => network.config.id === selectedId()));
  const stateOf = (vm: VmSummary): MachineState => app.running[vm.config.id] ?? "stopped";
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
            </tr>
          </thead>
          <tbody>
            <For
              each={app.vms()}
              keyed={(vm) => vm.config.id}
              fallback={
                <tr>
                  <td colspan={3} class="empty">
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
                </tr>
              )}
            </For>
          </tbody>
        </table>

        <div class="header-row">
          <h2>Relay</h2>
        </div>
        <dl class="summary">
          <dt>Relay</dt>
          <dd>Not set</dd>
          <dt>What it does</dt>
          <dd>Carries the networks' connections out to the internet, which a browser cannot open by itself.</dd>
          <dt>Kind</dt>
          <dd>Not decided: a browser extension, or a server you run yourself</dd>
        </dl>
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
