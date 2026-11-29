// "Create VM": the one way in to making a machine. The first step asks
// how to start: install from an ISO, from a cloud image, from an existing disk, empty, or a light Linux machine (a cloud
// image on Tidemark's own Linux kernel, with no PC emulated: the program product). The second asks only for what
// has no good default (where the ISO or image comes from, how large), with every other setting under Advanced, already
// filled in. ISOs and images are chosen here, from this device, a URL or the ones used before; they are imported when
// the machine is created and kept, so the next machine can pick them. Creating runs as a task.

import { useNavigate } from "@solidjs/router";
import { For, Loading, Show, createMemo, createSignal, createStore, onSettled, snapshot, useContext } from "solid-js";
import {
  type DisplayMode,
  type ScreenDevice,
  type Firmware,
  type KernelBoot,
  LIMITS,
  type Nic,
  type OsType,
  type VmConfig,
  type CloudInitCustom,
  type FwCfgItem,
  NO_CUSTOM_FILES,
  downloadThroughRelay,
  readRelaySettings,
  madeCloudInitFiles,
  newMac,
  newVmConfig,
  validateVmConfig,
} from "@tidemarksh/machine";
import { createDisk, diskFromImage, hashPassword, importDisk } from "@tidemarksh/system";

import { AppContext } from "../app.tsx";
import { GIB, formatBytes, nameFromIso, openMachineTab, uniqueName } from "../format.ts";
import {
  BackIcon,
  CancelIcon,
  CloudImageIcon,
  CollapsedIcon,
  CreateIcon,
  DiskIcon,
  EmptyMachineIcon,
  LightMachineIcon,
  ExpandedIcon,
  IsoIcon,
} from "../icons.ts";
import { DOWNLOAD_WASM_URL, machineKind, machineKinds, machineLightKinds, wasmUrl } from "../wasm.ts";
import { DisplayField } from "./DisplayField.tsx";
import { CloudInitFilesEditor } from "./CloudInitFields.tsx";
import { GuestDataFields } from "./GuestDataFields.tsx";
import { FROM_DEVICE, KernelBootFields, newKernelBoot } from "./KernelBootFields.tsx";
import { NicEditor } from "./NicEditor.tsx";
import {
  type Source,
  type SourceState,
  SourcePicker,
  chosenSource,
  newSourceState,
  resolveSource,
  sourceName,
  sourceProblem,
} from "./SourcePicker.tsx";

/** Sizes to pick from; each sets the vCPUs, the memory and the new disk. Advanced can set any other values. */
const SIZES = [
  { id: "small", label: "Small", cpus: 1, memoryMib: 2048, diskGib: 16 },
  { id: "medium", label: "Medium", cpus: 2, memoryMib: 4096, diskGib: 32 },
  { id: "large", label: "Large", cpus: 4, memoryMib: 8192, diskGib: 64 },
] as const;
type SizeId = (typeof SIZES)[number]["id"];

/** How a machine starts out. */
export type Start = "iso" | "cloud" | "disk" | "empty" | "light";

const STARTS = [
  {
    id: "iso",
    icon: IsoIcon,
    title: "Install from an ISO",
    text: "Boot an installer (Debian, Ubuntu, ...) and install onto a new disk.",
    heading: "Install from an ISO",
  },
  {
    id: "cloud",
    icon: CloudImageIcon,
    title: "From a cloud image",
    text: "A ready-made disk such as Debian's or Ubuntu's cloud images. cloud-init makes your user.",
    heading: "Create from a cloud image",
  },
  {
    id: "disk",
    icon: DiskIcon,
    title: "From an existing disk",
    text: "A disk image you have (qcow2 or raw), or one in the storage. It boots as it is.",
    heading: "Create from an existing disk",
  },
  {
    id: "empty",
    icon: EmptyMachineIcon,
    title: "Empty machine",
    text: "A new blank disk and an empty CD/DVD drive. Insert an ISO later.",
    heading: "Create an empty machine",
  },
  // (the wording is provisional)
  {
    id: "light",
    icon: LightMachineIcon,
    title: "Linux, light",
    text: "A Linux cloud image or disk on Tidemark's own Linux kernel, with no PC emulated: it starts about 3 times as fast.",
    heading: "Create a light Linux machine",
  },
] as const;

/** The start a dropped file suggests: an ISO is installed from, any other image is taken for a cloud image. */
export function startForFile(file: File): Start {
  return file.name.toLowerCase().endsWith(".iso") ? "iso" : "cloud";
}

/** The user cloud-init makes when nothing else is typed. */
const DEFAULT_USER = "user";

interface Draft {
  /** null until the user types a name: until then the name follows the suggestion. */
  name: string | null;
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
  /** a new disk or none (an ISO or an empty machine) */
  newDisk: boolean;
  diskSizeGib: number;
  /** kernel and initrd: ids of boot files, or FROM_DEVICE for the files below */
  kernelBoot: KernelBoot | null;
  kernelFile: File | null;
  initrdFile: File | null;
  /** the machine kind (`MachineKind.kind`) */
  machine: string;
  cpuModel: string;
  features: string[];
  firmware: Firmware;
  /** null until the first change, meaning one card on the first network. */
  nics: Nic[] | null;
  display: DisplayMode;
  screenDevice: ScreenDevice;
  osType: OsType;
  notes: string;
  startAfter: boolean;
}

/** Stand-ins for ids that exist only once the machine is created. */
const PENDING_DISK = "pending-disk";
const PENDING_ISO = "pending-iso";

const WHAT = { iso: "ISO", cloud: "cloud image", disk: "disk image" } as const;
type PickedStart = keyof typeof WHAT;

export function CreateVmDialog(props: { onClose: () => void; initial?: { start: Start; file: File } }) {
  const app = useContext(AppContext);
  const navigate = useNavigate();
  const defaults = newVmConfig("", "", machineKinds()[0]);
  const medium = SIZES[1];
  const [step, setStep] = createSignal<"start" | "details">(props.initial ? "details" : "start");
  const [start, setStart] = createSignal<Start>(props.initial?.start ?? "iso");
  const [advanced, setAdvanced] = createSignal(false);
  /** what a light machine starts from */
  const [lightFrom, setLightFrom] = createSignal<"cloud" | "disk">("cloud");
  const [ownFiles, setOwnFiles] = createSignal(false);
  const [sources, setSources] = createStore<Record<PickedStart, SourceState>>({
    iso: newSourceState(props.initial?.start === "iso" ? props.initial.file : null),
    cloud: newSourceState(props.initial?.start === "cloud" ? props.initial.file : null),
    disk: newSourceState(props.initial?.start === "disk" ? props.initial.file : null),
  });
  const [draft, setDraft] = createStore<Draft>({
    name: null,
    user: DEFAULT_USER,
    password: "",
    sshKey: "",
    custom: { ...NO_CUSTOM_FILES },
    fwCfg: [],
    smbiosStrings: [],
    size: medium.id,
    cpuCount: medium.cpus,
    memoryMib: medium.memoryMib,
    newDisk: true,
    kernelBoot: null,
    kernelFile: null,
    initrdFile: null,
    diskSizeGib: medium.diskGib,
    machine: defaults.machine,
    cpuModel: defaults.cpu.model,
    features: [],
    firmware: defaults.firmware,
    nics: null,
    display: defaults.display,
    screenDevice: defaults.screenDevice,
    osType: defaults.osType,
    notes: "",
    startAfter: true,
  });
  let dialog: HTMLDialogElement | undefined;

  onSettled(() => {
    dialog?.showModal();
  });

  const kept = {
    iso: createMemo(() => app.images().filter((image) => image.kind === "iso")),
    cloud: createMemo(() => app.images().filter((image) => image.kind === "cloud")),
    // (a disk in the storage that no machine uses: it becomes this machine's disk)
    disk: createMemo(() => app.images().filter((image) => image.kind === "disk" && image.usedBy.length === 0)),
  };
  const bootFiles = createMemo(() => app.images().filter((image) => image.kind === "boot"));

  const editSource = (which: PickedStart, change: Partial<SourceState>) =>
    setSources((all) => void Object.assign(all[which], change));
  /** where the machine comes from: the start's own, or the one a light machine's start chose */
  const origin = (): Exclude<Start, "light"> =>
    (start() === "light" ? lightFrom() : start()) as Exclude<Start, "light">;
  const picked = (): PickedStart | undefined => (origin() === "empty" ? undefined : (origin() as PickedStart));
  const sourceState = (which: PickedStart) => resolveSource(sources[which], kept[which]());
  const source = (): Source | null => {
    const which = picked();
    return which === undefined ? null : chosenSource(sourceState(which));
  };
  const light = () => start() === "light";
  const cloud = () => origin() === "cloud";
  const kind = () => machineKind(draft.machine);
  /** the firmware, when the kind has only one */
  const onlyFirmware = () => (kind().firmware.length === 1 ? kind().firmware[0] : null);
  const newDisk = () => cloud() || ((origin() === "iso" || origin() === "empty") && draft.newDisk);

  const suggestedName = createMemo(() => {
    const which = picked();
    const from = which === undefined ? undefined : sourceName(sourceState(which), kept[which]());
    const base = (from && nameFromIso(from)) || "machine";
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

  const sshKeys = (text: string) =>
    text
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line !== "");

  /** The configuration the draft describes, with stand-ins for the disk and ISO still to be made. */
  const preview = createMemo((): VmConfig => {
    const chosen = source();
    const isoId = origin() !== "iso" || chosen === null ? null : chosen.type === "kept" ? chosen.id : PENDING_ISO;
    const diskId = origin() === "disk" && chosen?.type === "kept" ? chosen.id : PENDING_DISK;
    return {
      ...newVmConfig("preview", name(), kind()),
      machine: draft.machine,
      osType: draft.osType,
      // (a cloud image boots through UEFI: BIOS is not there yet; some kinds have UEFI only)
      firmware: cloud() ? "uefi" : (onlyFirmware() ?? draft.firmware),
      // (a light machine has no CD/DVD drive)
      cdroms: light() ? [] : [isoId],
      cpu: { model: draft.cpuModel, features: [...draft.features], count: draft.cpuCount },
      memoryMib: draft.memoryMib,
      disks: newDisk() || (origin() === "disk" && chosen !== null) ? [diskId] : [],
      nics: nics().map((nic) => ({ ...nic })),
      display: draft.display,
      screenDevice: draft.screenDevice,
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
    };
  });

  const validation = createMemo(() => {
    const result = validateVmConfig(preview(), {
      otherNames: app.vms().map((vm) => vm.config.name),
      hostThreads: app.host.threads,
      hostMemoryMib: app.host.memoryGib === undefined ? undefined : app.host.memoryGib * 1024,
      networkIds: app.networks().map((network) => network.config.id),
      otherMacs: otherMacs(),
      kind: kind(),
    });
    const which = picked();
    // (the source's own problem says more than the machine's "nothing to boot from"; one the picker shows under the
    // URL is not said twice, but still holds Create back)
    let blocked = false;
    if (which !== undefined) {
      const problem = sourceProblem(sourceState(which), WHAT[which]);
      if (problem !== undefined) {
        blocked = true;
        result.errors = result.errors.filter((error) => !error.includes("nothing to boot"));
        if (problem.message !== null) result.errors.unshift(problem.message);
      }
    }
    const boot = draft.kernelBoot;
    if (boot?.kernel === FROM_DEVICE && draft.kernelFile === null) result.errors.push("Choose the kernel file.");
    if (boot?.initrd === FROM_DEVICE && draft.initrdFile === null) {
      result.errors.push("Choose the initial RAM disk file.");
    }
    return { ...result, blocked: blocked || result.errors.length > 0 };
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

  const choose = (which: Start) => {
    setStart(which);
    // (a light machine is of a light kind, its terminal its console; another start leaves them)
    setDraft((d) => {
      if (which === "light") {
        if (!machineKind(d.machine).light) d.machine = machineLightKinds()[0].kind;
        d.display = "terminal";
      } else if (machineKind(d.machine).light) {
        d.machine = defaults.machine;
        d.display = defaults.display;
      }
    });
    setStep("details");
  };

  /** A file dropped anywhere on the dialog: on the first step it picks the start; on the second, the source. */
  const dropped = (file: File) => {
    if (step() === "start") {
      const which = startForFile(file);
      editSource(which as PickedStart, { tab: "file", file });
      choose(which);
      return;
    }
    const which = picked();
    if (which !== undefined) editSource(which, { tab: "file", file });
  };

  const close = () => dialog?.close();

  const create = async () => {
    const chosen = snapshot(draft) as Draft;
    const kind = start();
    const src = origin();
    const from = source();
    const urlCheck = (() => {
      const which = picked();
      const state = which === undefined ? undefined : sourceState(which);
      return state?.check?.ok ? state.check : undefined;
    })();
    const keptUrlName = urlCheck?.name;
    // (a URL the page cannot read comes through the relay the check went through)
    const relay = urlCheck?.via === "relay" ? readRelaySettings() : null;
    const machineName = name().trim();
    const cards = structuredClone(snapshot(nics()));
    const store = app.store;
    close();
    let created: VmConfig;
    try {
      created = await app.runTask(`Create ${machineName}`, async (progress) => {
        const copying = (label: string) => (bytes: number, total: number | undefined) =>
          progress(total ? bytes / total : undefined, `${label}: ${formatBytes(bytes)}`);
        const converting = (done: number, total: number) =>
          progress(done / total, `Disk: ${formatBytes(done)} of ${formatBytes(total)}`);
        /** An ISO or a cloud image: kept in the storage (imported now from a file or a URL). */
        const keep = async (imageKind: "iso" | "cloud", label: string): Promise<string | null> => {
          if (from === null) return null;
          if (from.type === "kept") return from.id;
          const imported =
            from.type === "file"
              ? await store.importImage(imageKind, { file: from.file }, copying(label))
              : relay !== null
                ? await downloadThroughRelay(
                    store,
                    DOWNLOAD_WASM_URL,
                    relay,
                    imageKind,
                    from.url,
                    copying(`${label} through the relay`),
                    keptUrlName,
                  )
                : await store.importImage(imageKind, { url: from.url, name: keptUrlName }, copying(label));
          return imported.id;
        };
        let iso: string | null = null;
        const diskIds: string[] = [];
        let cloudInit: VmConfig["cloudInit"] = null;
        if (src === "iso") iso = await keep("iso", "ISO");
        if ((src === "iso" || src === "empty") && chosen.newDisk) {
          diskIds.push((await createDisk(store, wasmUrl(), `${machineName} disk`, chosen.diskSizeGib * GIB)).id);
        }
        if (src === "cloud") {
          // the image is kept as it came; the machine's disk is its own copy, as large as the size's disk (the guest
          // grows its partition)
          const image = await keep("cloud", "Cloud image");
          if (image === null) throw new Error("No cloud image was chosen.");
          diskIds.push(
            (await diskFromImage(store, wasmUrl(), image, `${machineName} disk`, chosen.diskSizeGib * GIB, converting))
              .id,
          );
          cloudInit = {
            user: chosen.user.trim(),
            passwordHash: chosen.password === "" ? null : await hashPassword(wasmUrl(), chosen.password),
            sshKeys: sshKeys(chosen.sshKey),
            custom: { ...chosen.custom },
          };
        }
        if (src === "disk" && from !== null) {
          // a file becomes the machine's disk (converted); a disk in the storage is used as it is
          if (from.type === "kept") diskIds.push(from.id);
          else if (from.type === "file") {
            diskIds.push(
              (await importDisk(store, wasmUrl(), from.file, converting, { name: `${machineName} disk` })).id,
            );
          }
        }
        let kernelBoot: KernelBoot | null = null;
        if (chosen.kernelBoot !== null) {
          const bootFile = async (id: string | null, file: File | null) =>
            id === FROM_DEVICE && file !== null
              ? (await store.importImage("boot", { file }, copying(file.name))).id
              : id;
          kernelBoot = {
            kernel: (await bootFile(chosen.kernelBoot.kernel, chosen.kernelFile))!,
            initrd: await bootFile(chosen.kernelBoot.initrd, chosen.initrdFile),
            cmdline: chosen.kernelBoot.cmdline,
          };
        }
        const chosenKind = machineKind(chosen.machine);
        const config: VmConfig = {
          ...newVmConfig(crypto.randomUUID(), machineName, chosenKind),
          machine: chosen.machine,
          osType: chosen.osType,
          firmware:
            kind === "cloud" || kind === "light"
              ? "uefi"
              : chosenKind.firmware.length === 1
                ? chosenKind.firmware[0]
                : chosen.firmware,
          cpu: chosenKind.light
            ? { model: "", features: [], count: chosen.cpuCount }
            : { model: chosen.cpuModel, features: chosen.features, count: chosen.cpuCount },
          memoryMib: chosen.memoryMib,
          disks: diskIds,
          cdroms: kind === "light" ? [] : [iso],
          nics: cards,
          display: chosen.display,
          screenDevice: chosen.screenDevice,
          kernelBoot: kind === "light" ? null : kernelBoot,
          cloudInit,
          fwCfg: kind === "light" ? [] : chosen.fwCfg,
          smbiosStrings: kind === "light" ? [] : chosen.smbiosStrings,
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

  const heading = () => STARTS.find((candidate) => candidate.id === start())!.heading;

  return (
    <dialog
      class="window form-dialog"
      ref={(element) => (dialog = element)}
      onClose={() => props.onClose()}
      onDragOver={(event) => event.preventDefault()}
      onDrop={(event) => {
        event.preventDefault();
        const file = event.dataTransfer?.files[0];
        if (file !== undefined) dropped(file);
      }}
    >
      <header>
        <h2>{step() === "start" ? "Create a virtual machine" : heading()}</h2>
      </header>
      {/* The checks read the list of machines (names must be unique), so the footer waits for it too. */}
      <Loading fallback={<p class="muted dialog-body">Loading...</p>}>
        <Show when={step() === "start"}>
          <section class="dialog-body">
            <p class="hint">How does the machine start? You can also drop an ISO or a disk image here.</p>
            <div class="start-cards">
              <For each={STARTS.filter((card) => card.id !== "light" || machineLightKinds().length > 0)}>
                {(card) => (
                  <button type="button" class="start-card" onClick={() => choose(card.id)}>
                    <card.icon />
                    <span class="choice-title">{card.title}</span>
                    <span class="hint">{card.text}</span>
                  </button>
                )}
              </For>
            </div>
          </section>
          <footer>
            <button type="button" onClick={close}>
              <CancelIcon />
              Cancel
            </button>
          </footer>
        </Show>

        <Show when={step() === "details"}>
          <section class="dialog-body">
            <Show when={light()}>
              <fieldset class="field">
                <legend>Start from</legend>
                <div class="inline-options">
                  <label>
                    <input
                      type="radio"
                      name="light-from"
                      checked={lightFrom() === "cloud"}
                      onChange={() => setLightFrom("cloud")}
                    />
                    A cloud image
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="light-from"
                      checked={lightFrom() === "disk"}
                      onChange={() => setLightFrom("disk")}
                    />
                    A disk image
                  </label>
                </div>
              </fieldset>
            </Show>
            <Show when={picked()}>
              {(which) => (
                <div class="field">
                  <span>{which() === "iso" ? "ISO" : which() === "cloud" ? "Cloud image" : "Disk"}</span>
                  <SourcePicker
                    what={WHAT[which()]}
                    accept={which() === "iso" ? ".iso" : ".qcow2,.img,.raw"}
                    kept={kept[which()]()}
                    keptLabel={which() === "disk" ? "In storage" : "Used before"}
                    allowUrl={which() !== "disk"}
                    state={sourceState(which())}
                    onChange={(change) => editSource(which(), change)}
                  />
                  <Show when={which() === "cloud"}>
                    <span class="hint">
                      A ready-made disk (qcow2 or raw), such as Debian's or Ubuntu's cloud images. It is kept for the
                      next machine; this machine gets its own copy, grown to its disk size.
                    </span>
                  </Show>
                  <Show when={which() === "disk"}>
                    <span class="hint">
                      It becomes this machine's disk as it is: a file is imported, a disk in the storage is used, not
                      copied.
                    </span>
                  </Show>
                </div>
              )}
            </Show>

            <Show when={cloud()}>
              <div class="field-group">
                <h3>Your user (cloud-init)</h3>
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
                <button
                  type="button"
                  class="disclosure"
                  aria-expanded={ownFiles() ? "true" : "false"}
                  onClick={() => setOwnFiles((open) => !open)}
                >
                  {ownFiles() ? <ExpandedIcon /> : <CollapsedIcon />}
                  Write the cloud-init files yourself
                </button>
                <Show when={ownFiles()}>
                  <div class="nested-fields">
                    <CloudInitFilesEditor
                      value={draft.custom}
                      made={madeCloudInitFiles(preview(), {
                        user: draft.user.trim(),
                        passwordHash:
                          draft.password === "" ? null : "(the password's hash, made when the machine is created)",
                        sshKeys: sshKeys(draft.sshKey),
                        custom: { ...NO_CUSTOM_FILES },
                      })}
                      onChange={(key, text) => setDraft((d) => void (d.custom[key] = text))}
                    />
                  </div>
                </Show>
              </div>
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
                          {size.cpus} vCPU, {size.memoryMib / 1024} GiB memory
                          {origin() === "disk" ? "" : `, ${size.diskGib} GiB disk`}
                        </span>
                      </span>
                    </label>
                  )}
                </For>
              </div>
              <Show when={draft.size === "custom"}>
                <span class="hint">
                  Custom: {draft.cpuCount} vCPU, {draft.memoryMib} MiB memory
                  {newDisk() ? `, ${draft.diskSizeGib} GiB disk` : ""} (set under Advanced).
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
            <Show when={!advanced() && light()}>
              <p class="hint">
                {kind().name} Linux on Tidemark's own kernel, cloud-init, {nics().length} network{" "}
                {nics().length === 1 ? "card" : "cards"}, terminal only.
              </p>
            </Show>
            <Show when={!advanced() && !light()}>
              <p class="hint">
                {machineKinds().length > 1 ? `${kind().name}, ` : ""}
                {cloud()
                  ? "UEFI, cloud-init"
                  : draft.kernelBoot === null
                    ? (onlyFirmware() ?? draft.firmware).toUpperCase()
                    : "Linux kernel booted directly"}
                , {draft.cpuModel}, {nics().length} network {nics().length === 1 ? "card" : "cards"},{" "}
                {draft.display === "terminal"
                  ? "terminal only"
                  : draft.screenDevice === "virtio"
                    ? "VirtIO-GPU screen"
                    : draft.screenDevice === "virgl"
                      ? "VirGL GPU screen"
                      : "screen"}
                .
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

                <Show when={origin() !== "disk"}>
                  <fieldset class="field">
                    <legend>Disk</legend>
                    <Show
                      when={!cloud()}
                      fallback={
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
                      }
                    >
                      <label>
                        <input
                          type="radio"
                          name="disk"
                          checked={draft.newDisk}
                          onChange={() => setDraft((d) => void (d.newDisk = true))}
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
                      <label>
                        <input
                          type="radio"
                          name="disk"
                          checked={!draft.newDisk}
                          onChange={() => setDraft((d) => void (d.newDisk = false))}
                        />
                        No disk
                      </label>
                    </Show>
                  </fieldset>
                </Show>

                <Show when={light() && machineLightKinds().length > 1}>
                  <label class="field">
                    <span>Instruction set</span>
                    <select
                      value={draft.machine}
                      title={kind().description}
                      onChange={(event) => setDraft((d) => void (d.machine = event.currentTarget.value))}
                    >
                      <For each={machineLightKinds()}>{(k) => <option value={k.kind}>{k.name}</option>}</For>
                    </select>
                    <span class="hint">The programs' instruction set: the cloud image must be made for it.</span>
                  </label>
                </Show>

                <Show when={!light()}>
                  <KernelBootFields
                    boot={draft.kernelBoot}
                    bootFiles={bootFiles()}
                    onToggle={(on) =>
                      setDraft((d) => {
                        d.kernelBoot = on ? newKernelBoot(machineKind(d.machine)) : null;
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
                      <span>Machine</span>
                      <select
                        value={draft.machine}
                        title={kind().description}
                        onChange={(event) =>
                          setDraft((d) => {
                            // (what the new kind does not offer becomes its usual choice)
                            const old = machineKind(d.machine);
                            const k = machineKind(event.currentTarget.value);
                            d.machine = k.kind;
                            if (!k.screens.includes(d.screenDevice)) d.screenDevice = k.screens[0];
                            if (!k.cpuModels.includes(d.cpuModel)) d.cpuModel = k.cpuModel;
                            d.features = d.features.filter((f) => k.cpuFeatures.includes(f));
                            if (!k.firmware.includes(d.firmware)) d.firmware = k.firmware[0];
                            if (d.kernelBoot !== null && d.kernelBoot.cmdline === old.kernelConsole) {
                              d.kernelBoot.cmdline = k.kernelConsole;
                            }
                          })
                        }
                      >
                        <For each={machineKinds()}>{(k) => <option value={k.kind}>{k.name}</option>}</For>
                      </select>
                    </label>
                    <label class="field">
                      <span>CPU model</span>
                      <select
                        value={draft.cpuModel}
                        disabled={kind().cpuModels.length < 2}
                        onChange={(event) => setDraft((d) => void (d.cpuModel = event.currentTarget.value))}
                      >
                        <For each={kind().cpuModels}>{(model) => <option value={model}>{model}</option>}</For>
                      </select>
                    </label>
                    <label class="field">
                      <span>Firmware</span>
                      <select
                        value={cloud() ? "uefi" : (onlyFirmware() ?? draft.firmware)}
                        disabled={cloud() || onlyFirmware() !== null}
                        onChange={(event) => setDraft((d) => void (d.firmware = event.currentTarget.value as Firmware))}
                      >
                        <For each={kind().firmware}>
                          {(f) => <option value={f}>{f === "uefi" ? "UEFI" : "BIOS"}</option>}
                        </For>
                      </select>
                    </label>
                  </div>

                  <fieldset class="field" hidden={kind().cpuFeatures.length === 0}>
                    <legend>Additional CPU features</legend>
                    <div class="inline-options">
                      <For each={kind().cpuFeatures}>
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
                </Show>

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
                  <DisplayField
                    kind={kind()}
                    display={draft.display}
                    screenDevice={draft.screenDevice}
                    onChange={(display, screenDevice) =>
                      setDraft((d) => {
                        d.display = display;
                        d.screenDevice = screenDevice;
                      })
                    }
                  />
                  <Show when={!light()}>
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
                  </Show>
                </div>

                <Show when={!light()}>
                  <GuestDataFields
                    fwCfg={draft.fwCfg}
                    smbiosStrings={draft.smbiosStrings}
                    onFwCfg={(items) => setDraft((d) => void (d.fwCfg = items))}
                    onSmbiosStrings={(strings) => setDraft((d) => void (d.smbiosStrings = strings))}
                  />
                </Show>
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
            <button type="button" class="footer-start" onClick={() => setStep("start")}>
              <BackIcon />
              Back
            </button>
            <button type="button" onClick={close}>
              <CancelIcon />
              Cancel
            </button>
            <button type="button" class="primary" disabled={validation().blocked} onClick={() => void create()}>
              <CreateIcon />
              Create
            </button>
          </footer>
        </Show>
      </Loading>
    </dialog>
  );
}
