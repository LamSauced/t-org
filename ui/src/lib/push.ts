// Web Push on this device: works while t-org is closed (needs a service worker,
// HTTPS or localhost, and on iPhone/iPad the Home Screen app).

import { api } from "./api";
import { inDesktopApp } from "./notify";

export type PushSupport = { ok: true } | { ok: false; reason: string };

const isIos = () => /iP(hone|ad|od)/.test(navigator.userAgent) || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
const standalone = () =>
  window.matchMedia?.("(display-mode: standalone)").matches || (navigator as unknown as { standalone?: boolean }).standalone === true;

export function pushSupport(): PushSupport {
  if (inDesktopApp()) return { ok: false, reason: "The desktop app shows notifications itself while it runs (also from the tray)." };
  if (!window.isSecureContext) {
    return { ok: false, reason: "Push needs a secure connection: open t-org over https:// (or on this computer via localhost)." };
  }
  if (isIos() && !standalone()) return { ok: false, reason: "On iPhone and iPad, add t-org to your Home Screen first (Share → Add to Home Screen), then turn this on there." };
  if (!("serviceWorker" in navigator) || !("PushManager" in window)) return { ok: false, reason: "This browser doesn't support push notifications." };
  return { ok: true };
}

function keyBytes(b64url: string): Uint8Array<ArrayBuffer> {
  const pad = "=".repeat((4 - (b64url.length % 4)) % 4);
  const raw = atob((b64url + pad).replace(/-/g, "+").replace(/_/g, "/"));
  const out = new Uint8Array(new ArrayBuffer(raw.length));
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i);
  return out;
}

async function registration(): Promise<ServiceWorkerRegistration> {
  return (await navigator.serviceWorker.getRegistration()) ?? navigator.serviceWorker.register("/sw.js");
}

/** This device's current subscription, if any. */
export async function currentSubscription(): Promise<PushSubscription | null> {
  if (!pushSupport().ok) return null;
  return (await registration()).pushManager.getSubscription();
}

export async function enablePush(): Promise<void> {
  if (Notification.permission !== "granted" && (await Notification.requestPermission()) !== "granted") {
    throw new Error("Notifications are blocked for t-org in this browser's settings.");
  }
  const reg = await registration();
  await navigator.serviceWorker.ready;
  const { public_key } = await api.pushKey();
  let sub = await reg.pushManager.getSubscription();
  // A subscription made for another server key can't receive our pushes.
  if (sub && sub.options.applicationServerKey) {
    const have = new Uint8Array(sub.options.applicationServerKey);
    const want = keyBytes(public_key);
    if (have.length !== want.length || have.some((b, i) => b !== want[i])) {
      await sub.unsubscribe();
      sub = null;
    }
  }
  sub ??= await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: keyBytes(public_key) });
  await api.addPushSubscription(sub.toJSON());
}

export async function disablePush(subscriptionId?: string): Promise<void> {
  const sub = await currentSubscription();
  if (subscriptionId) await api.deletePushSubscription(subscriptionId);
  await sub?.unsubscribe();
}
