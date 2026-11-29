import { describe, expect, it } from "vite-plus/test";

import { AGENT_RING_BYTES, AgentQueue, agentTake } from "./agent.ts";

describe("AgentQueue", () => {
  it("moves bytes many times the ring's size through it, in order, as the other side takes them", () => {
    const ring = new SharedArrayBuffer(AGENT_RING_BYTES);
    const q = new AgentQueue();
    const sent: Uint8Array[] = [];
    // (three chunks, the second larger than the ring)
    for (const size of [1000, 200_000, 70_000]) {
      const chunk = Uint8Array.from({ length: size }, (_, i) => (i * 7 + size) & 0xff);
      sent.push(chunk);
      q.push(chunk);
    }
    const got: Uint8Array[] = [];
    const take = new Uint8Array(5000);
    for (let rounds = 0; !q.empty && rounds < 10_000; rounds++) {
      q.feed(ring);
      const n = agentTake(ring, take);
      got.push(take.slice(0, n));
    }
    for (;;) {
      const n = agentTake(ring, take);
      if (n === 0) break;
      got.push(take.slice(0, n));
    }
    const join = (parts: Uint8Array[]) => {
      const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
      let at = 0;
      for (const p of parts) {
        out.set(p, at);
        at += p.length;
      }
      return out;
    };
    expect(q.empty).toBe(true);
    expect(join(got)).toEqual(join(sent));
  });
});
