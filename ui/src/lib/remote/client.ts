// The app's API over a WebRTC data channel to a paired server (mirrors
// crates/server/src/remote/tunnel.rs). `fetch(path, init)` behaves like
// window.fetch for /api/ paths: streamed responses (the live event stream
// works), chunked uploads, AbortSignal. Connects on first use and again after
// the connection drops.
import { Signaler } from "./signal.ts";

const REQ_HEAD = 1, REQ_BODY = 2, REQ_END = 3, RES_HEAD = 4, RES_BODY = 5, RES_END = 6, CANCEL = 7, RES_ERROR = 8;
const CHUNK = 16 * 1024;
const HIGH_WATER = 1024 * 1024;

export interface RemoteConfig {
  /** Server identity (hex public key). */
  server: string;
  relays: string[];
  name: string;
  device: { secret: string; public: string };
  deviceName: string;
}

export type RemoteState = "idle" | "connecting" | "connected" | "failed";

function frame(type: number, id: number, payload?: Uint8Array): ArrayBuffer {
  const f = new Uint8Array(5 + (payload?.length ?? 0));
  f[0] = type;
  new DataView(f.buffer).setUint32(1, id);
  if (payload) f.set(payload, 5);
  return f.buffer;
}

interface Pending {
  resolve: (r: Response) => void;
  reject: (e: Error) => void;
  stream?: ReadableStreamDefaultController<Uint8Array>;
  cleanupAbort?: () => void;
}

export class RemoteClient {
  state: RemoteState = "idle";
  /** "direct" or "relayed" once connected. */
  path: string | null = null;
  lastError = "";
  onState: (s: RemoteState) => void = () => {};
  onConfig: (u: { relays: string[]; name: string }) => void = () => {};
  private signaler: Signaler;
  private pc: RTCPeerConnection | null = null;
  private dc: RTCDataChannel | null = null;
  private connecting: Promise<void> | null = null;
  private pending = new Map<number, Pending>();
  private nextId = 1;
  private ice: RTCIceServer[] = [];

  constructor(cfg: RemoteConfig) {
    this.signaler = new Signaler(cfg.server, cfg.device, cfg.relays);
  }

  private set(s: RemoteState) {
    this.state = s;
    this.onState(s);
  }

  connect(): Promise<void> {
    if (this.dc?.readyState === "open") return Promise.resolve();
    this.connecting ??= this.doConnect().finally(() => (this.connecting = null));
    return this.connecting;
  }

  private async doConnect() {
    this.lastError = "";
    this.set("connecting");
    let pc: RTCPeerConnection | null = null;
    try {
      const c = await this.signaler.ask({ t: "config" });
      if (c.t !== "config") throw new Error("unexpected reply");
      this.ice = c.ice_servers;
      if (Array.isArray(c.relays) && c.relays.length > 0) this.onConfig({ relays: c.relays, name: c.name });
      pc = new RTCPeerConnection({ iceServers: this.ice });
      const dc = pc.createDataChannel("t-org");
      dc.binaryType = "arraybuffer";
      dc.bufferedAmountLowThreshold = 256 * 1024;
      await pc.setLocalDescription(await pc.createOffer());
      // Non-trickle: send all candidates at once.
      const peer = pc;
      await new Promise<void>((resolve) => {
        if (peer.iceGatheringState === "complete") return resolve();
        const t = setTimeout(resolve, 4000);
        peer.addEventListener("icegatheringstatechange", () => {
          if (peer.iceGatheringState === "complete") {
            clearTimeout(t);
            resolve();
          }
        });
      });
      const sid = crypto.randomUUID();
      const a = await this.signaler.ask({ t: "offer", sid, sdp: pc.localDescription!.toJSON() }, 20000);
      if (a.t === "error") throw new Error(a.message);
      if (a.t !== "answer") throw new Error("unexpected reply");
      // Attach open/failure handlers before setRemoteDescription so a fast LAN open can't be missed.
      const opened = new Promise<void>((resolve, reject) => {
        let settled = false;
        const finish = (err?: Error) => {
          if (settled) return;
          settled = true;
          clearTimeout(t);
          if (err) reject(err);
          else resolve();
        };
        const t = setTimeout(
          () => finish(new Error("Couldn't connect to the server (no direct path; check firewall/LAN or add a TURN relay).")),
          20000,
        );
        dc.onopen = () => finish();
        dc.onerror = () => finish(new Error("Couldn't open the encrypted channel to the server."));
        peer.onconnectionstatechange = () => {
          if (peer.connectionState === "failed" || peer.connectionState === "closed") {
            finish(new Error("WebRTC connection failed (no direct path; check firewall/LAN or add a TURN relay)."));
          }
        };
        peer.oniceconnectionstatechange = () => {
          if (peer.iceConnectionState === "failed") {
            finish(new Error("ICE connection failed (no direct path; check firewall/LAN or add a TURN relay)."));
          }
        };
        if (dc.readyState === "open") finish();
      });
      await pc.setRemoteDescription(a.sdp);
      await opened;
      dc.onmessage = (m) => this.onFrame(new Uint8Array(m.data as ArrayBuffer));
      const lost = () => this.lost();
      dc.onclose = lost;
      pc.onconnectionstatechange = () => {
        if (peer.connectionState === "failed" || peer.connectionState === "closed") lost();
      };
      this.pc = pc;
      this.dc = dc;
      this.path = await this.connectionPath(pc);
      this.lastError = "";
      this.set("connected");
    } catch (e) {
      if (pc && this.pc !== pc) pc.close();
      const err = e instanceof Error ? e : new Error(String(e));
      this.lastError = err.message;
      this.set("failed");
      throw err;
    }
  }

  private async connectionPath(pc: RTCPeerConnection): Promise<string> {
    try {
      const stats = [...(await pc.getStats()).values()];
      const pair = stats.find((s) => s.type === "candidate-pair" && s.nominated && s.state === "succeeded");
      const local = stats.find((s) => s.id === pair?.localCandidateId);
      return local?.candidateType === "relay" ? "relayed" : "direct";
    } catch {
      return "direct";
    }
  }

  private lost() {
    if (!this.dc) return;
    this.dc = null;
    this.pc?.close();
    this.pc = null;
    this.path = null;
    for (const p of this.pending.values()) {
      p.cleanupAbort?.();
      const err = new TypeError("connection lost");
      p.reject(err);
      p.stream?.error(err);
    }
    this.pending.clear();
    this.set("idle");
  }

  private onFrame(f: Uint8Array) {
    if (f.length < 5) return;
    const type = f[0];
    const id = new DataView(f.buffer, f.byteOffset).getUint32(1);
    const payload = f.subarray(5);
    const p = this.pending.get(id);
    if (!p) return;
    switch (type) {
      case RES_HEAD: {
        const h = JSON.parse(new TextDecoder().decode(payload)) as { status: number; headers: [string, string][] };
        const nullBody = [101, 204, 205, 304].includes(h.status);
        const body = nullBody
          ? null
          : new ReadableStream<Uint8Array>({
              start: (c) => {
                p.stream = c;
              },
              cancel: () => this.cancel(id),
            });
        p.resolve(new Response(body, { status: h.status, headers: h.headers }));
        break;
      }
      case RES_BODY:
        p.stream?.enqueue(payload.slice());
        break;
      case RES_END:
        p.cleanupAbort?.();
        p.stream?.close();
        this.pending.delete(id);
        break;
      case RES_ERROR: {
        p.cleanupAbort?.();
        const err = new TypeError(new TextDecoder().decode(payload));
        p.reject(err);
        p.stream?.error(err);
        this.pending.delete(id);
        break;
      }
    }
  }

  private cancel(id: number) {
    const p = this.pending.get(id);
    if (!p) return;
    p.cleanupAbort?.();
    this.pending.delete(id);
    if (this.dc?.readyState === "open") this.dc.send(frame(CANCEL, id));
  }

  private async send(f: ArrayBuffer) {
    const dc = this.dc;
    if (!dc || dc.readyState !== "open") throw new TypeError("connection lost");
    if (dc.bufferedAmount > HIGH_WATER) {
      await new Promise<void>((r) => dc.addEventListener("bufferedamountlow", () => r(), { once: true }));
    }
    dc.send(f);
  }

  /** Like window.fetch, for `/api/...` paths on the paired server. */
  async fetch(path: string, init: RequestInit = {}): Promise<Response> {
    await this.connect();
    const id = this.nextId++;
    const headers: [string, string][] = [];
    new Headers(init.headers).forEach((v, k) => headers.push([k, v]));
    let body: Uint8Array | null = null;
    if (typeof init.body === "string") body = new TextEncoder().encode(init.body);
    else if (init.body instanceof Blob) body = new Uint8Array(await init.body.arrayBuffer());
    else if (init.body instanceof ArrayBuffer) body = new Uint8Array(init.body);
    else if (init.body instanceof Uint8Array) body = init.body;
    else if (init.body != null) throw new TypeError("unsupported request body");
    const signal = init.signal;
    if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
    let entry!: Pending;
    const res = new Promise<Response>((resolve, reject) => {
      entry = { resolve, reject };
      this.pending.set(id, entry);
    });
    if (signal) {
      const onAbort = () => {
        const p = this.pending.get(id);
        const err = new DOMException("Aborted", "AbortError");
        p?.reject(err);
        p?.stream?.error(err);
        this.cancel(id);
      };
      signal.addEventListener("abort", onAbort, { once: true });
      entry.cleanupAbort = () => signal.removeEventListener("abort", onAbort);
    }
    const head = { method: init.method ?? "GET", path, headers };
    try {
      await this.send(frame(REQ_HEAD, id, new TextEncoder().encode(JSON.stringify(head))));
      if (body) for (let i = 0; i < body.length; i += CHUNK) await this.send(frame(REQ_BODY, id, body.subarray(i, i + CHUNK)));
      await this.send(frame(REQ_END, id));
    } catch (e) {
      entry.cleanupAbort?.();
      this.pending.delete(id);
      // Avoid an unhandled rejection on `res` since we throw directly here.
      res.catch(() => {});
      throw e;
    }
    return res;
  }

  close() {
    this.lost();
    this.signaler.close();
  }
}
