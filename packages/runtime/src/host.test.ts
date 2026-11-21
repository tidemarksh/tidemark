import { describe, expect, it } from "vite-plus/test";

import { supportsMemory64 } from "./host.ts";

describe("supportsMemory64", () => {
  it("is true on the Node the tests run on, whose V8 has 64-bit memories", () => {
    expect(supportsMemory64()).toBe(true);
  });
});
