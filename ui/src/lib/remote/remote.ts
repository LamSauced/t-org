// This device's remote connection to a paired t-org server: the stored
// pairing (localStorage), pairing itself over the relays, and the client.
import { newDeviceKey, pairRequest, type PairingPayload } from "../pairing.ts";
import { RemoteClient, type RemoteConfig } from "./client.ts";
import { Signaler } from "./signal.ts";

const KEY = "t-org.remote";

export function remoteConfig(): RemoteConfig | null {
  try {
    const v = JSON.parse(localStorage.getItem(KEY) ?? "null") as RemoteConfig | null;
    return v && /^[0-9a-f]{64}$/.test(v.server) && v.device?.secret ? v : null;
  } catch {
    return null;
  }
}

export function saveRemote(cfg: RemoteConfig) {
  localStorage.setItem(KEY, JSON.stringify(cfg));
  client?.close();
  client = null;
}

export function forgetRemote() {
  localStorage.removeItem(KEY);
  client?.close();
  client = null;
}

let client: RemoteClient | null = null;
let onConfigSaved: (cfg: RemoteConfig) => void = () => {};

export function setOnConfigSaved(fn: (cfg: RemoteConfig) => void) {
  onConfigSaved = fn;
}

/** The client for the paired server, if this device uses remote access. */
export function remoteClient(): RemoteClient | null {
  if (client) return client;
  const cfg = remoteConfig();
  if (!cfg) return null;
  client = new RemoteClient(cfg);
  client.onConfig = (u) => {
    const cur = remoteConfig();
    if (!cur) return;
    const sameRelays = cur.relays.length === u.relays.length && cur.relays.every((r, i) => r === u.relays[i]);
    const nextName = u.name || cur.name;
    if (sameRelays && nextName === cur.name) return;
    const updated: RemoteConfig = { ...cur, relays: u.relays, name: nextName };
    localStorage.setItem(KEY, JSON.stringify(updated));
    onConfigSaved(updated);
  };
  return client;
}

export type PairProgress = { status: "waiting" } | { status: "paired" };

/**
 * Pair this device using a scanned code. Resolves with the configuration to
 * save (`saveRemote`) once paired; `onWaiting` is called if the user must first
 * allow the device on a signed-in device.
 */
export async function pairViaRelays(p: PairingPayload, deviceName: string, onWaiting: () => void): Promise<RemoteConfig> {
  const device = newDeviceKey();
  const signaler = new Signaler(p.s, device, p.r);
  try {
    const r = await signaler.ask({ t: "pair", req: pairRequest(p, device, deviceName) });
    if (r.t !== "pair") throw new Error("unexpected reply");
    const res = r.result as { status?: string; request_id?: string; error?: string };
    if (res.error) throw new Error(res.error);
    if (res.status === "pending" && res.request_id) {
      onWaiting();
      const deadline = Date.now() + 10 * 60_000;
      for (;;) {
        if (Date.now() > deadline) throw new Error("Nobody allowed this device in time. Pair it again.");
        await new Promise((r) => setTimeout(r, 2500));
        const s = await signaler.ask({ t: "pair_status", request_id: res.request_id });
        const st = (s.t === "pair_status" ? s.result : {}) as { status?: string };
        if (st.status === "approved") break;
        if (st.status === "denied") throw new Error("The pairing was denied.");
        if (st.status === "expired") throw new Error("The pairing request expired. Pair it again.");
      }
    } else if (res.status !== "paired") {
      throw new Error("unexpected reply");
    }
    return { server: p.s, relays: p.r, name: p.n, device, deviceName };
  } finally {
    signaler.close();
  }
}
