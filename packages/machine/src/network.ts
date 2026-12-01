// A subnet as the machines take it (`a.b.c.d/n`): its base address and prefix.

export interface Subnet {
  /** The network address as a 32-bit unsigned number. */
  base: number;
  prefix: number;
}

function parseAddress(text: string): number | undefined {
  const parts = text.split(".");
  if (parts.length !== 4) return undefined;
  let value = 0;
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return undefined;
    const byte = Number(part);
    if (byte > 255) return undefined;
    value = value * 256 + byte;
  }
  return value;
}

/** A subnet from CIDR text, or undefined when the text is not one (host bits must be zero). */
export function parseSubnet(text: string): Subnet | undefined {
  const match = /^(\S+)\/(\d{1,2})$/.exec(text.trim());
  if (match === null) return undefined;
  const base = parseAddress(match[1]);
  const prefix = Number(match[2]);
  if (base === undefined || prefix < 0 || prefix > 32) return undefined;
  if (base % 2 ** (32 - prefix) !== 0) return undefined;
  return { base, prefix };
}
