// System notifications: through the desktop app's native bridge when running
// inside t-org desktop, otherwise the browser's Notification API.

type TauriBridge = { invoke: (cmd: string, args?: unknown) => Promise<unknown> };

function bridge(): TauriBridge | null {
  const t = (window as unknown as { __TAURI_INTERNALS__?: TauriBridge }).__TAURI_INTERNALS__;
  return t && typeof t.invoke === "function" ? t : null;
}

/** Running inside the t-org desktop or Android app. */
export const inDesktopApp = (): boolean => bridge() !== null;

/** Navigate back to the bundled app launcher (switch or unpair server). */
export async function switchServer(): Promise<void> {
  await bridge()?.invoke("switch_server").catch(() => {});
}

/** Whether notifications can be shown without asking first. */
export function canNotify(): boolean {
  if (inDesktopApp()) return true;
  return "Notification" in window && Notification.permission === "granted";
}

let appPermission: Promise<boolean> | null = null;

/** In the app: ask once for notification permission (Android 13+ requires it). */
function appCanNotify(b: TauriBridge): Promise<boolean> {
  appPermission ??= (async () => {
    try {
      if (await b.invoke("plugin:notification|is_permission_granted")) return true;
      return (await b.invoke("plugin:notification|request_permission")) === "granted";
    } catch {
      return false;
    }
  })();
  return appPermission;
}

export function notify(title: string, body: string, tag?: string): void {
  const b = bridge();
  if (b) {
    appCanNotify(b).then((ok) => {
      if (ok) b.invoke("plugin:notification|notify", { options: { title, body } }).catch(() => {});
    });
    return;
  }
  if ("Notification" in window && Notification.permission === "granted") {
    new Notification(title, { body, tag });
  }
}
