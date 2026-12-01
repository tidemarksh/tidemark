// Overview: what this browser holds and what its running machines use, as cards with charts (as a hypervisor's
// summary page), then the device's and the browser's facts.

import { Loading, Show, createMemo, createSignal, onSettled, refresh, useContext } from "solid-js";
import { type MachineState } from "@tidemarksh/sdk";
import { requestPersistentStorage, storageInfo } from "../store/host.ts";

import { ALLOCATION_SPAN_MS, AppContext } from "../app.tsx";
import { Bars, Donut, LineChart, Meter, type Slice } from "../components/charts.tsx";
import { formatBytes } from "../format.ts";
import { KeepIcon } from "../icons.ts";

/** The states a machine can be in, grouped for the donut, each with its colour. */
const STATE_GROUPS: { label: string; states: MachineState[]; color: string }[] = [
  { label: "Running", states: ["running", "starting"], color: "var(--ok)" },
  { label: "Paused or suspended", states: ["paused", "suspending", "suspended", "stopping"], color: "var(--warning)" },
  { label: "Stopped", states: ["stopped"], color: "var(--chart-neutral)" },
  { label: "Error", states: ["error"], color: "var(--danger)" },
];

/** How often the time axis moves along. */
const TICK_MS = 5_000;

export function OverviewPage() {
  const app = useContext(AppContext);
  const storage = createMemo(() => storageInfo());
  const memoryMib = app.host.memoryGib === undefined ? undefined : app.host.memoryGib * 1024;
  const [now, setNow] = createSignal(Date.now());
  onSettled(() => {
    const timer = setInterval(() => setNow(Date.now()), TICK_MS);
    return () => clearInterval(timer);
  });

  const allocated = () => app.allocation.at(-1) ?? { t: now(), machines: 0, cpus: 0, memoryMib: 0 };
  const states = createMemo((): Slice[] =>
    STATE_GROUPS.map((group) => ({
      label: group.label,
      color: group.color,
      value: app.vms().filter((vm) => group.states.includes(app.stateOf(vm))).length,
    })).filter((slice) => slice.value > 0 || slice.label !== "Error"),
  );
  const disks = createMemo(() => app.images().filter((image) => image.kind === "disk"));
  const isos = createMemo(() => app.images().filter((image) => image.kind === "iso"));
  const diskCapacity = () => disks().reduce((sum, disk) => sum + disk.sizeBytes, 0);
  const diskStored = () => disks().reduce((sum, disk) => sum + disk.usedBytes, 0);
  const isoStored = () => isos().reduce((sum, iso) => sum + iso.usedBytes, 0);
  const networkBars = createMemo(() =>
    app.networks().map((network) => ({
      label: network.config.name,
      value: network.usedBy.length,
      detail: `${network.usedBy.length} ${network.usedBy.length === 1 ? "machine" : "machines"}`,
    })),
  );
  // The time axis runs from when this tab started watching (at least a minute) up to the history's reach.
  const span = () => {
    const first = app.allocation[0]?.t ?? now();
    return Math.min(ALLOCATION_SPAN_MS, Math.max(60_000, now() - first));
  };
  const cpuPoints = () => app.allocation.map((sample) => ({ t: sample.t, v: sample.cpus }));
  const memoryPoints = () => app.allocation.map((sample) => ({ t: sample.t, v: sample.memoryMib }));

  const persist = async () => {
    await requestPersistentStorage();
    void refresh(storage);
  };

  return (
    <section class="page">
      <div class="header-row">
        <h1>Overview</h1>
      </div>
      <Loading fallback={<p class="muted">Loading...</p>}>
        <div class="cards">
          <article class="card">
            <h2>Machines</h2>
            <Donut slices={states()} total={String(app.vms().length)} caption="machines" />
          </article>
          <article class="card">
            <h2>CPU</h2>
            <Meter
              label="Given to running machines"
              value={allocated().cpus}
              max={app.host.threads}
              detail={`${allocated().cpus} of ${app.host.threads ?? "?"} threads`}
            />
            <LineChart
              points={cpuPoints()}
              now={now()}
              spanMs={span()}
              max={app.host.threads}
              color="var(--chart-cpu)"
              format={(value) => `${Math.round(value)}`}
              caption="vCPUs given to running machines over time"
            />
          </article>
          <article class="card">
            <h2>Memory</h2>
            <Meter
              label="Given to running machines"
              value={allocated().memoryMib}
              max={memoryMib}
              detail={`${formatBytes(allocated().memoryMib * 2 ** 20)} of ${memoryMib === undefined ? "?" : `about ${formatBytes(memoryMib * 2 ** 20)}`}`}
            />
            <LineChart
              points={memoryPoints()}
              now={now()}
              spanMs={span()}
              max={memoryMib}
              color="var(--chart-memory)"
              format={(value) => formatBytes(value * 2 ** 20).replace(".0 ", " ")}
              caption="Memory given to running machines over time"
            />
          </article>
          <article class="card">
            <h2>Storage</h2>
            <Meter
              label="Used by this site"
              value={storage().usageBytes ?? 0}
              max={storage().quotaBytes}
              detail={`${formatBytes(storage().usageBytes)} of ${formatBytes(storage().quotaBytes)}`}
            />
            <Meter
              label="Disks: written of their capacity"
              value={diskStored()}
              max={diskCapacity() || undefined}
              detail={`${formatBytes(diskStored())} of ${formatBytes(diskCapacity())} (${disks().length})`}
            />
            <Meter
              label="ISO images"
              value={isoStored()}
              max={storage().usageBytes || undefined}
              detail={`${formatBytes(isoStored())} (${isos().length})`}
            />
            <p class="hint">
              <Show
                when={storage().persisted}
                fallback={
                  <>
                    The browser may delete this storage when space runs low.{" "}
                    <button type="button" onClick={() => void persist()}>
                      <KeepIcon />
                      Ask to keep it
                    </button>
                  </>
                }
              >
                The browser keeps this storage.
              </Show>
            </p>
          </article>
          <article class="card">
            <h2>Networks</h2>
            <Bars items={networkBars()} color="var(--chart-network)" />
          </article>
          <article class="card">
            <h2>This device and browser</h2>
            <dl class="summary compact">
              <dt>Hardware threads</dt>
              <dd>{app.host.threads ?? "Unknown"}</dd>
              <dt>Memory</dt>
              <dd>
                {app.host.memoryGib === undefined
                  ? "Unknown (only Chromium-based browsers tell)"
                  : `About ${app.host.memoryGib} GiB`}
              </dd>
              <dt>Shared memory</dt>
              <dd>
                {app.host.crossOriginIsolated ? "Available to workers" : "Not available: not cross-origin isolated"}
              </dd>
              <dt>64-bit memory</dt>
              <dd>{app.host.memory64 ? "Available" : "Not available"}</dd>
              <dt>User agent</dt>
              <dd class="small">{app.host.userAgent}</dd>
            </dl>
          </article>
        </div>
      </Loading>
    </section>
  );
}
