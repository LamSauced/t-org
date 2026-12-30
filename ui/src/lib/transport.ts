// Every API request goes through here: over the network to the server this
// page came from, or through the remote connection when this device reaches
// its server via remote access.
import { remoteClient } from "./remote/remote";

export function apiFetch(path: string, init: RequestInit = {}): Promise<Response> {
  const remote = remoteClient();
  return remote ? remote.fetch(path, init) : fetch(path, init);
}
