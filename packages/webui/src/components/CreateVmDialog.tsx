// "Create VM": one page that asks only for what has no good default (what to install from, how large), with every
// other setting under Advanced, already filled in. The name is suggested from the ISO or the cloud image. Creating
// runs as a task: it imports the ISO if it came from a file or a URL, and boot files from this device, makes the disk
// (or imports the cloud image as the disk, grown to the size's disk), hashes the cloud-init password, then saves the
// machine.

import { useNavigate } from "@solidjs/router";
import { For, Loading, Show, createMemo, createSignal, createStore, onSettled, snapshot, useContext } from "solid-js";
import {
  CPU_FEATURES,
  CPU_MODELS,
  type CpuFeature,
  type CpuModel,
  type DisplayMode,
  type Firmware,
  type ImageSummary,
  type KernelBoot,
  LIMITS,
  type Nic,
  type OsType,
  type VmConfig,
  type CloudInitCustom,
  type FwCfgItem,
  NO_CUSTOM_FILES,
  createDisk,
  hashPassword,
  madeCloudInitFiles,
  importDisk,
  newMac,
  newVmConfig,
  validateVmConfig,
} from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { GIB, formatBytes, nameFromIso, openMachineTab, uniqueName } from "../format.ts";
import { CancelIcon, CollapsedIcon, CreateIcon, ExpandedIcon } from "../icons.ts";
import { WASM_URL } from "../wasm.ts";
import { CloudInitFilesEditor } from "./CloudInitFields.tsx";
import { GuestDataFields } from "./GuestDataFields.tsx";
import { FROM_DEVICE, KernelBootFields, NEW_KERNEL_BOOT } from "./KernelBootFields.tsx";
import { NicEditor } from "./NicEditor.tsx";

/** Sizes to pick from; each sets the vCPUs, the memory and the new disk. Advanced can set any other values. */
const SIZES = [
  { id: "small", label: "Small", cpus: 1, memoryMib: 2048, diskGib: 16 },
  { id: "medium", label: "Medium", cpus: 2, memoryMib: 4096, diskGib: 32 },
  { id: "large", label: "Large", cpus: 4, memoryMib: 8192, diskGib: 64 },
] as const;
type SizeId = (typeof SIZES)[number]["id"];

/**
 * Where the machine installs from: an imported ISO (by id), a file to import, a URL to import, a cloud image file
 * (which becomes the machine's disk, `design/cloudimage-ja.md` 3.6), or nothing.
 */
const FROM_FILE = "file";
const FROM_URL = "url";
const FROM_CLOUD = "cloud";
const FROM_NOTHING = "none";
/** The user cloud-init makes when nothing else is typed. */
const DEFAULT_USER = "user";

interface Draft {
  /** null until the user types a name: until then the name follows the suggestion. */
  name: string | null;
  source: string;
  isoFile: File | null;
  isoUrl: string;
  cloudFile: File | null;
  /** the cloud-init user (the password is hashed when the machine is created, and only the hash is kept) */
  user: string;
  password: string;
  sshKey: string;
  /** the seed's files the user writes */
  custom: CloudInitCustom;
  fwCfg: FwCfgItem[];
  smbiosStrings: string[];
  size: SizeId | "custom";
  cpuCount: number;
  memoryMib: number;
  diskMode: "new" | "existing" | "none";
  diskSizeGib: number;
  diskImage: string;
  /** kernel and initrd: ids of boot files, or FROM_DEVICE for the files below */
  kernelBoot: KernelBoot | null;
  kernelFile: File | null;
  initrdFile: File | null;
  cpuModel: CpuModel;
  features: CpuFeature[];
  firmware: Firmware;
  /** null until the first change, meaning one card on the first network. */
  nics: Nic[] | null;
  display: DisplayMode;
  osType: OsType;
  notes: string;
  startAfter: boolean;
}

/** Stand-ins for ids that exist only once the machine is created. */
const PENDING_DISK = "pending-disk";
const PENDING_ISO = "pending-iso";

export function CreateVmDialog(props: { onClose: () => void }) {
  const app = useContext(AppContext);
  const navigate = useNavigate();
  const defaults = newVmConfig("", "");
  const medium = SIZES[1];
  const [advanced, setAdvanced] = createSignal(false);
  const [draft, setDraft] = createStore<Draft>({
    name: null,
    source: "",
    isoFile: null,
    isoUrl: "",
    cloudFile: null,
    user: DEFAULT_USER,
    password: "",
    sshKey: "",
    custom: { ...NO_CUSTOM_FILES },
    fwCfg: [],
    smbiosStrings: [],
    size: medium.id,
    cpuCount: medium.cpus,
    memoryMib: medium.memoryMib,
    diskMode: "new",
    kernelBoot: null,
    kernelFile: null,
    initrdFile: null,
    diskSizeGib: medium.diskGib,
    diskImage: "",
    cpuModel: defaults.cpu.model,
    features: [],
    firmware: defaults.firmware,
    nics: null,
    display: defaults.display,
    osType: defaults.osType,
    notes: "",
    startAfter: true,
  });
  let dialog: HTMLDialogElement | undefined;

  onSettled(() => {
    dialog?.showModal();
  });

  const isos = createMemo(() => app.images().filter((image) => image.kind === "iso"));
  const disks = createMemo(() => app.images().filter((image) => image.kind === "disk" && image.usedBy.length === 0));
  const bootFiles = createMemo(() => app.images().filter((image) => image.kind === "boot"));
  /** Until the user picks one: the ISO added last, or a file to import when there is none. */
  const source = createMemo(() => {
    if (draft.source !== "") return draft.source;
    const latest = [...isos()].sort((a, b) => b.createdAt.localeCompare(a.createdAt))[0];
    return latest?.id ?? FROM_FILE;
  });
  const chosenIso = createMemo((): ImageSummary | undefined => isos().find((iso) => iso.id === source()));

  const suggestedName = createMemo(() => {
    const fromIso =
      chosenIso()?.name ??
      (source() === FROM_FILE
        ? draft.isoFile?.name
        : source() === FROM_URL
          ? draft.isoUrl.split("/").pop()
          : source() === FROM_CLOUD
            ? draft.cloudFile?.name
            : undefined);
    const base = (fromIso && nameFromIso(fromIso)) || "machine";
    return uniqueName(
      base,
      app.vms().map((vm) => vm.config.name),
    );
  });
  const name = () => draft.name ?? suggestedName();

  const otherMacs = createMemo(() => app.vms().flatMap((vm) => vm.config.nics.map((nic) => nic.mac)));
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

  const isoForConfig = () => {
    if (chosenIso() !== undefined) return chosenIso()!.id;
    if (source() === FROM_FILE) return draft.isoFile === null ? null : PENDING_ISO;
    if (source() === FROM_URL) return draft.isoUrl.trim() === "" ? null : PENDING_ISO;
    return null;
  };

  const cloud = () => source() === FROM_CLOUD;
  const sshKeys = (text: string) =>
    text
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line !== "");

  /** The configuration the draft describes, with stand-ins for the disk and ISO still to be made. */
  const preview = createMemo((): VmConfig => ({
    ...newVmConfig("preview", name()),
    osType: draft.osType,
    // (a cloud image boots through UEFI: BIOS is not there yet)
    firmware: cloud() ? "uefi" : draft.firmware,
    cpu: { model: draft.cpuModel, features: [...draft.features], count: draft.cpuCount },
    memoryMib: draft.memoryMib,
    disks:
      cloud() || draft.diskMode === "new"
        ? [PENDING_DISK]
        : draft.diskMode === "existing" && draft.diskImage
          ? [draft.diskImage]
          : [],
    cdroms: [cloud() ? null : isoForConfig()],
    nics: nics().map((nic) => ({ ...nic })),
    display: draft.display,
    kernelBoot: draft.kernelBoot === null ? null : { ...draft.kernelBoot },
    cloudInit: cloud()
      ? {
          user: draft.user.trim(),
          passwordHash: draft.password === "" ? null : "pending",
          sshKeys: sshKeys(draft.sshKey),
          custom: { ...draft.custom },
        }
      : null,
    fwCfg: draft.fwCfg.map((item) => ({ ...item })),
    smbiosStrings: [...draft.smbiosStrings],
    notes: draft.notes,
  }));

  const validation = createMemo(() => {
    const result = validateVmConfig(preview(), {
      otherNames: app.vms().map((vm) => vm.config.name),
      hostThreads: app.host.threads,
      hostMemoryMib: app.host.memoryGib === undefined ? undefined : app.host.memoryGib * 1024,
      networkIds: app.networks().map((network) => network.config.id),
      otherMacs: otherMacs(),
    });
    if (source() === FROM_FILE && draft.isoFile === null) result.errors.unshift("Choose the ISO file to install from.");
    if (source() === FROM_URL && draft.isoUrl.trim() === "") result.errors.unshift("Enter the ISO's URL.");
    if (cloud() && draft.cloudFile === null) result.errors.unshift("Choose the cloud image file.");
    const boot = draft.kernelBoot;
    if (boot?.kernel === FROM_DEVICE && draft.kernelFile === null) result.errors.push("Choose the kernel file.");
    if (boot?.initrd === FROM_DEVICE && draft.initrdFile === null) {
      result.errors.push("Choose the initial RAM disk file.");
    }
    return result;
  });

  const pickSize = (id: SizeId) => {
    const size = SIZES.find((candidate) => candidate.id === id)!;
    setDraft((d) => {
      d.size = id;
      d.cpuCount = size.cpus;
      d.memoryMib = size.memoryMib;
      d.diskSizeGib = size.diskGib;
    });
  };

  const close = () => dialog?.close();

  const create = async () => {
    const chosen = snapshot(draft) as Draft;
    const machineName = name().trim();
    const cards = structuredClone(snapshot(nics()));
    const from = source();
    const store = app.store;
    close();
    let created: VmConfig;
    try {
      created = await app.runTask(`Create ${machineName}`, async (progress) => {
        const reportCopy = (bytes: number, total: number | undefined) =>
          progress(total ? bytes / total : undefined, `ISO: ${formatBytes(bytes)}`);
        let iso: string | null = null;
        if (from === FROM_FILE && chosen.isoFile !== null) {
          iso = (await store.importImage("iso", { file: chosen.isoFile }, reportCopy)).id;
        } else if (from === FROM_URL && chosen.isoUrl.trim() !== "") {
          iso = (await store.importImage("iso", { url: chosen.isoUrl.trim() }, reportCopy)).id;
        } else if (from !== FROM_NOTHING && from !== FROM_FILE && from !== FROM_URL && from !== FROM_CLOUD) {
          iso = from;
        }
        let kernelBoot: KernelBoot | null = null;
        if (chosen.kernelBoot !== null) {
          const bootFile = async (id: string | null, file: File | null) =>
            id === FROM_DEVICE && file !== null
              ? (
                  await store.importImage("boot", { file }, (bytes) =>
                    progress(undefined, `${file.name}: ${formatBytes(bytes)}`),
                  )
                ).id
              : id;
          kernelBoot = {
            kernel: (await bootFile(chosen.kernelBoot.kernel, chosen.kernelFile))!,
            initrd: await bootFile(chosen.kernelBoot.initrd, chosen.initrdFile),
            cmdline: chosen.kernelBoot.cmdline,
          };
        }
        const diskIds: string[] = [];
        let cloudInit: VmConfig["cloudInit"] = null;
        if (from === FROM_CLOUD && chosen.cloudFile !== null) {
          // the cloud image becomes the machine's disk, as large as the size's disk (the guest grows its partition)
          const image = await importDisk(
            store,
            WASM_URL,
            chosen.cloudFile,
            (done, total) => progress(done / total, `Disk: ${formatBytes(done)} of ${formatBytes(total)}`),
            { name: `${machineName} disk`, growTo: chosen.diskSizeGib * GIB },
          );
          diskIds.push(image.id);
          cloudInit = {
            user: chosen.user.trim(),
            passwordHash: chosen.password === "" ? null : await hashPassword(WASM_URL, chosen.password),
            sshKeys: sshKeys(chosen.sshKey),
            custom: { ...chosen.custom },
          };
        } else if (chosen.diskMode === "new") {
          diskIds.push((await createDisk(store, WASM_URL, `${machineName} disk`, chosen.diskSizeGib * GIB)).id);
        } else if (chosen.diskMode === "existing" && chosen.diskImage) {
          diskIds.push(chosen.diskImage);
        }
        const config: VmConfig = {
          ...newVmConfig(crypto.randomUUID(), machineName),
          osType: chosen.osType,
          firmware: from === FROM_CLOUD ? "uefi" : chosen.firmware,
          cpu: { model: chosen.cpuModel, features: chosen.features, count: chosen.cpuCount },
          memoryMib: chosen.memoryMib,
          disks: diskIds,
          cdroms: [iso],
          nics: cards,
          display: chosen.display,
          kernelBoot,
          cloudInit,
          fwCfg: chosen.fwCfg,
          smbiosStrings: chosen.smbiosStrings,
          notes: chosen.notes,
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

  /** A number field that, when it changes the size, makes it a custom one. */
  const sizeInput = (apply: (d: Draft, value: number) => void) => (event: { currentTarget: HTMLInputElement }) => {
    const value = Number(event.currentTarget.value);
    setDraft((d) => {
      apply(d, value);
      d.size = "custom";
    });
  };

  return (
    <dialog class="window form-dialog" ref={(element) => (dialog = element)} onClose={() => props.onClose()}>
      <header>
        <h2>Create a virtual machine</h2>
      </header>
      {/* The checks read the list of machines (names must be unique), so the footer waits for it too. */}
      <Loading fallback={<p class="muted dialog-body">Loading...</p>}>
        <section class="dialog-body">
          <label class="field">
            <span>Install from</span>
            <select value={source()} onChange={(event) => setDraft((d) => void (d.source = event.currentTarget.value))}>
              <Show when={isos().length > 0}>
                <optgroup label="Imported ISO images">
                  <For each={isos()} keyed={(iso) => iso.id}>
                    {(iso) => <option value={iso().id}>{iso().name}</option>}
                  </For>
                </optgroup>
              </Show>
              <option value={FROM_FILE}>An ISO file on this device...</option>
              <option value={FROM_URL}>An ISO from a URL...</option>
              <option value={FROM_CLOUD}>A cloud image file on this device...</option>
              <option value={FROM_NOTHING}>Nothing for now</option>
            </select>
            <Show when={cloud()}>
              <input
                type="file"
                accept=".qcow2,.img,.raw"
                onChange={(event) => {
                  const file = event.currentTarget.files?.[0] ?? null;
                  setDraft((d) => void (d.cloudFile = file));
                }}
              />
              <span class="hint">
                An installed disk image (qcow2 or raw) such as Debian's or Ubuntu's cloud images. It becomes the
                machine's disk; cloud-init makes the user below at the first boot.
              </span>
            </Show>
            <Show when={source() === FROM_FILE}>
              <input
                type="file"
                accept=".iso"
                onChange={(event) => {
                  const file = event.currentTarget.files?.[0] ?? null;
                  setDraft((d) => void (d.isoFile = file));
                }}
              />
            </Show>
            <Show when={source() === FROM_URL}>
              <input
                type="url"
                placeholder="https://..."
                value={draft.isoUrl}
                onInput={(event) => setDraft((d) => void (d.isoUrl = event.currentTarget.value))}
              />
              <span class="hint">Until the relay exists, the server must allow this page to read the file (CORS).</span>
            </Show>
          </label>

          <Show when={cloud()}>
            <fieldset class="field">
              <legend>User</legend>
              <label class="field">
                <span>User name</span>
                <input
                  value={draft.user}
                  autocomplete="off"
                  onInput={(event) => setDraft((d) => void (d.user = event.currentTarget.value))}
                />
              </label>
              <label class="field">
                <span>Password</span>
                <input
                  type="password"
                  value={draft.password}
                  autocomplete="new-password"
                  onInput={(event) => setDraft((d) => void (d.password = event.currentTarget.value))}
                />
                <span class="hint">For the console. Only a hash of it is kept.</span>
              </label>
              <label class="field">
                <span>SSH public keys (optional)</span>
                <textarea
                  rows={2}
                  value={draft.sshKey}
                  placeholder="ssh-ed25519 AAAA... (one per line)"
                  onInput={(event) => setDraft((d) => void (d.sshKey = event.currentTarget.value))}
                />
              </label>
            </fieldset>
            <CloudInitFilesEditor
              value={draft.custom}
              made={madeCloudInitFiles(preview(), {
                user: draft.user.trim(),
                passwordHash: draft.password === "" ? null : "(the password's hash, made when the machine is created)",
                sshKeys: sshKeys(draft.sshKey),
                custom: { ...NO_CUSTOM_FILES },
              })}
              onChange={(key, text) => setDraft((d) => void (d.custom[key] = text))}
            />
          </Show>

          <label class="field">
            <span>Name</span>
            <input
              value={name()}
              maxlength={LIMITS.nameLength}
              onInput={(event) => setDraft((d) => void (d.name = event.currentTarget.value))}
            />
          </label>

          <fieldset class="field">
            <legend>Size</legend>
            <div class="choices">
              <For each={SIZES}>
                {(size) => (
                  <label class={["choice", { selected: draft.size === size.id }]}>
                    <input
                      type="radio"
                      name="size"
                      checked={draft.size === size.id}
                      onChange={() => pickSize(size.id)}
                    />
                    <span class="choice-text">
                      <span class="choice-title">{size.label}</span>
                      <span class="hint">
                        {size.cpus} vCPU, {size.memoryMib / 1024} GiB memory, {size.diskGib} GiB disk
                      </span>
                    </span>
                  </label>
                )}
              </For>
            </div>
            <Show when={draft.size === "custom"}>
              <span class="hint">
                Custom: {draft.cpuCount} vCPU, {draft.memoryMib} MiB memory
                {draft.diskMode === "new" ? `, ${draft.diskSizeGib} GiB disk` : ""} (set under Advanced).
              </span>
            </Show>
          </fieldset>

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

          <button
            type="button"
            class="disclosure"
            aria-expanded={advanced() ? "true" : "false"}
            onClick={() => setAdvanced((open) => !open)}
          >
            {advanced() ? <ExpandedIcon /> : <CollapsedIcon />}
            Advanced
          </button>
          <Show when={!advanced()}>
            <p class="hint">
              {cloud()
                ? "UEFI, cloud-init"
                : draft.kernelBoot === null
                  ? draft.firmware.toUpperCase()
                  : "Linux kernel booted directly"}
              , {draft.cpuModel}, {nics().length} network {nics().length === 1 ? "card" : "cards"},{" "}
              {draft.display === "screen" ? "screen" : "terminal only"}.
            </p>
          </Show>

          <Show when={advanced()}>
            <div class="advanced">
              <div class="field-row">
                <label class="field">
                  <span>vCPUs</span>
                  <input
                    type="number"
                    min={LIMITS.minCpus}
                    max={LIMITS.maxCpus}
                    value={draft.cpuCount}
                    onInput={sizeInput((d, value) => void (d.cpuCount = value))}
                  />
                </label>
                <label class="field">
                  <span>Memory (MiB)</span>
                  <input
                    type="number"
                    min={LIMITS.minMemoryMib}
                    max={LIMITS.maxMemoryMib}
                    step={256}
                    value={draft.memoryMib}
                    onInput={sizeInput((d, value) => void (d.memoryMib = value))}
                  />
                </label>
              </div>
              <span class="hint field-note">
                This device has {app.host.threads ?? "an unknown number of"} hardware threads and{" "}
                {app.host.memoryGib === undefined ? "an unknown amount of" : `about ${app.host.memoryGib} GiB of`}{" "}
                memory.
              </span>

              <Show
                when={!cloud()}
                fallback={
                  <fieldset class="field">
                    <legend>Disk</legend>
                    <label>
                      The cloud image, grown to
                      <input
                        type="number"
                        class="inline"
                        min={1}
                        value={draft.diskSizeGib}
                        onInput={sizeInput((d, value) => void (d.diskSizeGib = value))}
                      />
                      GiB
                      <span class="hint">
                        Takes space only as the guest writes to it. An image that is larger stays as large.
                      </span>
                    </label>
                  </fieldset>
                }
              >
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
                      onInput={sizeInput((d, value) => void (d.diskSizeGib = value))}
                    />
                    GiB
                    <span class="hint">Takes space only as the guest writes to it.</span>
                  </label>
                  <label class={{ disabled: disks().length === 0 }}>
                    <input
                      type="radio"
                      name="disk"
                      checked={draft.diskMode === "existing"}
                      disabled={disks().length === 0}
                      onChange={() => setDraft((d) => void (d.diskMode = "existing"))}
                    />
                    An imported disk image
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
              </Show>

              <KernelBootFields
                boot={draft.kernelBoot}
                bootFiles={bootFiles()}
                onToggle={(on) =>
                  setDraft((d) => {
                    d.kernelBoot = on ? { ...NEW_KERNEL_BOOT } : null;
                    // the console of a machine booted this way is the serial port
                    if (on) d.display = "terminal";
                  })
                }
                onEdit={(change) => setDraft((d) => void Object.assign(d.kernelBoot!, change))}
                onDeviceFile={(slot, file) =>
                  setDraft((d) => {
                    if (slot === "kernel") d.kernelFile = file;
                    else d.initrdFile = file;
                  })
                }
              />

              <div class="field-row">
                <label class="field">
                  <span>CPU model</span>
                  <select
                    value={draft.cpuModel}
                    onChange={(event) => setDraft((d) => void (d.cpuModel = event.currentTarget.value as CpuModel))}
                  >
                    <For each={CPU_MODELS}>{(model) => <option value={model}>{model}</option>}</For>
                  </select>
                </label>
                <label class="field">
                  <span>Firmware</span>
                  <select
                    value={cloud() ? "uefi" : draft.firmware}
                    disabled={cloud()}
                    onChange={(event) => setDraft((d) => void (d.firmware = event.currentTarget.value as Firmware))}
                  >
                    <option value="uefi">UEFI</option>
                    <option value="bios">BIOS</option>
                  </select>
                </label>
              </div>

              <fieldset class="field">
                <legend>Additional CPU features</legend>
                <div class="inline-options">
                  <For each={CPU_FEATURES}>
                    {(feature) => (
                      <label>
                        <input
                          type="checkbox"
                          checked={draft.features.includes(feature)}
                          onChange={(event) =>
                            setDraft((d) => {
                              const at = d.features.indexOf(feature);
                              if (event.currentTarget.checked && at < 0) d.features.push(feature);
                              if (!event.currentTarget.checked && at >= 0) d.features.splice(at, 1);
                            })
                          }
                        />
                        {feature.toUpperCase()}
                      </label>
                    )}
                  </For>
                </div>
              </fieldset>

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
              </fieldset>

              <div class="field-row">
                <label class="field">
                  <span>Display</span>
                  <select
                    value={draft.display}
                    onChange={(event) => setDraft((d) => void (d.display = event.currentTarget.value as DisplayMode))}
                  >
                    <option value="screen">Screen, keyboard and mouse</option>
                    <option value="terminal">Text terminal only</option>
                  </select>
                </label>
                <label class="field">
                  <span>Operating system</span>
                  <select
                    value={draft.osType}
                    onChange={(event) => setDraft((d) => void (d.osType = event.currentTarget.value as OsType))}
                  >
                    <option value="linux">Linux</option>
                    <option value="other">Other</option>
                  </select>
                </label>
              </div>

              <GuestDataFields
                fwCfg={draft.fwCfg}
                smbiosStrings={draft.smbiosStrings}
                onFwCfg={(items) => setDraft((d) => void (d.fwCfg = items))}
                onSmbiosStrings={(strings) => setDraft((d) => void (d.smbiosStrings = strings))}
              />
              <label class="field">
                <span>Notes</span>
                <textarea
                  rows={2}
                  value={draft.notes}
                  onInput={(event) => setDraft((d) => void (d.notes = event.currentTarget.value))}
                />
              </label>
            </div>
          </Show>

          <Show when={validation().errors.length > 0 || validation().warnings.length > 0}>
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
          <button type="button" class="primary" disabled={validation().errors.length > 0} onClick={() => void create()}>
            <CreateIcon />
            Create
          </button>
        </footer>
      </Loading>
    </dialog>
  );
}
