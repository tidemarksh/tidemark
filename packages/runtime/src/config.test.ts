import { describe, expect, it } from "vite-plus/test";

import {
  DEFAULT_BOOT_ORDER,
  NO_CUSTOM_FILES,
  VM_CONFIG_VERSION,
  cloudInitFiles,
  migrateVmConfig,
  newMac,
  newVmConfig,
  validateVmConfig,
} from "./config.ts";
import { FULL_KIND, SMALL_KIND } from "./test-kinds.ts";

function bootable() {
  return { ...newVmConfig("id-1", "debian", FULL_KIND), cdroms: ["iso-1"] };
}

describe("validateVmConfig", () => {
  it("accepts a new machine with an ISO", () => {
    expect(validateVmConfig(bootable(), { otherNames: [] })).toEqual({ errors: [], warnings: [] });
  });

  it("refuses a machine with nothing to boot", () => {
    const { errors } = validateVmConfig(newVmConfig("id-1", "empty", FULL_KIND), { otherNames: [] });
    expect(errors).toEqual(["The machine has nothing to boot: attach a disk or an ISO, or boot a kernel directly."]);
  });

  it("refuses an empty name and a name taken by another machine, ignoring case", () => {
    expect(validateVmConfig({ ...bootable(), name: "  " }, { otherNames: [] }).errors).toContain(
      "The machine needs a name.",
    );
    expect(validateVmConfig(bootable(), { otherNames: ["Debian"] }).errors).toContain(
      'Another machine is already called "debian".',
    );
  });

  it("refuses vCPU counts and memory sizes out of range", () => {
    const config = bootable();
    expect(validateVmConfig({ ...config, cpu: { ...config.cpu, count: 0 } }, { otherNames: [] }).errors).toHaveLength(
      1,
    );
    expect(validateVmConfig({ ...config, memoryMib: 1.5 }, { otherNames: [] }).errors).toHaveLength(1);
  });

  it("warns about what starts but is likely to fail", () => {
    const { errors, warnings } = validateVmConfig(
      { ...bootable(), memoryMib: 1024, cpu: { model: "model-1", features: [], count: 8 } },
      { otherNames: [], hostThreads: 4, hostMemoryMib: 1536 },
    );
    expect(errors).toEqual([]);
    expect(warnings).toHaveLength(3);
  });

  it("checks network cards: an existing network, a valid unique MAC", () => {
    const mac = "02:00:00:00:00:01";
    const config = { ...bootable(), nics: [{ network: "net-1", mac }] };
    expect(validateVmConfig(config, { otherNames: [], networkIds: ["net-1"] }).errors).toEqual([]);
    expect(validateVmConfig(config, { otherNames: [], networkIds: ["net-2"] }).errors).toHaveLength(1);
    expect(validateVmConfig(config, { otherNames: [], networkIds: ["net-1"], otherMacs: [mac] }).errors).toHaveLength(
      1,
    );
    const multicast = { ...bootable(), nics: [{ network: "net-1", mac: "01:00:00:00:00:01" }] };
    expect(validateVmConfig(multicast, { otherNames: [], networkIds: ["net-1"] }).errors).toHaveLength(1);
  });
});

describe("validateVmConfig for what the machine's kind offers", () => {
  const small = () => ({ ...newVmConfig("id-2", "small", SMALL_KIND), disks: ["disk-1"] });
  const context = { otherNames: [], kind: SMALL_KIND };

  it("accepts a machine started through UEFI from a disk, with a virtio GPU", () => {
    expect(validateVmConfig(small(), context)).toEqual({ errors: [], warnings: [] });
  });

  it("refuses a firmware and a screen the kind does not have, and warns of SMBIOS strings it does not give", () => {
    const config = { ...small(), firmware: "bios" as const, screenDevice: "vga" as const, smbiosStrings: ["x"] };
    expect(validateVmConfig(config, context)).toEqual({
      errors: [
        "The Small machine starts through UEFI, or boots a kernel directly.",
        "The Small machine has no standard VGA: choose another screen or the text terminal.",
      ],
      warnings: ["The Small machine has no SMBIOS: its OEM strings are not given to the guest."],
    });
  });

  it("installs from an ISO in a CD/DVD drive, booting it first", () => {
    const config = { ...small(), cdroms: ["iso-1"], bootOrder: ["cdrom" as const, "disk" as const] };
    expect(validateVmConfig(config, context)).toEqual({ errors: [], warnings: [] });
  });

  it("takes a kernel started directly, with the text terminal", () => {
    const config = {
      ...small(),
      disks: [],
      display: "terminal" as const,
      kernelBoot: { kernel: "k", initrd: null, cmdline: SMALL_KIND.kernelConsole },
    };
    expect(validateVmConfig(config, context).errors).toEqual([]);
  });

  it("starts a new machine with the kind's usual choices", () => {
    expect(newVmConfig("id-3", "new", SMALL_KIND)).toMatchObject({
      machine: "small",
      firmware: "uefi",
      screenDevice: "virtio",
      cpu: { model: "model-s", features: [] },
    });
  });
});

describe("newMac", () => {
  it("makes unicast, locally administered addresses not already taken", () => {
    const taken: string[] = [];
    for (let i = 0; i < 50; i++) {
      const mac = newMac(taken);
      expect(mac).toMatch(/^[0-9a-f]{2}(:[0-9a-f]{2}){5}$/);
      expect(Number.parseInt(mac.slice(0, 2), 16) & 0x03).toBe(0x02);
      expect(taken).not.toContain(mac);
      taken.push(mac);
    }
  });
});

describe("migrateVmConfig", () => {
  /** A machine as saved before kinds were stored: it names none. */
  const oldVmConfig = (id: string, name: string) => ({ ...newVmConfig(id, name, FULL_KIND), machine: "" });

  it("gives a version 1 machine with a network one card on the default network", () => {
    const { nics: _nics, kernelBoot: _boot, cloudInit: _ci, ...rest } = oldVmConfig("vm-1", "old");
    const local = migrateVmConfig({ ...rest, version: 1, network: "local" }, "net-default", []);
    expect(local.version).toBe(VM_CONFIG_VERSION);
    expect(local.fwCfg).toEqual([]);
    expect(local.kernelBoot).toBeNull();
    expect(local.cloudInit).toBeNull();
    expect(local.nics).toHaveLength(1);
    expect(local.nics[0].network).toBe("net-default");
    expect("network" in local).toBe(false);
    expect(migrateVmConfig({ ...rest, version: 1, network: "none" }, "net-default", []).nics).toEqual([]);
  });

  it("gives a version 2 machine no kernel boot", () => {
    const {
      kernelBoot: _boot,
      cloudInit: _ci,
      fwCfg: _f,
      smbiosStrings: _s,
      bootOrder: _b,
      ...rest
    } = oldVmConfig("vm-2", "two");
    expect(migrateVmConfig({ ...rest, version: 2 }, "net-default", [])).toEqual({
      ...rest,
      version: 11,
      kernelBoot: null,
      cloudInit: null,
      fwCfg: [],
      smbiosStrings: [],
      bootOrder: ["disk", "cdrom", "network"],
    });
  });

  it("gives a version 5 machine's cloud-init no files of the user's own", () => {
    const { fwCfg: _f, smbiosStrings: _s, bootOrder: _b, ...config } = oldVmConfig("vm-5", "five");
    const cloudInit = { user: "alice", passwordHash: null, sshKeys: ["k"] };
    const migrated = migrateVmConfig({ ...config, version: 5, cloudInit }, "net-default", []);
    expect(migrated).toEqual({
      ...config,
      version: 11,
      cloudInit: { ...cloudInit, custom: NO_CUSTOM_FILES },
      fwCfg: [],
      smbiosStrings: [],
      bootOrder: ["disk", "cdrom", "network"],
    });
  });

  it("gives a version 6 machine no fw_cfg items and no SMBIOS strings", () => {
    const { fwCfg: _f, smbiosStrings: _s, bootOrder: _b, ...config } = oldVmConfig("vm-6", "six");
    const migrated = migrateVmConfig({ ...config, version: 6 }, "net-default", []);
    expect(migrated).toEqual({ ...config, version: 11, fwCfg: [], smbiosStrings: [], bootOrder: DEFAULT_BOOT_ORDER });
  });

  it("keeps a version 10 machine's kind, under its new field's name", () => {
    const { machine, ...config } = newVmConfig("vm-10", "ten", FULL_KIND);
    expect(migrateVmConfig({ ...config, version: 10, arch: "old-full" }, "net-default", [])).toEqual({
      ...config,
      version: 11,
      machine: "old-full",
    });
    expect(machine).toBe("full");
  });

  it("makes a version 9 machine one of the first kind (it names none)", () => {
    const { machine: _m, ...config } = oldVmConfig("vm-9", "nine");
    expect(migrateVmConfig({ ...config, version: 9 }, "net-default", [])).toEqual({
      ...config,
      version: 11,
      machine: "",
    });
  });

  it("gives a version 8 machine the standard VGA", () => {
    const { screenDevice: _d, ...config } = oldVmConfig("vm-8", "eight");
    const migrated = migrateVmConfig({ ...config, version: 8 }, "net-default", []);
    expect(migrated).toEqual({ ...config, version: 11, screenDevice: "vga" });
  });

  it("gives a version 7 machine the default boot order", () => {
    const { bootOrder: _b, ...config } = oldVmConfig("vm-7", "seven");
    const migrated = migrateVmConfig({ ...config, version: 7 }, "net-default", []);
    expect(migrated).toEqual({ ...config, version: 11, bootOrder: ["disk", "cdrom", "network"] });
  });

  it("gives a version 4 machine no cloud-init", () => {
    const { cloudInit: _ci, fwCfg: _f, smbiosStrings: _s, bootOrder: _b, ...rest } = oldVmConfig("vm-4", "four");
    expect(migrateVmConfig({ ...rest, version: 4 }, "net-default", [])).toEqual({
      ...rest,
      version: 11,
      cloudInit: null,
      fwCfg: [],
      smbiosStrings: [],
      bootOrder: ["disk", "cdrom", "network"],
    });
  });

  it("drops a version 3 machine's URLs: it boots through the firmware again", () => {
    const {
      kernelBoot: _boot,
      cloudInit: _ci,
      fwCfg: _f,
      smbiosStrings: _s,
      bootOrder: _b,
      ...rest
    } = oldVmConfig("vm-3", "three");
    const saved = {
      ...rest,
      version: 3 as const,
      diskUrls: ["/disk.raw"],
      kernelBoot: { kernel: "/vmlinuz", initrd: "", cmdline: "console=ttyS0" },
    };
    const migrated = migrateVmConfig(saved, "net-default", []);
    expect(migrated).toEqual({
      ...rest,
      version: 11,
      kernelBoot: null,
      cloudInit: null,
      fwCfg: [],
      smbiosStrings: [],
      bootOrder: DEFAULT_BOOT_ORDER,
    });
    expect("diskUrls" in migrated).toBe(false);
  });
});

describe("kernel boot", () => {
  const kernelBoot = { kernel: "boot-kernel", initrd: null, cmdline: "console=ttyS0" };

  it("is something to boot", () => {
    expect(validateVmConfig({ ...newVmConfig("v", "k", FULL_KIND), kernelBoot }, { otherNames: [] }).errors).toEqual(
      [],
    );
  });

  it("needs a kernel", () => {
    const config = { ...newVmConfig("v", "k", FULL_KIND), kernelBoot: { ...kernelBoot, kernel: "" } };
    expect(validateVmConfig(config, { otherNames: [] }).errors).toEqual(["Choose the kernel to boot."]);
  });
});

describe("cloud-init", () => {
  const withUser = (
    cloudInit: { user: string; passwordHash: string | null; sshKeys: string[] },
    custom = { ...NO_CUSTOM_FILES },
  ) => ({
    ...bootable(),
    cloudInit: { ...cloudInit, custom },
  });

  it("warns about a user name Linux may refuse and a user nobody can log in as, but does not refuse them", () => {
    const ok = validateVmConfig(withUser({ user: "alice", passwordHash: "$6$s$h", sshKeys: [] }), { otherNames: [] });
    expect([ok.errors, ok.warnings]).toEqual([[], []]);
    const odd = validateVmConfig(withUser({ user: "Alice!", passwordHash: null, sshKeys: [] }), { otherNames: [] });
    expect([odd.errors.length, odd.warnings.length]).toEqual([0, 2]);
  });

  it("makes the seed's files", () => {
    const config = {
      ...withUser({ user: "alice", passwordHash: "$6$salt$hash", sshKeys: ["ssh-ed25519 AAAA alice@home"] }),
      name: "My Debian",
    };
    const [meta, user] = cloudInitFiles(config);
    expect(meta).toEqual({ name: "meta-data", data: 'instance-id: "id-1"\n' });
    expect(user.name).toBe("user-data");
    // as Proxmox VE makes it (without package_upgrade)
    expect(user.data.split("\n")).toEqual([
      "#cloud-config",
      "hostname: my-debian",
      "manage_etc_hosts: true",
      "fqdn: my-debian",
      'user: "alice"',
      'password: "$6$salt$hash"',
      "ssh_authorized_keys:",
      '  - "ssh-ed25519 AAAA alice@home"',
      "chpasswd:",
      "  expire: False",
      "users:",
      "  - default",
      "",
    ]);
    expect(cloudInitFiles(bootable())).toEqual([]);
  });

  it("passes the user's own files as they are, instead of what the fields make", () => {
    const custom = { ...NO_CUSTOM_FILES, userData: "#cloud-config\nruncmd: [true]\n", networkConfig: "version: 2\n" };
    const files = cloudInitFiles(withUser({ user: "", passwordHash: null, sshKeys: [] }, custom));
    expect(files.map((f) => f.name)).toEqual(["meta-data", "user-data", "network-config"]);
    expect(files[1].data).toBe("#cloud-config\nruncmd: [true]\n");
    expect(files[2].data).toBe("version: 2\n");
    // the fields are not checked when they make nothing
    const config = withUser({ user: "", passwordHash: null, sshKeys: [] }, custom);
    expect(validateVmConfig(config, { otherNames: [] }).errors).toEqual([]);
  });
});

describe("fw_cfg items and SMBIOS strings", () => {
  const check = (fwCfg: { name: string; text: string }[], smbiosStrings: string[] = []) =>
    validateVmConfig({ ...bootable(), fwCfg, smbiosStrings }, { otherNames: [] });

  it("takes names up to 55 bytes, once each, and warns outside opt/", () => {
    expect(check([{ name: "opt/com.coreos/config", text: "{}" }])).toEqual({ errors: [], warnings: [] });
    expect(check([{ name: `opt/${"x".repeat(52)}`, text: "" }]).errors).toHaveLength(1);
    expect(
      check([
        { name: "opt/a", text: "" },
        { name: "opt/a", text: "" },
      ]).errors,
    ).toHaveLength(1);
    expect(check([{ name: "", text: "" }]).errors).toHaveLength(1);
    expect(check([{ name: "etc/mine", text: "" }]).warnings).toHaveLength(1);
  });

  it("refuses empty SMBIOS strings", () => {
    expect(check([], ["io.systemd.credential:a=b"]).errors).toEqual([]);
    expect(check([], [""]).errors).toHaveLength(1);
  });
});
