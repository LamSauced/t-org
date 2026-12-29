// System notifications: through the desktop app's native bridge when running
// inside t-org desktop, otherwise the browser's Notification API.

type TauriBridge = { invoke: (cmd: string, args?: unknown) => Promise<unknown> };

function bridge(): TauriBridge | null {
  const t = (window as unknown as { __TAURI_INTERNALS__?: TauriBridge }).__TAURI_INTERNALS__;
  return t && typeof t.invoke === "function" ? t : null;
}

/** Running inside the t-org desktop app. */
export const inDesktopApp = (): boolean => bridge() !== null;

/** Whether notifications can be shown without asking first. */
export function canNotify(): boolean {
  if (inDesktopApp()) return true;
  return "Notification" in window && Notification.permission === "granted";
}

export function notify(title: string, body: string, tag?: string): void {
  const b = bridge();
  if (b) {
    b.invoke("plugin:notification|notify", { options: { title, body } }).catch(() => {});
    return;
  }
  if ("Notification" in window && Notification.permission === "granted") {
    new Notification(title, { body, tag });
  }
}
