// App-wide reactive state: session, router, toasts, live server events.

import { notify } from "./notify";
import { api, auth, ApiError } from "./api";
import { readSse } from "./sse";
import { apiFetch } from "./transport";
import { browserTz } from "./time";
import type { ChatSettings, ServerEvent, User } from "./types";

// ------------------------------------------------------------------ session

export const session = $state({
  user: null as User | null,
  settings: null as ChatSettings | null,
  /** Google/Microsoft sync is turned on by the operator (work in progress). */
  oauthSync: false,
  ready: false,
  /** The server's API version (from /api/health), when known. */
  serverApi: null as number | null,
  /** Signed in, but the server can't be reached right now (remote devices). */
  unreachable: false,
});

/** The zone everything is displayed in. */
export const tz = (): string => session.settings?.timezone || browserTz();

export async function loadSession(): Promise<void> {
  if (!auth.token) {
    session.ready = true;
    return;
  }
  try {
    const [user, settings, health] = await Promise.all([api.me(), api.chatSettings(), api.health().catch(() => null)]);
    session.oauthSync = health?.oauth_sync ?? false;
    session.serverApi = health ? (health.api ?? 0) : null;
    session.unreachable = false;
    session.user = user;
    session.settings = settings;
    // First visit from this account: adopt the browser's time zone.
    if (!settings.timezone) {
      session.settings = await api.setChatSettings({ ...settings, timezone: browserTz() }).catch(() => settings);
    }
    startEvents();
  } catch (e) {
    if (e instanceof ApiError && e.status === 401) auth.set(null);
    // Can't reach the server: keep the sign-in and offer to retry.
    else if (e instanceof ApiError && (e.status === 0 || e.code === "unreachable")) session.unreachable = true;
  } finally {
    session.ready = true;
  }
}

export async function signedIn(token: string, user: User): Promise<void> {
  auth.set(token);
  session.user = user;
  session.ready = false;
  await loadSession();
}

export function clearSession(): void {
  stopEvents();
  auth.set(null);
  session.user = null;
  session.settings = null;
  session.unreachable = false;
  session.ready = true;
}

export async function signOut(): Promise<void> {
  stopEvents();
  try {
    await api.logout();
  } catch {
    // session may already be gone
  }
  clearSession();
  navigate("/");
}

auth.onUnauthorized(() => {
  stopEvents();
  auth.set(null);
  session.user = null;
});

// ------------------------------------------------------------------- router

export type Route = { path: string; params: URLSearchParams };

function current(): Route {
  const h = location.hash.replace(/^#/, "") || "/";
  const [path, query] = h.split("?");
  return { path: path || "/", params: new URLSearchParams(query ?? "") };
}

export const router = $state({ route: current() });

window.addEventListener("hashchange", () => {
  router.route = current();
});

export function navigate(path: string): void {
  location.hash = path;
}

// ------------------------------------------------------------------- toasts

export interface Toast {
  id: number;
  text: string;
  kind: "info" | "error" | "reminder";
}

export const toasts = $state({ list: [] as Toast[] });
let toastId = 0;

export function toast(text: string, kind: Toast["kind"] = "info", ms = 4000): void {
  const id = ++toastId;
  toasts.list.push({ id, text, kind });
  if (ms > 0) setTimeout(() => dismissToast(id), ms);
}

export function dismissToast(id: number): void {
  toasts.list = toasts.list.filter((t) => t.id !== id);
}

/** Show an error from any failed action. */
export function fail(e: unknown): void {
  toast(e instanceof Error ? e.message : String(e), "error", 6000);
}

// -------------------------------------------------------------- live events

/** Bumped when the server says data changed, so views can reload. */
export const changes = $state({ calendar: 0, tasks: 0, notes: 0, devices: 0, workspace: 0 });

let eventsAbort: AbortController | null = null;

function startEvents(): void {
  if (eventsAbort) return;
  const ctrl = new AbortController();
  eventsAbort = ctrl;
  let backoff = 1000;
  (async () => {
    while (!ctrl.signal.aborted) {
      try {
        const resp = await apiFetch("/api/stream", { headers: { Authorization: `Bearer ${auth.token}` }, signal: ctrl.signal });
        if (resp.status === 401) return;
        if (!resp.ok) throw new Error(String(resp.status));
        backoff = 1000;
        await readSse<ServerEvent>(resp, onServerEvent, ctrl.signal);
      } catch {
        if (ctrl.signal.aborted) return;
      }
      await new Promise((r) => setTimeout(r, backoff));
      backoff = Math.min(backoff * 2, 30000);
    }
  })();
}

function stopEvents(): void {
  eventsAbort?.abort();
  eventsAbort = null;
}

function onServerEvent(ev: ServerEvent): void {
  switch (ev.type) {
    case "changed":
      changes[ev.what]++;
      break;
    case "resync":
      changes.calendar++;
      changes.tasks++;
      changes.notes++;
      break;
    case "pairing_request":
      changes.devices++;
      toast(`${ev.device_name} wants to connect. Allow it in Settings → Devices.`, "info", 0);
      notify("Allow a new device?", `${ev.device_name} wants to connect to your t-org`, `pairing:${ev.request_id}`);
      break;
    case "reminder": {
      const when = new Intl.DateTimeFormat(undefined, { timeZone: tz(), hour: "numeric", minute: "2-digit" }).format(new Date(ev.at));
      const text = `${ev.summary} — ${ev.kind === "task" ? "due" : "starts"} ${when}${ev.location ? ` · ${ev.location}` : ""}`;
      toast(text, "reminder", 0);
      notify(ev.summary, text, `${ev.item_id}:${ev.occurrence}`);
      break;
    }
  }
}
