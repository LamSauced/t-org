// Reactive view of this device's remote connection (for the UI), and a
// pairing link opened on this device waiting to be used.
import { parsePairing, type PairingPayload } from "./pairing.ts";
import { forgetRemote, remoteClient, remoteConfig, setOnConfigSaved } from "./remote/remote.ts";
import { clearSession } from "./state.svelte";

const PENDING = "t-org.pairing";

export const remote = $state({
  /** Paired with a server (this device connects remotely). */
  paired: remoteConfig() !== null,
  name: remoteConfig()?.name ?? "",
  state: "idle" as "idle" | "connecting" | "connected" | "failed",
  path: null as string | null,
  error: "",
});

/** Hook the UI state to the client (call after pairing or on start). */
export function watchRemote(): void {
  const cfg = remoteConfig();
  remote.paired = cfg !== null;
  remote.name = cfg?.name ?? "";
  setOnConfigSaved((updated) => {
    remote.name = updated.name;
  });
  const c = remoteClient();
  if (!c) return;
  c.onState = (s) => {
    remote.state = s;
    remote.path = c.path;
    remote.error = c.lastError;
  };
  remote.state = c.state;
}

export async function reconnect(): Promise<void> {
  remote.error = "";
  try {
    await remoteClient()?.connect();
  } catch (e) {
    remote.error = e instanceof Error ? e.message : String(e);
  }
}

export function forgetServer(): void {
  forgetRemote();
  clearSession();
  remote.paired = false;
  remote.name = "";
  remote.state = "idle";
  remote.path = null;
  remote.error = "";
}

/** A pairing link opened in the address bar: keep it out of history and remember it for the Connect screen. */
export function capturePairingLink(): void {
  const code = /^#pair=([A-Za-z0-9_-]+)/.exec(location.hash)?.[1];
  if (!code) return;
  sessionStorage.setItem(PENDING, code);
  history.replaceState(null, "", location.pathname + location.search + "#/connect");
}

export function pendingPairing(): PairingPayload | null {
  const p = sessionStorage.getItem(PENDING);
  if (!p) return null;
  try {
    return parsePairing(p);
  } catch {
    sessionStorage.removeItem(PENDING);
    return null;
  }
}

export function clearPendingPairing(): void {
  sessionStorage.removeItem(PENDING);
}
