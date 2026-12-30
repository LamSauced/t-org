// Pairing a device with a t-org server for remote access (the device side).
// Must match crates/core/src/remote.rs: the payload format and pair_digest().
import { schnorr } from "@noble/curves/secp256k1.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex, hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";

/** What a pairing QR code / link carries. */
export interface PairingPayload {
  v: 1;
  /** Server public key (hex). */
  s: string;
  /** One-time code. */
  c: string;
  /** Relays to find the server through. */
  r: string[];
  /** Server name. */
  n: string;
}

export interface DeviceKey {
  secret: string;
  public: string;
}

/** Read the payload from a pairing link (`…#pair=<base64url JSON>`) or a bare payload. */
export function parsePairing(linkOrPayload: string): PairingPayload {
  const m = /[#&]pair=([A-Za-z0-9_-]+)/.exec(linkOrPayload);
  const b64 = (m?.[1] ?? linkOrPayload.trim()).replace(/-/g, "+").replace(/_/g, "/");
  const json = new TextDecoder().decode(Uint8Array.from(atob(b64 + "=".repeat((4 - (b64.length % 4)) % 4)), (c) => c.charCodeAt(0)));
  const p = JSON.parse(json) as PairingPayload;
  if (p.v !== 1 || !/^[0-9a-f]{64}$/.test(p.s) || !p.c || !Array.isArray(p.r)) throw new Error("This isn't a valid t-org pairing code.");
  return p;
}

export function newDeviceKey(): DeviceKey {
  const secret = schnorr.utils.randomSecretKey();
  return { secret: bytesToHex(secret), public: bytesToHex(schnorr.getPublicKey(secret)) };
}

/** SHA-256 of what a device signs to pair (same as the server's `pair_digest`). */
export function pairDigest(serverKey: string, code: string, deviceKey: string, deviceName: string): Uint8Array {
  return sha256(utf8ToBytes(`t-org/pair/v1\n${serverKey}\n${code}\n${deviceKey}\n${deviceName}`));
}

/** The body for `POST /api/remote/pair`. */
export function pairRequest(p: PairingPayload, device: DeviceKey, deviceName: string) {
  const sig = schnorr.sign(pairDigest(p.s, p.c, device.public, deviceName), hexToBytes(device.secret));
  return { code: p.c, device_key: device.public, device_name: deviceName, signature: bytesToHex(sig) };
}
