// The guest agent's bytes from the page to the thread that holds the machine's devices.

/** What the page sends the guest agent (qemu-ga, on the machine's port `org.qemu.guest_agent.0`): a ring of bytes
 *  after two words, the next byte to read and the next to write. */
export const AGENT_BYTES = 64 * 1024;
export const AGENT_RING_BYTES = 8 + AGENT_BYTES;

/** Put what fits of `bytes` into the agent's ring: how many went in. */
export function agentPut(ring: SharedArrayBuffer, bytes: ArrayLike<number>): number {
  const words = new Int32Array(ring, 0, 2);
  const data = new Uint8Array(ring, 8);
  const read = Atomics.load(words, 0);
  let write = Atomics.load(words, 1);
  let n = 0;
  while (n < bytes.length && (write + 1) % AGENT_BYTES !== read) {
    data[write] = bytes[n++];
    write = (write + 1) % AGENT_BYTES;
  }
  Atomics.store(words, 1, write);
  return n;
}

/** Take what waits in the agent's ring, up to `out`'s length: how many. */
export function agentTake(ring: SharedArrayBuffer, out: Uint8Array): number {
  const words = new Int32Array(ring, 0, 2);
  const data = new Uint8Array(ring, 8);
  let read = Atomics.load(words, 0);
  const write = Atomics.load(words, 1);
  let n = 0;
  while (n < out.length && read !== write) {
    out[n++] = data[read];
    read = (read + 1) % AGENT_BYTES;
  }
  Atomics.store(words, 0, read);
  return n;
}
