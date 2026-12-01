// The portal's broker: a SharedWorker of the machine's page's origin. A machine's tab names each portal it serves
// (`{ host: name }`, with the port the broker asks it on); the iframe of that origin in a portal's page asks for a
// connection (`{ want: name }`), and the broker makes one: one end to the machine's tab, the other to the iframe.
// (A page that is cross-origin isolated has no opener relation to the portal's tab: they meet here.)

interface BrokerScope {
  onconnect: ((event: MessageEvent) => void) | null;
}

/** the machine tabs' ports, by the portal's name */
const hosts = new Map<string, MessagePort>();

(globalThis as unknown as BrokerScope).onconnect = (event) => {
  const port = event.ports[0];
  port.onmessage = (message: MessageEvent<{ host?: string; gone?: string; want?: string }>) => {
    const { host, gone, want } = message.data;
    if (host !== undefined) hosts.set(host, message.ports[0]);
    if (gone !== undefined) hosts.delete(gone);
    if (want !== undefined) {
      const tab = hosts.get(want);
      if (tab === undefined) {
        port.postMessage({ none: true });
        return;
      }
      const channel = new MessageChannel();
      tab.postMessage({ serve: true }, [channel.port1]);
      port.postMessage({ port: true }, [channel.port2]);
    }
  };
};
