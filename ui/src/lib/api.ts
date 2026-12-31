// Typed client for the t-org HTTP API.

import { apiFetch } from "./transport";
import type * as T from "./types";

const TOKEN_KEY = "t-org.token";

export class ApiError extends Error {
  status: number;
  code: string;
  constructor(status: number, code: string, message: string) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

let token: string | null = localStorage.getItem(TOKEN_KEY);
let onUnauthorized: () => void = () => {};

export const auth = {
  get token() {
    return token;
  },
  set(t: string | null) {
    token = t;
    if (t) localStorage.setItem(TOKEN_KEY, t);
    else localStorage.removeItem(TOKEN_KEY);
  },
  /** Called when a request is rejected because the session ended. */
  onUnauthorized(f: () => void) {
    onUnauthorized = f;
  },
};

type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

export async function raw(method: Method, path: string, body?: unknown, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  if (token) headers.set("Authorization", `Bearer ${token}`);
  let payload: BodyInit | undefined;
  if (typeof body === "string") {
    payload = body;
  } else if (body instanceof Blob) {
    // A file upload: sent as is, with its own type.
    if (body.type) headers.set("Content-Type", body.type);
    payload = body;
  } else if (body !== undefined) {
    headers.set("Content-Type", "application/json");
    payload = JSON.stringify(body);
  }
  let resp: Response;
  try {
    resp = await apiFetch(path, { ...init, method, headers, body: payload });
  } catch (e) {
    throw new ApiError(0, "network", e instanceof Error && e.message ? e.message : "Can't reach the server. Check your connection.");
  }
  if (!resp.ok) {
    let code = "error";
    let message = `Request failed (${resp.status})`;
    try {
      const j = await resp.json();
      code = j.error ?? code;
      message = j.message ?? message;
    } catch {
      // not JSON
    }
    if (resp.status === 401 && code === "unauthenticated") onUnauthorized();
    throw new ApiError(resp.status, code, message);
  }
  return resp;
}

async function json<R>(method: Method, path: string, body?: unknown): Promise<R> {
  const resp = await raw(method, path, body);
  if (resp.status === 204) return undefined as R;
  const text = await resp.text();
  return (text ? JSON.parse(text) : undefined) as R;
}

const q = (params: Record<string, string | number | boolean | undefined | null>) => {
  const s = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== null && v !== "") s.set(k, String(v));
  const str = s.toString();
  return str ? `?${str}` : "";
};

/** Save a response as a file (downloads are authenticated, so not a plain link). */
async function download(path: string, name: string) {
  const blob = await (await raw("GET", path)).blob();
  const url = URL.createObjectURL(blob);
  const a = Object.assign(document.createElement("a"), { href: url, download: name.split("/").pop() ?? "file" });
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

export const api = {
  health: () => json<T.Health>("GET", "/api/health"),

  // auth & profile
  login: (username: string, password: string, device_name: string) =>
    json<T.LoginResponse>("POST", "/api/auth/login", { username, password, device_name }),
  register: (body: { invite: string; username: string; display_name?: string; password: string; device_name: string }) =>
    json<T.LoginResponse>("POST", "/api/auth/register", body),
  logout: () => json<void>("POST", "/api/auth/logout"),
  me: () => json<T.User>("GET", "/api/me"),
  updateMe: (display_name: string) => json<T.User>("PATCH", "/api/me", { display_name }),
  changePassword: (current_password: string, new_password: string) =>
    json<void>("POST", "/api/me/password", { current_password, new_password }),
  sessions: () => json<T.SessionInfo[]>("GET", "/api/auth/sessions"),
  revokeSession: (id: string) => json<void>("DELETE", `/api/auth/sessions/${id}`),

  // chat
  chatSettings: () => json<T.ChatSettings>("GET", "/api/me/chat-settings"),
  setChatSettings: (s: T.ChatSettings) => json<T.ChatSettings>("PUT", "/api/me/chat-settings", s),
  providers: () => json<T.ProviderProfile[]>("GET", "/api/providers"),
  createProvider: (b: { name: string; base_url: string; api_key?: string; default_model?: string; vision?: boolean; shared?: boolean }) =>
    json<T.ProviderProfile>("POST", "/api/providers", b),
  updateProvider: (id: string, b: { name?: string; base_url?: string; api_key?: string; default_model?: string; vision?: boolean }) =>
    json<T.ProviderProfile>("PATCH", `/api/providers/${id}`, b),
  deleteProvider: (id: string) => json<void>("DELETE", `/api/providers/${id}`),
  models: (id: string) => json<T.ModelInfo[]>("GET", `/api/providers/${id}/models`),
  conversations: () => json<T.Conversation[]>("GET", "/api/conversations"),
  createConversation: (b?: { title?: string; provider_id?: string; model?: string }) =>
    json<T.Conversation>("POST", "/api/conversations", b),
  conversation: (id: string) => json<T.ConversationDetail>("GET", `/api/conversations/${id}`),
  updateConversation: (id: string, b: { title?: string; provider_id?: string | null; model?: string | null }) =>
    json<T.Conversation>("PATCH", `/api/conversations/${id}`, b),
  renameConversation: (id: string, title: string) => json<T.Conversation>("PATCH", `/api/conversations/${id}`, { title }),
  deleteConversation: (id: string) => json<void>("DELETE", `/api/conversations/${id}`),
  /** Returns the streaming response; read it with `readSse`. */
  sendMessage: (id: string, text: string, signal?: AbortSignal) =>
    raw("POST", `/api/conversations/${id}/messages`, { text }, { signal, headers: { Accept: "text/event-stream" } }),
  cancel: (id: string) => json<void>("POST", `/api/conversations/${id}/cancel`),

  // calendar
  calendars: () => json<T.Calendar[]>("GET", "/api/calendars"),
  createCalendar: (name: string, color?: string) => json<T.Calendar>("POST", "/api/calendars", { name, color }),
  updateCalendar: (id: string, b: { name?: string; color?: string }) => json<T.Calendar>("PATCH", `/api/calendars/${id}`, b),
  deleteCalendar: (id: string) => json<void>("DELETE", `/api/calendars/${id}`),
  importIcs: (id: string, text: string) =>
    json<{ created: number; updated: number; skipped: string[] }>("POST", `/api/calendars/${id}/ics`, text),
  exportIcsUrl: (id: string) => `/api/calendars/${id}/ics`,
  events: (from: string, to: string, calendar_id?: string) =>
    json<T.Occurrence[]>("GET", `/api/events${q({ from, to, calendar_id })}`),
  item: (id: string) => json<T.Item>("GET", `/api/events/${id}`),
  createEvent: (b: EventInput) => json<T.Item>("POST", "/api/events", b),
  updateEvent: (id: string, b: EventInput, occurrence?: string) =>
    json<T.Item>("PATCH", `/api/events/${id}${q({ occurrence })}`, b),
  deleteEvent: (id: string, occurrence?: string) => json<void>("DELETE", `/api/events/${id}${q({ occurrence })}`),

  // tasks
  tasks: (include_completed: boolean) => json<T.Item[]>("GET", `/api/tasks${q({ include_completed })}`),
  createTask: (b: TaskInput) => json<T.Item>("POST", "/api/tasks", b),
  updateTask: (id: string, b: TaskInput) => json<T.Item>("PATCH", `/api/tasks/${id}`, b),
  deleteTask: (id: string) => json<void>("DELETE", `/api/tasks/${id}`),

  // notes
  notes: (query?: string) => json<T.Note[]>("GET", `/api/notes${q({ q: query })}`),
  createNote: (b: { title?: string; body?: string; pinned?: boolean }) => json<T.Note>("POST", "/api/notes", b),
  updateNote: (id: string, b: { title?: string; body?: string; pinned?: boolean }) => json<T.Note>("PATCH", `/api/notes/${id}`, b),
  deleteNote: (id: string) => json<void>("DELETE", `/api/notes/${id}`),

  // sync
  syncAccounts: () => json<T.SyncAccount[]>("GET", "/api/sync/accounts"),
  addCaldav: (b: { name?: string; base_url: string; username: string; password: string }) =>
    json<{ account: T.SyncAccount; calendars: T.DiscoveredCalendar[] }>("POST", "/api/sync/accounts", b),
  updateSyncAccount: (id: string, b: { name?: string; username?: string; password?: string }) =>
    json<T.SyncAccount>("PATCH", `/api/sync/accounts/${id}`, b),
  deleteSyncAccount: (id: string) => json<void>("DELETE", `/api/sync/accounts/${id}`),
  remoteCalendars: (id: string) => json<T.DiscoveredCalendar[]>("GET", `/api/sync/accounts/${id}/calendars`),
  link: (id: string, b: { remote_url: string; mode: "two_way" | "pull_only"; calendar_id?: string }) =>
    json<T.SyncLink>("POST", `/api/sync/accounts/${id}/links`, b),
  unlink: (linkId: string) => json<void>("DELETE", `/api/sync/links/${linkId}`),
  syncNow: (id: string) => json<T.LinkReport[]>("POST", `/api/sync/accounts/${id}/sync`),
  conflicts: () => json<T.SyncConflict[]>("GET", "/api/sync/conflicts"),
  restoreConflict: (id: string) => json<void>("POST", `/api/sync/conflicts/${id}/restore`),
  dismissConflict: (id: string) => json<void>("DELETE", `/api/sync/conflicts/${id}`),
  oauthStart: (provider: "google" | "microsoft") => json<T.OAuthStart>("POST", `/api/sync/oauth/${provider}/start`),

  // tools
  tools: () => json<T.ToolInfo[]>("GET", "/api/tools"),
  setToolPref: (name: string, p: T.ToolPref) => json<T.ToolInfo>("PUT", `/api/tools/${encodeURIComponent(name)}/prefs`, p),
  decideToolCall: (conversationId: string, callId: string, approve: boolean, remember = false) =>
    json<void>("POST", `/api/conversations/${conversationId}/approvals/${encodeURIComponent(callId)}`, { approve, remember }),
  mcpServers: () => json<T.McpServer[]>("GET", "/api/mcp/servers"),
  createMcpServer: (b: T.McpServerInput) => json<T.McpServer>("POST", "/api/mcp/servers", b),
  updateMcpServer: (id: string, b: T.McpServerInput) => json<T.McpServer>("PUT", `/api/mcp/servers/${id}`, b),
  deleteMcpServer: (id: string) => json<void>("DELETE", `/api/mcp/servers/${id}`),
  refreshMcpServer: (id: string) => json<T.McpServer>("POST", `/api/mcp/servers/${id}/refresh`),
  customTools: () => json<T.CustomTool[]>("GET", "/api/custom-tools"),
  createCustomTool: (b: T.CustomToolInput) => json<T.CustomTool>("POST", "/api/custom-tools", b),
  updateCustomTool: (id: string, b: T.CustomToolInput) => json<T.CustomTool>("PUT", `/api/custom-tools/${id}`, b),
  deleteCustomTool: (id: string) => json<void>("DELETE", `/api/custom-tools/${id}`),
  testCustomTool: (id: string, args: unknown) =>
    json<{ ok: boolean; output: string }>("POST", `/api/custom-tools/${id}/test`, { arguments: args }),

  emailAccount: () => json<T.EmailAccount | null>("GET", "/api/email/account"),
  setEmailAccount: (b: T.EmailAccountInput) => json<T.EmailAccount>("PUT", "/api/email/account", b),
  deleteEmailAccount: () => json<void>("DELETE", "/api/email/account"),
  testEmail: () => json<void>("POST", "/api/email/account/test"),
  emailBatches: () => json<T.EmailBatch[]>("GET", "/api/email/batches"),
  discardEmailBatch: (id: string) => json<void>("DELETE", `/api/email/batches/${id}`),
  uploadFile: (f: File) => json<T.StoredFile>("POST", `/api/files?name=${encodeURIComponent(f.name)}`, f),
  files: () => json<T.StoredFile[]>("GET", "/api/files"),
  deleteFile: (id: string) => json<void>("DELETE", `/api/files/${id}`),
  /** Save a file to the device (the download needs the auth header, so via a blob). */
  downloadFile: (id: string, name: string) => download(`/api/files/${id}`, name),
  fileBlob: async (id: string) => (await raw("GET", `/api/files/${id}`)).blob(),
  workspace: () => json<T.WorkspaceInfo>("GET", "/api/workspace"),
  setWorkspace: (b: { enabled: boolean; path?: string }) => json<T.WorkspaceInfo>("PUT", "/api/workspace", b),
  workspaceEntries: (path: string) => json<T.WorkspaceEntry[]>("GET", `/api/workspace/entries?path=${encodeURIComponent(path)}`),
  workspaceUpload: (path: string, f: File) => json<{ path: string }>("POST", `/api/workspace/file?path=${encodeURIComponent(path)}`, f),
  workspaceDelete: (path: string) => json<void>("DELETE", `/api/workspace/file?path=${encodeURIComponent(path)}`),
  workspaceDownload: (path: string) => download(`/api/workspace/file?path=${encodeURIComponent(path)}`, path),
  workspaceVersions: (path = "") => json<T.WorkspaceVersion[]>("GET", `/api/workspace/versions?path=${encodeURIComponent(path)}`),
  workspaceVersionPreview: (id: string) => json<{ summary: string }>("GET", `/api/workspace/versions/${id}/preview`),
  workspaceRestore: (id: string) => json<{ path: string }>("POST", `/api/workspace/versions/${id}/restore`),
  workspaceVersionDownload: (v: T.WorkspaceVersion) => download(`/api/workspace/versions/${v.id}`, v.path),
  pushKey: () => json<{ public_key: string }>("GET", "/api/push/key"),
  pushSubscriptions: () => json<T.PushSubscriptionInfo[]>("GET", "/api/push/subscriptions"),
  addPushSubscription: (sub: PushSubscriptionJSON) => json<T.PushSubscriptionInfo>("POST", "/api/push/subscriptions", sub),
  deletePushSubscription: (id: string) => json<void>("DELETE", `/api/push/subscriptions/${id}`),
  testPush: () => json<{ sent: number; failed: number; removed: number }>("POST", "/api/push/test"),
  memorySearch: (q: string, limit = 10) => json<T.MemoryHit[]>("GET", `/api/memory/search?q=${encodeURIComponent(q)}&limit=${limit}`),

  // admin
  embeddingSettings: () => json<T.EmbeddingSettings>("GET", "/api/admin/embedding"),
  setEmbeddingSettings: (b: {
    mode?: T.EmbeddingMode;
    base_url?: string;
    model?: string;
    api_key?: string;
    query_prefix?: string;
    recall_threshold?: number;
  }) =>
    json<T.EmbeddingSettings>("PUT", "/api/admin/embedding", b),
  testEmbedding: () => json<{ dims: number; ms: number }>("POST", "/api/admin/embedding/test"),
  memoryStatus: () => json<T.MemoryStatus>("GET", "/api/admin/memory"),
  rebuildMemory: () => json<void>("POST", "/api/admin/memory/rebuild"),
  networkSettings: () => json<T.NetworkSettings>("GET", "/api/admin/network"),
  setNetworkSettings: (b: Omit<T.NetworkSettings, "commands_allowed">) => json<T.NetworkSettings>("PUT", "/api/admin/network", b),
  users: () => json<T.User[]>("GET", "/api/admin/users"),
  createUser: (b: { username: string; display_name?: string; password: string; role: T.Role }) =>
    json<T.User>("POST", "/api/admin/users", b),
  updateUser: (id: string, b: { display_name?: string; role?: T.Role; disabled?: boolean; password?: string }) =>
    json<T.User>("PATCH", `/api/admin/users/${id}`, b),
  deleteUser: (id: string) => json<void>("DELETE", `/api/admin/users/${id}`),
  invites: () => json<T.Invite[]>("GET", "/api/admin/invites"),
  createInvite: (b: { role?: T.Role; note?: string; valid_hours?: number }) =>
    json<{ code: string; invite: T.Invite }>("POST", "/api/admin/invites", b),
  deleteInvite: (id: string) => json<void>("DELETE", `/api/admin/invites/${id}`),
  remoteSettings: () => json<T.RemoteSettings>("GET", "/api/admin/remote"),
  setRemoteSettings: (b: Partial<Omit<T.RemoteSettings, "server_key" | "has_turn_credential">> & { turn_credential?: string }) =>
    json<T.RemoteSettings>("PUT", "/api/admin/remote", b),
  remoteStatus: () => json<{ enabled: boolean }>("GET", "/api/remote"),
  createPairing: () => json<T.PairingInvite>("POST", "/api/remote/pairings"),
  pendingPairings: () => json<T.PendingPairing[]>("GET", "/api/remote/pairings/pending"),
  decidePairing: (id: string, allow: boolean) => json<void>("POST", `/api/remote/pairings/${id}/decide`, { allow }),
  remoteDevices: () => json<T.RemoteDevice[]>("GET", "/api/remote/devices"),
  renameRemoteDevice: (id: string, name: string) => json<void>("PATCH", `/api/remote/devices/${id}`, { name }),
  revokeRemoteDevice: (id: string) => json<void>("DELETE", `/api/remote/devices/${id}`),
  telegramSettings: () => json<T.TelegramSettings>("GET", "/api/admin/telegram"),
  setTelegramSettings: (b: { enabled?: boolean; bot_token?: string }) =>
    json<T.TelegramSettings>("PUT", "/api/admin/telegram", b),
  telegramStatus: () => json<T.TelegramUserStatus>("GET", "/api/telegram"),
  createTelegramLink: () => json<T.TelegramLinkCode>("POST", "/api/telegram/link"),
  updateTelegramLink: (b: { notify_reminders?: boolean }) =>
    json<T.TelegramLinkInfo>("PATCH", "/api/telegram", b),
  unlinkTelegram: () => json<void>("DELETE", "/api/telegram"),
  serverSettings: () => json<{ public_url: string | null }>("GET", "/api/admin/server"),
  setServerSettings: (public_url: string) => json<{ public_url: string | null }>("PUT", "/api/admin/server", { public_url }),
  googleSettings: () => json<T.GoogleOAuthSettings>("GET", "/api/admin/oauth/google"),
  setGoogleSettings: (b: { client_id?: string; client_secret?: string }) =>
    json<T.GoogleOAuthSettings>("PUT", "/api/admin/oauth/google", b),
  microsoftSettings: () => json<T.MicrosoftOAuthSettings>("GET", "/api/admin/oauth/microsoft"),
  setMicrosoftSettings: (b: { client_id?: string; client_secret?: string; tenant?: string }) =>
    json<T.MicrosoftOAuthSettings>("PUT", "/api/admin/oauth/microsoft", b),
};

export interface EventInput {
  calendar_id?: string;
  summary?: string;
  description?: string;
  location?: string;
  start?: string;
  end?: string;
  duration_minutes?: number;
  rrule?: string;
  reminders?: T.Alarm[];
  status?: string;
}

export interface TaskInput {
  calendar_id?: string;
  summary?: string;
  description?: string;
  due?: string;
  priority?: number;
  reminders?: T.Alarm[];
  completed?: boolean;
}

/** Short label for this browser, used as the session's device name. */
export function deviceName(): string {
  const ua = navigator.userAgent;
  const browser = /Firefox\//.test(ua) ? "Firefox" : /Edg\//.test(ua) ? "Edge" : /Chrome\//.test(ua) ? "Chrome" : /Safari\//.test(ua) ? "Safari" : "Browser";
  const os = /iPhone|iPad/.test(ua) ? "iOS" : /Android/.test(ua) ? "Android" : /Mac OS X/.test(ua) ? "macOS" : /Windows/.test(ua) ? "Windows" : /Linux/.test(ua) ? "Linux" : "";
  return os ? `${browser} on ${os}` : browser;
}
