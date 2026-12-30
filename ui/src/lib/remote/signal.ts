// Encrypted signaling with the server over Nostr relays. Mirrors
// crates/server/src/remote/signal.rs: AES-256-GCM, key = HKDF-SHA256(ECDH x).
import { secp256k1 } from "@noble/curves/secp256k1.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";
import { KIND, RelayPool, signEvent, verifyEvent, type NostrEvent } from "./nostr.ts";

export type FromServer =
  | { t: "config"; re: string; ice_servers: RTCIceServer[]; relays: string[]; name: string }
  | { t: "answer"; re: string; sid: string; sdp: RTCSessionDescriptionInit }
  | { t: "pair"; re: string; result: Record<string, unknown> }
  | { t: "pair_status"; re: string; result: Record<string, unknown> }
  | { t: "error"; re: string; message: string };

export type FromDevice =
  | { t: "config" }
  | { t: "offer"; sid: string; sdp: RTCSessionDescriptionInit }
  | { t: "pair"; req: unknown }
  | { t: "pair_status"; request_id: string };

const b64 = (b: Uint8Array) => btoa(String.fromCharCode(...b));
const unb64 = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

async function aesKey(secretHex: string, peerHex: string): Promise<CryptoKey> {
  const shared = secp256k1.getSharedSecret(hexToBytes(secretHex), hexToBytes("02" + peerHex)).slice(1, 33);
  const key = hkdf(sha256, shared, undefined, utf8ToBytes("t-org/signal/v1"), 32);
  return crypto.subtle.importKey("raw", key as BufferSource, "AES-GCM", false, ["encrypt", "decrypt"]);
}

async function seal(key: CryptoKey, plain: string): Promise<string> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = new Uint8Array(await crypto.subtle.encrypt({ name: "AES-GCM", iv }, key, utf8ToBytes(plain) as BufferSource));
  const out = new Uint8Array(12 + ct.length);
  out.set(iv);
  out.set(ct, 12);
  return b64(out);
}

async function open(key: CryptoKey, content: string): Promise<string | null> {
  try {
    const raw = unb64(content);
    const pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv: raw.slice(0, 12) }, key, raw.slice(12));
    return new TextDecoder().decode(pt);
  } catch {
    return null;
  }
}

/** Talks to one server through the relays, as one device. */
export class Signaler {
  private pool: RelayPool;
  private key: Promise<CryptoKey>;
  private waiting = new Map<string, (m: FromServer) => void>();
  private inflight = new Map<string, NostrEvent>();
  private server: string;
  private device: { secret: string; public: string };

  constructor(server: string, device: { secret: string; public: string }, relays: string[]) {
    this.server = server;
    this.device = device;
    this.key = aesKey(device.secret, server);
    this.pool = new RelayPool(
      relays,
      { kinds: [KIND], "#p": [device.public], authors: [server] },
      (e) => void this.onEvent(e),
      (ws) => {
        // Send any pending request to relays that finish connecting late.
        for (const ev of this.inflight.values()) {
          if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(["EVENT", ev]));
        }
      },
    );
  }

  private async onEvent(e: NostrEvent) {
    // Only the server's identity key, and only replies we're waiting for.
    if (e.pubkey !== this.server || !verifyEvent(e)) return;
    const plain = await open(await this.key, e.content);
    if (!plain) return;
    const m = JSON.parse(plain) as FromServer;
    this.waiting.get(m.re)?.(m);
  }

  /** Send a message and wait for the server's reply to it. */
  async ask(msg: FromDevice, timeoutMs = 15000): Promise<FromServer> {
    if (!(await this.pool.ready())) throw new Error("Can't reach any relay. Check your internet connection.");
    const ev = signEvent(this.device.secret, [["p", this.server]], await seal(await this.key, JSON.stringify(msg)));
    return new Promise((resolve, reject) => {
      const retry =
        timeoutMs > 4000
          ? setTimeout(() => {
              if (this.inflight.has(ev.id)) this.pool.publish(ev);
            }, 4000)
          : null;
      const done = () => {
        clearTimeout(t);
        if (retry) clearTimeout(retry);
        this.waiting.delete(ev.id);
        this.inflight.delete(ev.id);
      };
      const t = setTimeout(() => {
        done();
        reject(new Error("The server didn't answer. Is it running, with remote access on?"));
      }, timeoutMs);
      this.waiting.set(ev.id, (m) => {
        done();
        resolve(m);
      });
      this.inflight.set(ev.id, ev);
      this.pool.publish(ev);
    });
  }

  close() {
    this.inflight.clear();
    this.waiting.clear();
    this.pool.close();
  }
}
