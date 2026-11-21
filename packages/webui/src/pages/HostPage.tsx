import { Loading, Show, createMemo, refresh, useContext } from "solid-js";
import { requestPersistentStorage, storageInfo } from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { formatBytes } from "../format.ts";
import { KeepIcon } from "../icons.ts";

export function HostPage() {
  const app = useContext(AppContext);
  const storage = createMemo(() => storageInfo());
  const running = createMemo(() => app.vms().filter((vm) => app.running[vm.config.id] !== undefined));
  const allocatedCpus = createMemo(() => running().reduce((sum, vm) => sum + vm.config.cpu.count, 0));
  const allocatedMemoryMib = createMemo(() => running().reduce((sum, vm) => sum + vm.config.memoryMib, 0));
  const memoryMib = app.host.memoryGib === undefined ? undefined : app.host.memoryGib * 1024;

  const persist = async () => {
    await requestPersistentStorage();
    void refresh(storage);
  };

  return (
    <section class="page">
      <div class="header-row">
        <h1>This device</h1>
      </div>
      <Loading fallback={<p class="muted">Loading...</p>}>
        <h2>Resources</h2>
        <dl class="summary">
          <dt>Hardware threads</dt>
          <dd>{app.host.threads ?? "Unknown"}</dd>
          <dt>Memory</dt>
          <dd>
            {app.host.memoryGib === undefined
              ? "Unknown (only Chromium-based browsers tell)"
              : `About ${app.host.memoryGib} GiB`}
          </dd>
          <dt>Running machines</dt>
          <dd>{running().length}</dd>
          <dt>Given to running machines</dt>
          <dd>
            {/* One item: the summary row lays out its children with gaps. */}
            <span>
              <span class={{ over: app.host.threads !== undefined && allocatedCpus() > app.host.threads }}>
                {allocatedCpus()} vCPUs
              </span>
              {", "}
              <span class={{ over: memoryMib !== undefined && allocatedMemoryMib() > memoryMib }}>
                {allocatedMemoryMib()} MiB
              </span>
            </span>
          </dd>
        </dl>
        <h2>Storage</h2>
        <dl class="summary">
          <dt>Used</dt>
          <dd>{formatBytes(storage().usageBytes)}</dd>
          <dt>Available to this site</dt>
          <dd>{formatBytes(storage().quotaBytes)}</dd>
          <dt>Kept by the browser</dt>
          <dd>
            <Show
              when={storage().persisted}
              fallback={
                <>
                  No: the browser may delete it when space runs low.{" "}
                  <button type="button" onClick={() => void persist()}>
                    <KeepIcon />
                    Ask to keep it
                  </button>
                </>
              }
            >
              Yes
            </Show>
          </dd>
        </dl>
        <h2>This browser</h2>
        <dl class="summary">
          <dt>Shared memory</dt>
          <dd>
            {app.host.crossOriginIsolated
              ? "Available to workers"
              : "Not available: the page is not cross-origin isolated"}
          </dd>
          <dt>64-bit WebAssembly memory</dt>
          <dd>{app.host.memory64 ? "Available" : "Not available"}</dd>
          <dt>User agent</dt>
          <dd class="small">{app.host.userAgent}</dd>
        </dl>
      </Loading>
    </section>
  );
}
