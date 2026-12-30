// Just enough Nostr (NIP-01) to find the server: signed ephemeral events and a
// pool of relay connections. Mirrors crates/server/src/remote/nostr.rs.
import { schnorr } from "@noble/curves/secp256k1.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex, hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";

export const KIND = 25050;
const MAX_SKEW = 600;

export interface NostrEvent {
  id: string;
  pubkey: string;
  created_at: number;
  kind: number;
  tags: string[][];
  content: string;
  sig: string;
}

function eventId(e: Omit<NostrEvent, "id" | "sig">): Uint8Array {
  return sha256(utf8ToBytes(JSON.stringify([0, e.pubkey, e.created_at, e.kind, e.tags, e.content])));
}

export function signEvent(secretHex: string, tags: string[][], content: string): NostrEvent {
  const secret = hexToBytes(secretHex);
  const base = { pubkey: bytesToHex(schnorr.getPublicKey(secret)), created_at: Math.floor(Date.now() / 1000), kind: KIND, tags, content };
  const id = eventId(base);
  return { ...base, id: bytesToHex(id), sig: bytesToHex(schnorr.sign(id, secret)) };
}

export function verifyEvent(e: NostrEvent): boolean {
  try {
    const id = eventId(e);
    if (bytesToHex(id) !== e.id) return false;
    if (Math.abs(Date.now() / 1000 - e.created_at) > MAX_SKEW) return false;
    return schnorr.verify(hexToBytes(e.sig), id, hexToBytes(e.pubkey));
  } catch {
    return false;
  }
}

/** Connections to several relays; reconnects on its own. */
export class RelayPool {
  private sockets = new Map<string, WebSocket>();
  private closed = false;
  private backoff = new Map<string, number>();
  private waiters: (() => void)[] = [];
  private filter: Record<string, unknown>;
  private onEvent: (e: NostrEvent) => void;
  private onOpen?: (ws: WebSocket) => void;
  private totalRelays: number;

  constructor(relays: string[], filter: Record<string, unknown>, onEvent: (e: NostrEvent) => void, onOpen?: (ws: WebSocket) => void) {
    this.filter = filter;
    this.onEvent = onEvent;
    this.onOpen = onOpen;
    this.totalRelays = relays.length;
    for (const r of relays) this.connect(r);
  }

  private connect(url: string) {
    if (this.closed) return;
    let ws: WebSocket;
    try {
      ws = new WebSocket(url);
    } catch {
      return this.retry(url);
    }
    ws.onopen = () => {
      this.backoff.set(url, 1000);
      ws.send(JSON.stringify(["REQ", "t-org", this.filter]));
      this.sockets.set(url, ws);
      this.onOpen?.(ws);
      this.waiters.splice(0).forEach((w) => w());
    };
    ws.onmessage = (m) => {
      try {
        const v = JSON.parse(typeof m.data === "string" ? m.data : "");
        if (v[0] === "EVENT" && v[2]) this.onEvent(v[2] as NostrEvent);
      } catch {
        // not for us
      }
    };
    ws.onclose = () => {
      this.sockets.delete(url);
      this.retry(url);
    };
    ws.onerror = () => ws.close();
  }

  private retry(url: string) {
    if (this.closed) return;
    const b = this.backoff.get(url) ?? 1000;
    this.backoff.set(url, Math.min(b * 2, 30000));
    setTimeout(() => this.connect(url), b);
  }

  /** Resolves once at least one relay is connected, giving slower relays up to 250 ms to join. */
  async ready(ms = 8000): Promise<boolean> {
    if (!this.sockets.size) {
      const ok = await new Promise<boolean>((resolve) => {
        const t = setTimeout(() => resolve(this.sockets.size > 0), ms);
        this.waiters.push(() => {
          clearTimeout(t);
          resolve(true);
        });
      });
      if (!ok) return false;
    }
    if (this.sockets.size < this.totalRelays) {
      const deadline = Date.now() + 250;
      while (this.sockets.size < this.totalRelays && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 50));
      }
    }
    return this.sockets.size > 0;
  }

  get connectedCount() {
    return this.sockets.size;
  }

  publish(e: NostrEvent) {
    const msg = JSON.stringify(["EVENT", e]);
    for (const ws of this.sockets.values()) if (ws.readyState === WebSocket.OPEN) ws.send(msg);
  }

  close() {
    this.closed = true;
    for (const ws of this.sockets.values()) ws.close();
    this.sockets.clear();
  }
}
