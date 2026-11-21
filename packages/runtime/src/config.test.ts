import { describe, expect, it } from "vite-plus/test";

import { NO_CUSTOM_FILES, cloudInitFiles, migrateVmConfig, newMac, newVmConfig, validateVmConfig } from "./config.ts";

function bootable() {
  return { ...newVmConfig("id-1", "debian"), cdroms: ["iso-1"] };
}

describe("validateVmConfig", () => {
  it("accepts a new machine with an ISO", () => {
    expect(validateVmConfig(bootable(), { otherNames: [] })).toEqual({ errors: [], warnings: [] });
  });

  it("refuses a machine with nothing to boot", () => {
    const { errors } = validateVmConfig(newVmConfig("id-1", "empty"), { otherNames: [] });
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
      { ...bootable(), memoryMib: 1024, cpu: { model: "x86-64-v2", features: [], count: 8 } },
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
  it("gives a version 1 machine with a network one card on the default network", () => {
    const { nics: _nics, kernelBoot: _boot, cloudInit: _ci, ...rest } = newVmConfig("vm-1", "old");
    const local = migrateVmConfig({ ...rest, version: 1, network: "local" }, "net-default", []);
    expect(local.version).toBe(6);
    expect(local.kernelBoot).toBeNull();
    expect(local.cloudInit).toBeNull();
    expect(local.nics).toHaveLength(1);
    expect(local.nics[0].network).toBe("net-default");
    expect("network" in local).toBe(false);
    expect(migrateVmConfig({ ...rest, version: 1, network: "none" }, "net-default", []).nics).toEqual([]);
  });

  it("gives a version 2 machine no kernel boot", () => {
    const { kernelBoot: _boot, cloudInit: _ci, ...rest } = newVmConfig("vm-2", "two");
    expect(migrateVmConfig({ ...rest, version: 2 }, "net-default", [])).toEqual({
      ...rest,
      version: 6,
      kernelBoot: null,
      cloudInit: null,
    });
  });

  it("gives a version 5 machine's cloud-init no files of the user's own", () => {
    const config = newVmConfig("vm-5", "five");
    const cloudInit = { user: "alice", passwordHash: null, sshKeys: ["k"] };
    const migrated = migrateVmConfig({ ...config, version: 5, cloudInit }, "net-default", []);
    expect(migrated).toEqual({ ...config, version: 6, cloudInit: { ...cloudInit, custom: NO_CUSTOM_FILES } });
  });

  it("gives a version 4 machine no cloud-init", () => {
    const { cloudInit: _ci, ...rest } = newVmConfig("vm-4", "four");
    expect(migrateVmConfig({ ...rest, version: 4 }, "net-default", [])).toEqual({
      ...rest,
      version: 6,
      cloudInit: null,
    });
  });

  it("drops a version 3 machine's URLs: it boots through the firmware again", () => {
    const { kernelBoot: _boot, cloudInit: _ci, ...rest } = newVmConfig("vm-3", "three");
    const saved = {
      ...rest,
      version: 3 as const,
      diskUrls: ["/disk.raw"],
      kernelBoot: { kernel: "/vmlinuz", initrd: "", cmdline: "console=ttyS0" },
    };
    const migrated = migrateVmConfig(saved, "net-default", []);
    expect(migrated).toEqual({ ...rest, version: 6, kernelBoot: null, cloudInit: null });
    expect("diskUrls" in migrated).toBe(false);
  });
});

describe("kernel boot", () => {
  const kernelBoot = { kernel: "boot-kernel", initrd: null, cmdline: "console=ttyS0" };

  it("is something to boot", () => {
    expect(validateVmConfig({ ...newVmConfig("v", "k"), kernelBoot }, { otherNames: [] }).errors).toEqual([]);
  });

  it("needs a kernel", () => {
    const config = { ...newVmConfig("v", "k"), kernelBoot: { ...kernelBoot, kernel: "" } };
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

  it("needs a valid user name and a way to log in", () => {
    const ok = withUser({ user: "alice", passwordHash: "$6$s$h", sshKeys: [] });
    expect(validateVmConfig(ok, { otherNames: [] }).errors).toEqual([]);
    const bad = validateVmConfig(withUser({ user: "Alice!", passwordHash: null, sshKeys: [] }), { otherNames: [] });
    expect(bad.errors).toHaveLength(2);
  });

  it("makes the seed's files", () => {
    const config = {
      ...withUser({ user: "alice", passwordHash: "$6$salt$hash", sshKeys: ["ssh-ed25519 AAAA alice@home"] }),
      name: "My Debian",
    };
    const [meta, user] = cloudInitFiles(config);
    expect(meta).toEqual({ name: "meta-data", data: 'instance-id: "id-1"\nlocal-hostname: "my-debian"\n' });
    expect(user.name).toBe("user-data");
    expect(user.data.split("\n")).toEqual([
      "#cloud-config",
      "users:",
      '  - name: "alice"',
      "    shell: /bin/bash",
      '    sudo: "ALL=(ALL) NOPASSWD:ALL"',
      "    lock_passwd: false",
      '    hashed_passwd: "$6$salt$hash"',
      "    ssh_authorized_keys:",
      '      - "ssh-ed25519 AAAA alice@home"',
      "ssh_pwauth: false",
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
