// "Create VM": a dialog that walks through the machine's settings one step at a time, then creates it (and the disk
// and ISO it needs) as a task.

import { useNavigate } from "@solidjs/router";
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
  useContext,
} from "solid-js";
import {
  CPU_FEATURES,
  CPU_MODELS,
  type CpuFeature,
  type CpuModel,
  type DisplayMode,
  type Firmware,
  LIMITS,
  type Nic,
  type OsType,
  type VmConfig,
  newMac,
  newVmConfig,
  validateVmConfig,
} from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { GIB, formatBytes, nicsText, openMachineTab } from "../format.ts";
import { BackIcon, CancelIcon, CreateIcon, NextIcon } from "../icons.ts";
import { NicEditor } from "./NicEditor.tsx";

interface Draft {
  name: string;
  osType: OsType;
  firmware: Firmware;
  cpuModel: CpuModel;
  features: CpuFeature[];
  cpuCount: number;
  memoryMib: number;
  diskMode: "new" | "existing" | "none";
  diskSizeGib: number;
  diskImage: string;
  cdromMode: "none" | "existing" | "file" | "url";
  isoImage: string;
  isoFile: File | null;
  isoUrl: string;
  /** The cards the user chose; null until the first change, meaning the default card. */
  nics: Nic[] | null;
  display: DisplayMode;
  startAfter: boolean;
}

const STEPS = ["Name and OS", "Firmware", "CPU", "Memory", "Disk", "CD/DVD", "Network", "Display", "Review"] as const;

/** Stand-ins for ids that exist only once the machine is created. */
const PENDING_DISK = "pending-disk";
const PENDING_ISO = "pending-iso";

export function CreateVmDialog(props: { onClose: () => void }) {
  const app = useContext(AppContext);
  const navigate = useNavigate();
  const defaults = newVmConfig("", "");
  const [step, setStep] = createSignal(0);
  const [draft, setDraft] = createStore<Draft>({
    name: "",
    osType: defaults.osType,
    firmware: defaults.firmware,
    cpuModel: defaults.cpu.model,
    features: [],
    cpuCount: defaults.cpu.count,
    memoryMib: defaults.memoryMib,
    diskMode: "new",
    diskSizeGib: 32,
    diskImage: "",
    cdromMode: "existing",
    isoImage: "",
    isoFile: null,
    isoUrl: "",
    nics: null,
    display: defaults.display,
    startAfter: true,
  });
  let dialog: HTMLDialogElement | undefined;

  onSettled(() => {
    dialog?.showModal();
  });

  const otherMacs = createMemo(() => app.vms().flatMap((vm) => vm.config.nics.map((nic) => nic.mac)));
  // Until the user changes them, a new machine has one card on the first network (the default one).
  const defaultMac = createMemo(() => newMac(otherMacs()));
  const nics = createMemo((): Nic[] => {
    if (draft.nics !== null) return draft.nics;
    const first = app.networks()[0];
    return first === undefined ? [] : [{ network: first.config.id, mac: defaultMac() }];
  });
  const editNics = (apply: (cards: Nic[]) => void) =>
    setDraft((d) => {
      d.nics ??= structuredClone(nics());
      apply(d.nics);
    });

  const isos = createMemo(() => app.images().filter((image) => image.kind === "iso"));
  const disks = createMemo(() => app.images().filter((image) => image.kind === "disk" && image.usedBy.length === 0));

  /** The configuration the draft describes, with stand-ins for the disk and ISO still to be made. */
  const preview = createMemo((): VmConfig => {
    const config = newVmConfig("preview", draft.name);
    const iso =
      draft.cdromMode === "existing"
        ? draft.isoImage || null
        : draft.cdromMode === "file"
          ? draft.isoFile && PENDING_ISO
          : draft.cdromMode === "url"
            ? draft.isoUrl.trim() && PENDING_ISO
            : null;
    return {
      ...config,
      osType: draft.osType,
      firmware: draft.firmware,
      cpu: { model: draft.cpuModel, features: [...draft.features], count: draft.cpuCount },
      memoryMib: draft.memoryMib,
      disks:
        draft.diskMode === "new"
          ? [PENDING_DISK]
          : draft.diskMode === "existing" && draft.diskImage
            ? [draft.diskImage]
            : [],
      cdroms: [iso || null],
      nics: nics().map((nic) => ({ ...nic })),
      display: draft.display,
    };
  });

  const validation = createMemo(() =>
    validateVmConfig(preview(), {
      otherNames: app.vms().map((vm) => vm.config.name),
      hostThreads: app.host.threads,
      hostMemoryMib: app.host.memoryGib === undefined ? undefined : app.host.memoryGib * 1024,
      networkIds: app.networks().map((network) => network.config.id),
      otherMacs: otherMacs(),
    }),
  );

  const close = () => dialog?.close();

  const create = async () => {
    const chosen = snapshot(draft) as Draft;
    const cards = structuredClone(snapshot(nics()));
    const store = app.store;
    close();
    let created: VmConfig;
    try {
      created = await app.runTask(`Create ${chosen.name.trim()}`, async (progress) => {
        const reportCopy = (bytes: number, total: number | undefined) =>
          progress(total ? bytes / total : undefined, `ISO: ${formatBytes(bytes)}`);
        let iso: string | null = null;
        if (chosen.cdromMode === "existing") iso = chosen.isoImage || null;
        if (chosen.cdromMode === "file" && chosen.isoFile) {
          iso = (await store.importImage("iso", { file: chosen.isoFile }, reportCopy)).id;
        }
        if (chosen.cdromMode === "url" && chosen.isoUrl.trim()) {
          iso = (await store.importImage("iso", { url: chosen.isoUrl.trim() }, reportCopy)).id;
        }
        const diskIds: string[] = [];
        if (chosen.diskMode === "new") {
          diskIds.push((await store.createDisk(`${chosen.name.trim()} disk`, chosen.diskSizeGib * GIB)).id);
        }
        if (chosen.diskMode === "existing" && chosen.diskImage) diskIds.push(chosen.diskImage);
        const config: VmConfig = {
          ...newVmConfig(crypto.randomUUID(), chosen.name.trim()),
          osType: chosen.osType,
          firmware: chosen.firmware,
          cpu: { model: chosen.cpuModel, features: chosen.features, count: chosen.cpuCount },
          memoryMib: chosen.memoryMib,
          disks: diskIds,
          cdroms: [iso],
          nics: cards,
          display: chosen.display,
        };
        await store.createVm(config);
        return config;
      });
    } catch {
      app.reload();
      return;
    }
    app.reload();
    navigate(`/vms/${created.id}`);
    if (chosen.startAfter) openMachineTab(created.id);
  };

  const numberInput =
    (apply: (draft: Draft, value: number) => void) => (event: { currentTarget: HTMLInputElement }) => {
      const value = Number(event.currentTarget.value);
      setDraft((d) => apply(d, value));
    };

  return (
    <dialog class="window wizard" ref={(element) => (dialog = element)} onClose={() => props.onClose()}>
      <header>
        <h2>Create a virtual machine</h2>
      </header>
      {/* The checks read the list of machines (names must be unique), so the footer waits for it too. */}
      <Loading fallback={<p class="muted wizard-loading">Loading...</p>}>
        <div class="wizard-body">
          <ol class="wizard-steps">
            <For each={STEPS}>
              {(title, index) => (
                <li class={{ current: step() === index(), done: step() > index() }}>
                  <button type="button" class="item" onClick={() => setStep(index())}>
                    {title}
                  </button>
                </li>
              )}
            </For>
          </ol>
          <section class="wizard-page">
            <Switch>
              <Match when={step() === 0}>
                <label class="field">
                  <span>Name</span>
                  <input
                    value={draft.name}
                    maxlength={LIMITS.nameLength}
                    placeholder="debian"
                    onInput={(event) => setDraft((d) => void (d.name = event.currentTarget.value))}
                  />
                </label>
                <fieldset class="field">
                  <legend>Operating system</legend>
                  <label>
                    <input
                      type="radio"
                      name="os"
                      checked={draft.osType === "linux"}
                      onChange={() => setDraft((d) => void (d.osType = "linux"))}
                    />
                    Linux
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="os"
                      checked={draft.osType === "other"}
                      onChange={() => setDraft((d) => void (d.osType = "other"))}
                    />
                    Other
                  </label>
                  <p class="hint">Used only to pick the default devices.</p>
                </fieldset>
              </Match>
              <Match when={step() === 1}>
                <fieldset class="field">
                  <legend>Firmware</legend>
                  <label>
                    <input
                      type="radio"
                      name="firmware"
                      checked={draft.firmware === "uefi"}
                      onChange={() => setDraft((d) => void (d.firmware = "uefi"))}
                    />
                    UEFI
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="firmware"
                      checked={draft.firmware === "bios"}
                      onChange={() => setDraft((d) => void (d.firmware = "bios"))}
                    />
                    BIOS (for systems and disks that cannot boot with UEFI)
                  </label>
                </fieldset>
              </Match>
              <Match when={step() === 2}>
                <label class="field">
                  <span>CPU model</span>
                  <select
                    value={draft.cpuModel}
                    onChange={(event) => setDraft((d) => void (d.cpuModel = event.currentTarget.value as CpuModel))}
                  >
                    <For each={CPU_MODELS}>{(model) => <option value={model}>{model}</option>}</For>
                  </select>
                </label>
                <fieldset class="field">
                  <legend>Additional features</legend>
                  <For each={CPU_FEATURES}>
                    {(feature) => (
                      <label>
                        <input
                          type="checkbox"
                          checked={draft.features.includes(feature)}
                          onChange={(event) =>
                            setDraft((d) => {
                              d.features = event.currentTarget.checked
                                ? [...d.features, feature]
                                : d.features.filter((other) => other !== feature);
                            })
                          }
                        />
                        {feature.toUpperCase()}
                      </label>
                    )}
                  </For>
                </fieldset>
                <label class="field">
                  <span>vCPUs</span>
                  <input
                    type="number"
                    min={LIMITS.minCpus}
                    max={LIMITS.maxCpus}
                    value={draft.cpuCount}
                    onInput={numberInput((d, value) => void (d.cpuCount = value))}
                  />
                  <span class="hint">
                    This device has {app.host.threads ?? "an unknown number of"} hardware threads.
                  </span>
                </label>
              </Match>
              <Match when={step() === 3}>
                <label class="field">
                  <span>Memory (MiB)</span>
                  <input
                    type="number"
                    min={LIMITS.minMemoryMib}
                    max={LIMITS.maxMemoryMib}
                    step={256}
                    value={draft.memoryMib}
                    onInput={numberInput((d, value) => void (d.memoryMib = value))}
                  />
                  <span class="hint">
                    This device has{" "}
                    {app.host.memoryGib === undefined ? "an unknown amount of" : `about ${app.host.memoryGib} GiB of`}{" "}
                    memory.
                  </span>
                </label>
              </Match>
              <Match when={step() === 4}>
                <fieldset class="field">
                  <legend>Disk</legend>
                  <label>
                    <input
                      type="radio"
                      name="disk"
                      checked={draft.diskMode === "new"}
                      onChange={() => setDraft((d) => void (d.diskMode = "new"))}
                    />
                    New disk of
                    <input
                      type="number"
                      class="inline"
                      min={1}
                      value={draft.diskSizeGib}
                      onInput={numberInput((d, value) => void (d.diskSizeGib = value))}
                    />
                    GiB (takes space only as it is used)
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="disk"
                      checked={draft.diskMode === "existing"}
                      disabled={disks().length === 0}
                      onChange={() => setDraft((d) => void (d.diskMode = "existing"))}
                    />
                    Imported disk image
                    <select
                      disabled={draft.diskMode !== "existing"}
                      value={draft.diskImage}
                      onChange={(event) => setDraft((d) => void (d.diskImage = event.currentTarget.value))}
                    >
                      <option value="">Choose...</option>
                      <For each={disks()} keyed={(disk) => disk.id}>
                        {(disk) => <option value={disk().id}>{disk().name}</option>}
                      </For>
                    </select>
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="disk"
                      checked={draft.diskMode === "none"}
                      onChange={() => setDraft((d) => void (d.diskMode = "none"))}
                    />
                    No disk
                  </label>
                </fieldset>
              </Match>
              <Match when={step() === 5}>
                <fieldset class="field">
                  <legend>CD/DVD</legend>
                  <label>
                    <input
                      type="radio"
                      name="cdrom"
                      checked={draft.cdromMode === "existing"}
                      onChange={() => setDraft((d) => void (d.cdromMode = "existing"))}
                    />
                    Imported ISO
                    <select
                      disabled={draft.cdromMode !== "existing"}
                      value={draft.isoImage}
                      onChange={(event) => setDraft((d) => void (d.isoImage = event.currentTarget.value))}
                    >
                      <option value="">Choose...</option>
                      <For each={isos()} keyed={(iso) => iso.id}>
                        {(iso) => <option value={iso().id}>{iso().name}</option>}
                      </For>
                    </select>
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="cdrom"
                      checked={draft.cdromMode === "file"}
                      onChange={() => setDraft((d) => void (d.cdromMode = "file"))}
                    />
                    ISO file on this device
                    <input
                      type="file"
                      accept=".iso"
                      disabled={draft.cdromMode !== "file"}
                      onChange={(event) => {
                        const file = event.currentTarget.files?.[0] ?? null;
                        setDraft((d) => void (d.isoFile = file));
                      }}
                    />
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="cdrom"
                      checked={draft.cdromMode === "url"}
                      onChange={() => setDraft((d) => void (d.cdromMode = "url"))}
                    />
                    ISO from a URL
                    <input
                      type="url"
                      placeholder="https://..."
                      disabled={draft.cdromMode !== "url"}
                      value={draft.isoUrl}
                      onInput={(event) => setDraft((d) => void (d.isoUrl = event.currentTarget.value))}
                    />
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="cdrom"
                      checked={draft.cdromMode === "none"}
                      onChange={() => setDraft((d) => void (d.cdromMode = "none"))}
                    />
                    No CD/DVD
                  </label>
                  <p class="hint">Until the relay exists, a URL must allow this page to read it (CORS).</p>
                </fieldset>
              </Match>
              <Match when={step() === 6}>
                <fieldset class="field">
                  <legend>Network cards</legend>
                  <NicEditor
                    nics={nics()}
                    networks={app.networks()}
                    otherMacs={otherMacs()}
                    onAdd={(nic) => editNics((cards) => void cards.push(nic))}
                    onPlug={(index, network) => editNics((cards) => void (cards[index].network = network))}
                    onRemove={(index) => editNics((cards) => void cards.splice(index, 1))}
                  />
                  <span class="hint">Networks are made on the Network page. Each card plugs into one.</span>
                </fieldset>
              </Match>
              <Match when={step() === 7}>
                <fieldset class="field">
                  <legend>Display</legend>
                  <label>
                    <input
                      type="radio"
                      name="display"
                      checked={draft.display === "screen"}
                      onChange={() => setDraft((d) => void (d.display = "screen"))}
                    />
                    Graphical screen, keyboard and mouse
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="display"
                      checked={draft.display === "terminal"}
                      onChange={() => setDraft((d) => void (d.display = "terminal"))}
                    />
                    Text terminal only
                  </label>
                </fieldset>
              </Match>
              <Match when={step() === 8}>
                <dl class="summary">
                  <dt>Name</dt>
                  <dd>{draft.name || "-"}</dd>
                  <dt>Operating system</dt>
                  <dd>{draft.osType === "linux" ? "Linux" : "Other"}</dd>
                  <dt>Firmware</dt>
                  <dd>{draft.firmware.toUpperCase()}</dd>
                  <dt>CPU</dt>
                  <dd>
                    {draft.cpuCount} x {draft.cpuModel}
                    {draft.features.length > 0 ? ` + ${draft.features.join(", ").toUpperCase()}` : ""}
                  </dd>
                  <dt>Memory</dt>
                  <dd>{draft.memoryMib} MiB</dd>
                  <dt>Disk</dt>
                  <dd>
                    {draft.diskMode === "new"
                      ? `New, ${draft.diskSizeGib} GiB`
                      : draft.diskMode === "existing"
                        ? (disks().find((disk) => disk.id === draft.diskImage)?.name ?? "-")
                        : "None"}
                  </dd>
                  <dt>CD/DVD</dt>
                  <dd>
                    {draft.cdromMode === "existing"
                      ? (isos().find((iso) => iso.id === draft.isoImage)?.name ?? "-")
                      : draft.cdromMode === "file"
                        ? (draft.isoFile?.name ?? "-")
                        : draft.cdromMode === "url"
                          ? draft.isoUrl || "-"
                          : "None"}
                  </dd>
                  <dt>Network</dt>
                  <dd>{nicsText(nics(), app.networks())}</dd>
                  <dt>Display</dt>
                  <dd>{draft.display === "screen" ? "Screen" : "Terminal only"}</dd>
                </dl>
                <div class="field">
                  <label>
                    <input
                      type="checkbox"
                      checked={draft.startAfter}
                      onChange={(event) => setDraft((d) => void (d.startAfter = event.currentTarget.checked))}
                    />
                    Start the machine when it is created
                  </label>
                </div>
              </Match>
            </Switch>
            <Show when={validation().errors.length > 0 || validation().warnings.length > 0}>
              <ul class="messages">
                <For each={validation().errors}>{(message) => <li class="error">{message}</li>}</For>
                <For each={validation().warnings}>{(message) => <li class="warning">{message}</li>}</For>
              </ul>
            </Show>
          </section>
        </div>
        <footer>
          <button type="button" onClick={close}>
            <CancelIcon />
            Cancel
          </button>
          <button type="button" disabled={step() === 0} onClick={() => setStep((current) => current - 1)}>
            <BackIcon />
            Back
          </button>
          <Show
            when={step() < STEPS.length - 1}
            fallback={
              <button
                type="button"
                class="primary"
                disabled={validation().errors.length > 0}
                onClick={() => void create()}
              >
                <CreateIcon />
                Create
              </button>
            }
          >
            <button type="button" class="primary" onClick={() => setStep((current) => current + 1)}>
              <NextIcon />
              Next
            </button>
          </Show>
        </footer>
      </Loading>
    </dialog>
  );
}
