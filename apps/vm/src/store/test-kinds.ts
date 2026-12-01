// Machine kinds for tests: made up, with what the tests need of them.

import type { KindInfo as MachineKind } from "@tidemarksh/sdk";

/** A kind with everything: both firmwares, every screen, two CPU models and some features, SMBIOS. */
export const FULL_KIND: MachineKind = {
  kind: "full",
  formerly: ["old-full"],
  name: "Full",
  description: "a test machine with everything",
  firmware: ["uefi", "bios"],
  screens: ["vga", "virtio", "virgl"],
  cpuModels: ["model-1", "model-2"],
  cpuModel: "model-1",
  cpuFeatures: ["aes", "pclmulqdq", "sha"],
  kernelConsole: "console=ttyS0",
  smbios: true,
  isa: "x86_64",
};

/** A kind with UEFI only, no standard VGA, one CPU model and no features, no SMBIOS. */
export const SMALL_KIND: MachineKind = {
  kind: "small",
  formerly: [],
  name: "Small",
  description: "a test machine with less",
  firmware: ["uefi"],
  screens: ["virtio", "virgl"],
  cpuModels: ["model-s"],
  cpuModel: "model-s",
  cpuFeatures: [],
  kernelConsole: "console=ttyAMA0",
  smbios: false,
  isa: "aarch64",
};
