import { describe, expect, it } from "vite-plus/test";

import { migrateVmConfig, newMac, newVmConfig, validateVmConfig } from "./config.ts";

function bootable() {
  return { ...newVmConfig("id-1", "debian"), cdroms: ["iso-1"] };
}

describe("validateVmConfig", () => {
  it("accepts a new machine with an ISO", () => {
    expect(validateVmConfig(bootable(), { otherNames: [] })).toEqual({ errors: [], warnings: [] });
  });

  it("refuses a machine with nothing to boot", () => {
    const { errors } = validateVmConfig(newVmConfig("id-1", "empty"), { otherNames: [] });
    expect(errors).toEqual(["The machine has nothing to boot: attach a disk or an ISO."]);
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
    const { nics: _nics, ...rest } = newVmConfig("vm-1", "old");
    const local = migrateVmConfig({ ...rest, version: 1, network: "local" }, "net-default", []);
    expect(local.version).toBe(2);
    expect(local.nics).toHaveLength(1);
    expect(local.nics[0].network).toBe("net-default");
    expect("network" in local).toBe(false);
    expect(migrateVmConfig({ ...rest, version: 1, network: "none" }, "net-default", []).nics).toEqual([]);
  });
});
