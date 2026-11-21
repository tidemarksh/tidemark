import { describe, expect, it } from "vite-plus/test";

import { nameFromIso, uniqueName } from "./format.ts";

describe("nameFromIso", () => {
  it("keeps the first word and the major version", () => {
    expect(nameFromIso("debian-13.2.0-amd64-netinst.iso")).toBe("debian-13");
    expect(nameFromIso("ubuntu-24.04.3-live-server-amd64.iso")).toBe("ubuntu-24");
    expect(nameFromIso("alpine-virt-3.22.2-x86_64.iso")).toBe("alpine");
    expect(nameFromIso("Fedora-Server-netinst-x86_64-43.iso")).toBe("fedora");
    expect(nameFromIso("123.iso")).toBe("");
  });
});

describe("uniqueName", () => {
  it("adds a number when the name is taken, ignoring case", () => {
    expect(uniqueName("debian-13", [])).toBe("debian-13");
    expect(uniqueName("debian-13", ["Debian-13", "debian-13-2"])).toBe("debian-13-3");
  });
});
