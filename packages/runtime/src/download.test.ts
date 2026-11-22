import { describe, expect, it } from "vite-plus/test";

import { checkUrl, fileNameOf } from "./download.ts";

describe("fileNameOf", () => {
  it("takes the last part of the path, decoded, without the query", () => {
    expect(fileNameOf("https://example.org/iso/debian%2013.iso?mirror=1")).toBe("debian 13.iso");
    expect(fileNameOf("https://example.org/")).toBe("download");
    expect(fileNameOf("not a url")).toBe("download");
  });
});

describe("checkUrl", () => {
  it("refuses what is not an http or https URL without asking anyone", async () => {
    expect(await checkUrl("ftp://example.org/a.iso")).toEqual({ ok: false, reason: "invalid" });
    expect(await checkUrl("debian.iso")).toEqual({ ok: false, reason: "invalid" });
  });
});
