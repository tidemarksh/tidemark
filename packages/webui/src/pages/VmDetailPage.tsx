import { useNavigate, useParams } from "@solidjs/router";
import {
  For,
  Loading,
  Match,
  Show,
  Switch,
  createMemo,
  createSignal,
  createStore,
  onSettled,
  snapshot,
  untrack,
  useContext,
} from "solid-js";
import {
  type Firmware,
  LIMITS,
  type ImageSummary,
  type VmConfig,
  type VmSummary,
  validateVmConfig,
  madeCloudInitFiles,
} from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { DisplayField } from "../components/DisplayField.tsx";
import { BootOrderFields } from "../components/BootOrderFields.tsx";
import { CloudInitFields, NEW_CLOUD_INIT } from "../components/CloudInitFields.tsx";
import { GuestDataFields } from "../components/GuestDataFields.tsx";
import { KernelBootFields, newKernelBoot } from "../components/KernelBootFields.tsx";
import { NicEditor } from "../components/NicEditor.tsx";
import { StateBadge } from "../components/StateBadge.tsx";
import { VmActions } from "../components/VmActions.tsx";
import { formatBytes, formatDate, nicsText, openMachineTab } from "../format.ts";
import { machineKind, machineKinds } from "../wasm.ts";
import {
  AddIcon,
  CloudInitIcon,
  EjectIcon,
  HardwareIcon,
  ImportFileIcon,
  LogIcon,
  OptionsIcon,
  RemoveIcon,
  SaveIcon,
  SummaryIcon,
} from "../icons.ts";
import { ImportImageDialog } from "../components/ImportImageDialog.tsx";

const TABS = ["Summary", "Hardware", "Options", "Cloud-Init", "Log"] as const;
const TAB_ICONS = {
  Summary: SummaryIcon,
  Hardware: HardwareIcon,
  Options: OptionsIcon,
  "Cloud-Init": CloudInitIcon,
  Log: LogIcon,
} as const;

const isStopped = (state: string | undefined) => state === undefined || state === "suspended";
type Tab = (typeof TABS)[number];

export function VmDetailPage() {
  const app = useContext(AppContext);
  const params = useParams<{ id: string }>();
  const navigate = useNavigate();
  const [tab, setTab] = createSignal<Tab>("Summary");
  const vm = createMemo(() => app.vms().find((candidate) => candidate.config.id === params.id));

  return (
    <section class="page">
      <Loading fallback={<p class="muted">Loading...</p>}>
        <Show when={vm()} fallback={<p>No such machine.</p>}>
          {(found) => (
            <>
              <div class="header-row">
                <h1>{found().config.name}</h1>
                <div class="toolbar">
                  <VmActions vm={found()} onDeleted={() => navigate("/")} />
                </div>
              </div>
              <div class="tabs" role="tablist">
                <For each={TABS}>
                  {(name) => {
                    const Icon = TAB_ICONS[name];
                    return (
                      <button
                        type="button"
                        role="tab"
                        aria-selected={tab() === name ? "true" : "false"}
                        class={{ selected: tab() === name }}
                        onClick={() => setTab(name)}
                      >
                        <Icon />
                        {name}
                      </button>
                    );
                  }}
                </For>
              </div>
              <Switch>
                <Match when={tab() === "Summary"}>
                  <Summary vm={found()} />
                </Match>
                <Match when={tab() === "Hardware"}>
                  <Hardware vm={found()} />
                </Match>
                <Match when={tab() === "Options"}>
                  <Options vm={found()} />
                </Match>
                <Match when={tab() === "Cloud-Init"}>
                  <CloudInit vm={found()} />
                </Match>
                <Match when={tab() === "Log"}>
                  <dl class="summary">
                    <dt>Created</dt>
                    <dd>{formatDate(found().record.createdAt)}</dd>
                    <dt>Last started</dt>
                    <dd>{formatDate(found().record.lastStartedAt)}</dd>
                  </dl>
                  <p class="hint">The machine's own log is shown in its tab while it runs.</p>
                </Match>
              </Switch>
            </>
          )}
        </Show>
      </Loading>
    </section>
  );
}

function Summary(props: { vm: VmSummary }) {
  const app = useContext(AppContext);
  const state = () => app.stateOf(props.vm);
  const imageName = (id: string | null) =>
    id === null ? "Empty" : (app.images().find((image) => image.id === id)?.name ?? "Missing image");

  const preview = () => app.previews[props.vm.config.id];
  const stopped = () => isStopped(app.running[props.vm.config.id]);

  // The screen is as tall as the settings beside it and as wide as a monitor of that height: the picture's own
  // proportions while one is shown, 4:3 otherwise.
  const [factsHeight, setFactsHeight] = createSignal(320);
  const [pictureRatio, setPictureRatio] = createSignal<number>();
  const ratio = () => (!stopped() && preview()?.url !== undefined && pictureRatio()) || 4 / 3;
  let facts: HTMLDListElement | undefined;
  onSettled(() => {
    if (facts === undefined) return;
    const observer = new ResizeObserver(([entry]) => {
      const height = Math.round(entry.borderBoxSize[0].blockSize);
      requestAnimationFrame(() => setFactsHeight(height));
    });
    observer.observe(facts);
    return () => observer.disconnect();
  });

  return (
    <div class="summary-layout">
      <dl class="summary" ref={(element) => (facts = element)}>
        <dt>State</dt>
        <dd>
          <StateBadge state={state()} />
        </dd>
        <dt>CPU</dt>
        <Show
          when={!machineKind(props.vm.config.machine).light}
          fallback={
            <dd>
              {props.vm.config.cpu.count} x {machineKind(props.vm.config.machine).name} (light: Tidemark's Linux kernel)
            </dd>
          }
        >
          <dd>
            {props.vm.config.cpu.count} x {cpuModelOf(props.vm.config.machine, props.vm.config.cpu.model)}
            {props.vm.config.cpu.features.length > 0
              ? ` + ${props.vm.config.cpu.features.join(", ").toUpperCase()}`
              : ""}
            {machineKinds().length > 1 ? ` (${machineKind(props.vm.config.machine).name})` : ""}
          </dd>
        </Show>
        <dt>Memory</dt>
        <dd>{props.vm.config.memoryMib} MiB</dd>
        <dt>Disks</dt>
        <dd>
          <Show when={props.vm.config.disks.length > 0} fallback="None">
            {formatBytes(props.vm.diskUsedBytes)} used of {formatBytes(props.vm.diskCapacityBytes)}
          </Show>
        </dd>
        <dt>CD/DVD</dt>
        <dd>{props.vm.config.cdroms.map(imageName).join(", ") || "None"}</dd>
        <dt>Boot</dt>
        <dd>
          <Show when={props.vm.config.kernelBoot} fallback={`Firmware (${props.vm.config.firmware.toUpperCase()})`}>
            {(boot) => (
              <span class="ellipsis" title={boot().cmdline}>
                Linux kernel directly: {imageName(boot().kernel)}
                {boot().initrd === null ? "" : ` with ${imageName(boot().initrd)}`}
              </span>
            )}
          </Show>
        </dd>
        <dt>Network</dt>
        <dd>{nicsText(props.vm.config.nics, app.networks())}</dd>
        <dt>Display</dt>
        <dd>
          {props.vm.config.display === "terminal"
            ? "Serial terminal only"
            : props.vm.config.screenDevice === "virtio"
              ? "VirtIO-GPU"
              : props.vm.config.screenDevice === "virgl"
                ? "VirGL GPU"
                : "Standard VGA"}
        </dd>
        <dt>Notes</dt>
        <dd>{props.vm.config.notes || "-"}</dd>
      </dl>
      {/* The machine's screen. A click opens its console, as the Console button does (a stopped machine stays so). */}
      <button
        type="button"
        class="screen-preview"
        style={{ height: `${factsHeight()}px`, "aspect-ratio": String(ratio()) }}
        title="Open the console"
        onClick={() => openMachineTab(props.vm.config.id)}
      >
        <Switch>
          <Match when={!stopped() && preview()?.url}>
            {(url) => (
              <img
                src={url()}
                alt={`The screen of ${props.vm.config.name}`}
                onLoad={(event) =>
                  setPictureRatio(event.currentTarget.naturalWidth / event.currentTarget.naturalHeight)
                }
              />
            )}
          </Match>
          <Match when={!stopped() && preview()?.text !== undefined}>
            <pre class="terminal-preview">{preview()!.text}</pre>
          </Match>
          <Match when={!stopped()}>
            <span class="muted">Waiting for the screen...</span>
          </Match>
          <Match when={stopped()}>
            <span class="muted">{state() === "suspended" ? "Suspended" : "Stopped"}</span>
          </Match>
        </Switch>
      </button>
    </div>
  );
}

/** Editing a machine's settings. Allowed only while it is stopped: a running machine keeps the settings it started with. */
function SettingsEditor(props: { vm: VmSummary; children: (edit: Editor) => unknown }) {
  return <>{props.children(useEditor(() => props.vm))}</>;
}

interface Editor {
  draft: VmConfig;
  change: (apply: (draft: VmConfig) => void) => void;
  locked: () => boolean;
  /** the machine is suspended (what locks it) */
  suspended: () => boolean;
  messages: () => { errors: string[]; warnings: string[] };
  save: () => Promise<void>;
  saved: () => boolean;
}

function useEditor(vm: () => VmSummary): Editor {
  const app = useContext(AppContext);
  // The draft starts from the saved settings and stays apart from them: the list is read again whenever any machine
  // starts or stops, which must not throw away what the user is typing. After a save the draft equals what was saved.
  const [draft, setDraft] = createStore<VmConfig>(structuredClone(untrack(() => snapshot(vm().config))));
  const [saved, setSaved] = createSignal(false);
  // (running, or suspended: a suspended machine keeps its hardware until it is started or its state discarded)
  const locked = () => app.stateOf(vm()) !== "stopped";
  const messages = createMemo(() =>
    validateVmConfig(draft, {
      kind: machineKind(draft.machine),
      otherNames: app
        .vms()
        .filter((other) => other.config.id !== vm().config.id)
        .map((other) => other.config.name),
      hostThreads: app.host.threads,
      hostMemoryMib: app.host.memoryGib === undefined ? undefined : app.host.memoryGib * 1024,
      networkIds: app.networks().map((network) => network.config.id),
      otherMacs: app
        .vms()
        .filter((other) => other.config.id !== vm().config.id)
        .flatMap((other) => other.config.nics.map((nic) => nic.mac)),
    }),
  );
  return {
    draft,
    change: (apply) => {
      setSaved(false);
      setDraft((d) => {
        apply(d);
      });
    },
    locked,
    suspended: () => app.stateOf(vm()) === "suspended",
    messages,
    saved,
    save: async () => {
      const config = structuredClone(snapshot(draft)) as VmConfig;
      await app.runTask(`Save ${config.name}`, () => app.store.updateVm(config)).catch(() => {});
      setSaved(true);
      app.reload();
    },
  };
}

function SaveBar(props: { editor: Editor }) {
  return (
    <>
      <Show when={props.editor.messages().errors.length + props.editor.messages().warnings.length > 0}>
        <ul class="messages">
          <For each={props.editor.messages().errors}>{(message) => <li class="error">{message}</li>}</For>
          <For each={props.editor.messages().warnings}>{(message) => <li class="warning">{message}</li>}</For>
        </ul>
      </Show>
      <div class="toolbar">
        <Show when={props.editor.locked()}>
          <span class="hint">
            {props.editor.suspended()
              ? "The machine is suspended: start it, or power it off to discard its saved state, to change its settings."
              : "Stop the machine to change its settings."}
          </span>
        </Show>
        <Show when={props.editor.saved()}>
          <span class="hint">Saved.</span>
        </Show>
        <button
          type="button"
          class="primary"
          disabled={props.editor.locked() || props.editor.messages().errors.length > 0}
          onClick={() => void props.editor.save()}
        >
          <SaveIcon />
          Save
        </button>
      </div>
    </>
  );
}

function Hardware(props: { vm: VmSummary }) {
  const app = useContext(AppContext);
  return (
    <SettingsEditor vm={props.vm}>
      {(editor) => (
        <fieldset class="form" disabled={editor.locked()}>
          <label class="field" hidden={machineKind(editor.draft.machine).light}>
            <span>CPU model</span>
            <select
              value={cpuModelOf(editor.draft.machine, editor.draft.cpu.model)}
              disabled={machineKind(editor.draft.machine).cpuModels.length < 2}
              onChange={(event) => editor.change((d) => void (d.cpu.model = event.currentTarget.value))}
            >
              <For each={machineKind(editor.draft.machine).cpuModels}>
                {(model) => <option value={model}>{model}</option>}
              </For>
            </select>
          </label>
          <label class="field">
            <span>vCPUs</span>
            <input
              type="number"
              min={LIMITS.minCpus}
              max={LIMITS.maxCpus}
              value={editor.draft.cpu.count}
              onInput={(event) => editor.change((d) => void (d.cpu.count = Number(event.currentTarget.value)))}
            />
          </label>
          <label class="field">
            <span>Memory (MiB)</span>
            <input
              type="number"
              min={LIMITS.minMemoryMib}
              max={LIMITS.maxMemoryMib}
              step={256}
              value={editor.draft.memoryMib}
              onInput={(event) => editor.change((d) => void (d.memoryMib = Number(event.currentTarget.value)))}
            />
          </label>
          <fieldset class="field">
            <legend>Network cards</legend>
            <NicEditor
              nics={editor.draft.nics}
              networks={app.networks()}
              otherMacs={app
                .vms()
                .filter((other) => other.config.id !== props.vm.config.id)
                .flatMap((other) => other.config.nics.map((nic) => nic.mac))}
              onAdd={(nic) => editor.change((d) => void d.nics.push(nic))}
              onPlug={(index, network) => editor.change((d) => void (d.nics[index].network = network))}
              onRemove={(index) => editor.change((d) => void d.nics.splice(index, 1))}
            />
          </fieldset>
          <fieldset class="field" hidden={machineKind(editor.draft.machine).light}>
            <legend>CD/DVD drives</legend>
            <CdromEditor
              cdroms={editor.draft.cdroms}
              isos={app.images().filter((image) => image.kind === "iso")}
              onChange={(apply) => editor.change((d) => apply(d.cdroms))}
            />
          </fieldset>
          <Show when={!machineKind(editor.draft.machine).light}>
            <DisplayField
              kind={machineKind(editor.draft.machine)}
              display={editor.draft.display}
              screenDevice={editor.draft.screenDevice}
              onChange={(display, screenDevice) =>
                editor.change((d) => {
                  d.display = display;
                  d.screenDevice = screenDevice;
                })
              }
            />
          </Show>
          <SaveBar editor={editor} />
        </fieldset>
      )}
    </SettingsEditor>
  );
}

function Options(props: { vm: VmSummary }) {
  const app = useContext(AppContext);
  return (
    <SettingsEditor vm={props.vm}>
      {(editor) => (
        <fieldset class="form" disabled={editor.locked()}>
          <label class="field">
            <span>Name</span>
            <input
              value={editor.draft.name}
              maxlength={LIMITS.nameLength}
              onInput={(event) => editor.change((d) => void (d.name = event.currentTarget.value))}
            />
          </label>
          <Show when={!machineKind(editor.draft.machine).light}>
            <label class="field">
              <span>Firmware</span>
              <select
                value={editor.draft.firmware}
                disabled={machineKind(editor.draft.machine).firmware.length < 2}
                onChange={(event) => editor.change((d) => void (d.firmware = event.currentTarget.value as Firmware))}
              >
                <For each={machineKind(editor.draft.machine).firmware}>
                  {(f) => <option value={f}>{f === "uefi" ? "UEFI" : "BIOS"}</option>}
                </For>
              </select>
            </label>
            <BootOrderFields
              order={editor.draft.bootOrder}
              onChange={(order) => editor.change((d) => void (d.bootOrder = order))}
            />
            <KernelBootFields
              boot={editor.draft.kernelBoot}
              bootFiles={app.images().filter((image) => image.kind === "boot")}
              onToggle={(on) =>
                editor.change((d) => void (d.kernelBoot = on ? newKernelBoot(machineKind(d.machine)) : null))
              }
              onEdit={(change) => editor.change((d) => void Object.assign(d.kernelBoot!, change))}
            />
            <GuestDataFields
              fwCfg={editor.draft.fwCfg}
              smbiosStrings={editor.draft.smbiosStrings}
              onFwCfg={(items) => editor.change((d) => void (d.fwCfg = items))}
              onSmbiosStrings={(strings) => editor.change((d) => void (d.smbiosStrings = strings))}
            />
          </Show>
          <label class="field">
            <span>Notes</span>
            <textarea
              value={editor.draft.notes}
              rows={4}
              onInput={(event) => editor.change((d) => void (d.notes = event.currentTarget.value))}
            />
          </label>
          <SaveBar editor={editor} />
        </fieldset>
      )}
    </SettingsEditor>
  );
}

/** The machine's cloud-init seed: its user, or the files written by hand. */
function CloudInit(props: { vm: VmSummary }) {
  return (
    <SettingsEditor vm={props.vm}>
      {(editor) => (
        <fieldset class="form" disabled={editor.locked()}>
          <CloudInitFields
            value={editor.draft.cloudInit}
            made={
              editor.draft.cloudInit === null
                ? null
                : madeCloudInitFiles(editor.draft as VmConfig, editor.draft.cloudInit)
            }
            onFile={(key, text) => editor.change((d) => void (d.cloudInit!.custom[key] = text))}
            onToggle={(on) => editor.change((d) => void (d.cloudInit = on ? structuredClone(NEW_CLOUD_INIT) : null))}
            onEdit={(change) => editor.change((d) => void Object.assign(d.cloudInit!, change))}
          />
          <SaveBar editor={editor} />
        </fieldset>
      )}
    </SettingsEditor>
  );
}

/**
 * The machine's CD/DVD drives (on its SATA controller): each holds an ISO from the storage
 * or is empty. An ISO is changed while the machine is stopped; one not in the storage yet is imported first.
 */
function CdromEditor(props: {
  cdroms: (string | null)[];
  isos: ImageSummary[];
  onChange: (apply: (cdroms: (string | null)[]) => void) => void;
}) {
  const [importing, setImporting] = createSignal(false);
  return (
    <div class="cdroms">
      <For each={props.cdroms} keyed={false}>
        {(iso, index) => (
          <div class="cdrom-row">
            <span class="cdrom-name">Drive {index + 1}</span>
            <select
              value={iso() ?? ""}
              onChange={(event) => {
                const value = event.currentTarget.value;
                props.onChange((cdroms) => void (cdroms[index] = value === "" ? null : value));
              }}
            >
              <option value="">Empty</option>
              <For each={props.isos} keyed={(image) => image.id}>
                {(image) => <option value={image().id}>{image().name}</option>}
              </For>
            </select>
            <button
              type="button"
              disabled={iso() === null}
              title="Take the ISO out (the drive stays)"
              onClick={() => props.onChange((cdroms) => void (cdroms[index] = null))}
            >
              <EjectIcon />
              Eject
            </button>
            <button
              type="button"
              title="Remove the drive"
              onClick={() => props.onChange((cdroms) => void cdroms.splice(index, 1))}
            >
              <RemoveIcon />
              Remove
            </button>
          </div>
        )}
      </For>
      <div class="toolbar cdrom-actions">
        <button
          type="button"
          disabled={props.cdroms.length >= LIMITS.maxCdroms}
          title={props.cdroms.length >= LIMITS.maxCdroms ? `A machine has at most ${LIMITS.maxCdroms}` : undefined}
          onClick={() => props.onChange((cdroms) => void cdroms.push(null))}
        >
          <AddIcon />
          Add a drive
        </button>
        <button type="button" onClick={() => setImporting(true)}>
          <ImportFileIcon />
          Import an ISO...
        </button>
      </div>
      <Show when={importing()}>
        <ImportImageDialog kind="iso" onClose={() => setImporting(false)} />
      </Show>
    </div>
  );
}

/** The CPU model a machine presents: its own, or its kind's usual one if its kind has no such model (a machine saved
 *  before CPU models were the kind's). */
function cpuModelOf(kind: string, model: string): string {
  const k = machineKind(kind);
  return k.cpuModels.includes(model) ? model : k.cpuModel;
}
