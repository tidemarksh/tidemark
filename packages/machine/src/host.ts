// What this browser and device offer, as far as the page can tell.

export interface HostInfo {
  /** Hardware threads (`navigator.hardwareConcurrency`; Safari rounds it to 4 or 8). */
  threads: number | undefined;
  /** Approximate device memory in GiB (`navigator.deviceMemory`; Chromium only). */
  memoryGib: number | undefined;
  /** Shared memory between workers needs a cross-origin isolated page (COOP and COEP headers). */
  crossOriginIsolated: boolean;
  /** WebAssembly memories with 64-bit addresses. */
  memory64: boolean;
  userAgent: string;
}

/** The smallest module with a 64-bit memory: `(module (memory i64 1))`. */
const MEMORY64_MODULE = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x03, 0x01, 0x04, 0x01]);

export function supportsMemory64(): boolean {
  try {
    return WebAssembly.validate(MEMORY64_MODULE);
  } catch {
    return false;
  }
}

export function hostInfo(): HostInfo {
  const memory = (navigator as Navigator & { deviceMemory?: number }).deviceMemory;
  return {
    threads: navigator.hardwareConcurrency || undefined,
    memoryGib: typeof memory === "number" ? memory : undefined,
    crossOriginIsolated: globalThis.crossOriginIsolated === true,
    memory64: supportsMemory64(),
    userAgent: navigator.userAgent,
  };
}

export interface StorageInfo {
  usageBytes: number | undefined;
  quotaBytes: number | undefined;
  /** Whether the browser promised not to evict this origin's storage. */
  persisted: boolean;
}

export async function storageInfo(): Promise<StorageInfo> {
  const estimate = await navigator.storage.estimate();
  return {
    usageBytes: estimate.usage,
    quotaBytes: estimate.quota,
    persisted: await navigator.storage.persisted(),
  };
}

/** Ask the browser not to evict this origin's storage. Firefox asks the user; other browsers decide by themselves. */
export async function requestPersistentStorage(): Promise<boolean> {
  return navigator.storage.persist();
}
