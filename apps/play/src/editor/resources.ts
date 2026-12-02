// What the editor's page and its Service Worker (resources-sw.ts) share: where the workbench fetches the guest's files,
// and what the page answers for one.

/** The path the workbench fetches the guest's files at (its `remoteResourceProvider`'s). */
export const RESOURCE_PATH = "/code-remote-resource";

/** The page's answer: the workbench's, to one request (or null: this page has no answer). */
export interface ResourceAnswer {
  status: number;
  body: Uint8Array<ArrayBuffer>;
  headers: Record<string, string>;
}
