import { describe, expect, it } from "vite-plus/test";

import { kindOf } from "./machines.ts";
import { FULL_KIND, SMALL_KIND } from "./test-kinds.ts";

describe("kindOf", () => {
  const kinds = [FULL_KIND, SMALL_KIND];

  it("finds a kind by its name, or by a name it had before", () => {
    expect(kindOf(kinds, "small")).toBe(SMALL_KIND);
    expect(kindOf(kinds, "old-full")).toBe(FULL_KIND);
  });

  it("takes the first kind for a machine that names none, or one not served", () => {
    expect(kindOf(kinds, "")).toBe(FULL_KIND);
    expect(kindOf(kinds, "elsewhere")).toBe(FULL_KIND);
  });
});
