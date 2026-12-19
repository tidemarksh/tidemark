export const RESOURCE_PATH = "/code-remote-resource";

export interface ResourceAnswer {
  status: number;
  body: Uint8Array<ArrayBuffer>;
  headers: Record<string, string>;
}
