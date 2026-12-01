// Virtual networks: switches the user creates in this browser. Machines plug their network cards into them; machines
// on one network reach each other, in any tab. Tidemark can serve the network (DHCP, DNS and a gateway at the first
// address of the subnet) and carry it out to the internet through the relay.

/** Version of the saved shape. Bump it when the shape changes, and migrate old saves when reading them. */
export const NETWORK_CONFIG_VERSION = 1;

export interface NetworkConfig {
  version: typeof NETWORK_CONFIG_VERSION;
  id: string;
  name: string;
  /** IPv4 subnet in CIDR form, e.g. "10.0.1.0/24". */
  subnet: string;
  /** Tidemark answers DHCP and DNS and is the gateway. Off: the guests configure the network themselves. */
  services: boolean;
  /** Out to the internet through the relay (the guests' TCP and UDP; DNS for outside names). Needs the services: the
   *  guests find the gateway and the DNS server by DHCP. */
  internet: boolean;
  notes: string;
}

export const NETWORK_LIMITS = { nameLength: 64, minPrefix: 8, maxPrefix: 30 } as const;

/** The name of the network made on first use, so a new machine has somewhere to plug in. */
export const DEFAULT_NETWORK_NAME = "Default";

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

export function formatAddress(value: number): string {
  return [24, 16, 8, 0].map((shift) => Math.floor(value / 2 ** shift) % 256).join(".");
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

function overlaps(a: Subnet, b: Subnet): boolean {
  const aEnd = a.base + 2 ** (32 - a.prefix);
  const bEnd = b.base + 2 ** (32 - b.prefix);
  return a.base < bEnd && b.base < aEnd;
}

/** The private ranges of RFC 1918. */
const PRIVATE = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"].map((text) => parseSubnet(text)!);

/** Whether the subnet lies wholly inside one of the private ranges. */
function isPrivate(subnet: Subnet): boolean {
  return PRIVATE.some((range) => subnet.prefix >= range.prefix && overlaps(subnet, range));
}

/** What tidemark answers on a subnet when it serves it: the gateway and the addresses DHCP hands out. */
export function subnetPlan(subnet: Subnet): { gateway: string; firstLease: string; lastLease: string; size: number } {
  const size = 2 ** (32 - subnet.prefix);
  return {
    gateway: formatAddress(subnet.base + 1),
    firstLease: formatAddress(subnet.base + 2),
    lastLease: formatAddress(subnet.base + size - 2),
    size,
  };
}

/** The first 10.0.N.0/24 that no network uses. */
export function nextFreeSubnet(others: string[]): string {
  const taken = others.map(parseSubnet).filter((subnet) => subnet !== undefined);
  for (let third = 1; third < 256; third++) {
    const candidate = { base: parseAddress(`10.0.${third}.0`)!, prefix: 24 };
    if (!taken.some((subnet) => overlaps(subnet, candidate))) return `10.0.${third}.0/24`;
  }
  return "10.1.0.0/24";
}

export function newNetworkConfig(id: string, name: string, others: string[]): NetworkConfig {
  return {
    version: NETWORK_CONFIG_VERSION,
    id,
    name,
    subnet: nextFreeSubnet(others),
    services: true,
    internet: false,
    notes: "",
  };
}

export interface NetworkValidation {
  errors: string[];
  warnings: string[];
}

export function validateNetworkConfig(
  config: NetworkConfig,
  others: Pick<NetworkConfig, "name" | "subnet">[],
): NetworkValidation {
  const errors: string[] = [];
  const warnings: string[] = [];
  const name = config.name.trim();
  if (name === "") errors.push("The network needs a name.");
  if (name.length > NETWORK_LIMITS.nameLength) {
    errors.push(`The name is longer than ${NETWORK_LIMITS.nameLength} characters.`);
  }
  if (others.some((other) => other.name.trim().toLowerCase() === name.toLowerCase())) {
    errors.push(`Another network is already called "${name}".`);
  }

  const subnet = parseSubnet(config.subnet);
  if (subnet === undefined) {
    errors.push(`"${config.subnet}" is not a subnet: write it as an address and a prefix, like 10.0.1.0/24.`);
  } else if (subnet.prefix < NETWORK_LIMITS.minPrefix || subnet.prefix > NETWORK_LIMITS.maxPrefix) {
    errors.push(`The prefix must be from /${NETWORK_LIMITS.minPrefix} to /${NETWORK_LIMITS.maxPrefix}.`);
  } else {
    if (!isPrivate(subnet)) warnings.push("The subnet is not a private range (10/8, 172.16/12, 192.168/16).");
    const clash = others.find((other) => {
      const theirs = parseSubnet(other.subnet);
      return theirs !== undefined && overlaps(subnet, theirs);
    });
    if (clash !== undefined) {
      warnings.push(`The subnet overlaps "${clash.name}" (${clash.subnet}); a machine on both cannot tell them apart.`);
    }
  }

  if (config.internet && !config.services) {
    errors.push("Out to the internet needs Tidemark's services: the guests find the gateway and DNS by DHCP.");
  }
  return { errors, warnings };
}
