// A relay (`tm-relay`, or any Wisp server): its WebSocket URL and, when it asks for them, a user name and password.
export interface RelaySettings {
  /** `ws://` or `wss://`, normally ending in `/` (Wisp's convention) */
  url: string;
  user: string;
  password: string;
}
