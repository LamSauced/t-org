// Mirrors of the server's JSON types (crates/core). Timestamps are RFC 3339
// strings; calendar values ("When") use the server's canonical strings:
// "2026-01-05" (all-day), "2026-01-05T09:00:00[Europe/Berlin]" (zoned),
// "2026-01-05T09:00:00" (floating).

export type Role = "admin" | "user";

export interface User {
  id: string;
  username: string;
  display_name: string;
  role: Role;
  disabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface LoginResponse {
  token: string;
  session_id: string;
  expires_at: string;
  user: User;
}

export interface SessionInfo {
  id: string;
  device_name: string;
  created_at: string;
  last_used_at: string;
  expires_at: string;
  current: boolean;
}

export interface Health {
  status: string;
  version: string;
  /** API compatibility version (missing on servers before it existed). */
  api?: number;
  setup_required: boolean;
  /** Google/Microsoft calendar sign-in enabled (work in progress). */
  oauth_sync: boolean;
}

export interface ToolCall {
  id: string;
  name: string;
  arguments: string;
}

export type MsgRole = "user" | "assistant" | "tool" | "system";

export interface ChatMessage {
  id: string;
  role: MsgRole;
  content: string;
  reasoning?: string;
  tool_calls?: ToolCall[];
  tool_call_id?: string;
  tool_name?: string;
  meta?: Record<string, unknown>;
  created_at: string;
}

export interface Conversation {
  id: string;
  title: string;
  provider_id: string | null;
  model: string | null;
  created_at: string;
  updated_at: string;
}

export interface ConversationDetail extends Conversation {
  messages: ChatMessage[];
  active: boolean;
  pending_approvals: ApprovalRequest[];
}

export type ToolSource =
  | { kind: "builtin" }
  | { kind: "mcp"; server_id: string; server: string }
  | { kind: "custom"; id: string; tool_kind: "http" | "shell" };

/** A tool call paused until the user approves it. */
export interface ApprovalRequest {
  call_id: string;
  name: string;
  title: string;
  arguments: string;
  /** What the call would do, in plain language. */
  summary: string | null;
  source: ToolSource | null;
  expires_at: string;
}

export interface ToolInfo {
  name: string;
  title: string;
  description: string;
  source: ToolSource;
  enabled: boolean;
  confirm: boolean;
  default_confirm: boolean;
  confirm_locked: boolean;
}

/** `null` = the tool's default. */
export interface ToolPref {
  enabled: boolean | null;
  confirm: boolean | null;
}

export interface McpStatus {
  state: "connected" | "error" | "not_connected" | "disabled";
  error: string | null;
  tools: string[];
}

export interface McpServer {
  id: string;
  name: string;
  transport: "http" | "stdio";
  url: string | null;
  command: string | null;
  args: string[];
  secret_keys: string[];
  enabled: boolean;
  shared: boolean;
  can_edit: boolean;
  status: McpStatus;
}

export interface McpServerInput {
  name: string;
  transport: "http" | "stdio";
  url?: string;
  command?: string;
  args?: string[];
  /** Headers (http) or environment variables (stdio); omit to keep stored ones. */
  secrets?: Record<string, string>;
  enabled: boolean;
  shared: boolean;
}

export interface ToolParam {
  name: string;
  type: "string" | "number" | "integer" | "boolean";
  description: string;
  required: boolean;
}

export interface HttpSpec {
  method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  url: string;
  params: ToolParam[];
  headers: Record<string, string>;
}

export interface ShellSpec {
  argv: string[];
  params: ToolParam[];
  timeout_secs: number;
}

export interface CustomTool {
  id: string;
  name: string;
  description: string;
  kind: "http" | "shell";
  spec: HttpSpec | ShellSpec | null;
  secret_keys: string[];
  enabled: boolean;
  shared: boolean;
  can_edit: boolean;
}

export interface CustomToolInput {
  name: string;
  description: string;
  kind: "http" | "shell";
  http?: HttpSpec;
  shell?: ShellSpec;
  secret_headers?: Record<string, string>;
  enabled: boolean;
  shared: boolean;
}

export interface NetworkSettings {
  allow_user_private_urls: boolean;
  allow_user_network_tools: boolean;
  commands_allowed: boolean;
}

export interface Usage {
  prompt_tokens: number;
  completion_tokens: number;
  reasoning_tokens?: number;
}

export type AgentEvent =
  | { type: "message"; message: ChatMessage }
  | { type: "reasoning"; text: string }
  | { type: "text"; text: string }
  | { type: "tool_call_started"; id: string; name: string }
  | ({ type: "approval_required" } & ApprovalRequest)
  | { type: "approval_resolved"; call_id: string; outcome: "approved" | "denied" | "timed_out" | "cancelled" }
  | { type: "done"; usage: Usage; cancelled: boolean }
  | { type: "error"; message: string };

export interface ProviderProfile {
  id: string;
  name: string;
  kind: "openai_compat";
  base_url: string;
  default_model: string | null;
  has_api_key: boolean;
  vision: boolean;
  scope: "shared" | "personal";
  can_edit: boolean;
  created_at: string;
  updated_at: string;
}

export interface ModelInfo {
  id: string;
  context_length?: number;
  vision?: boolean | null;
}

export interface ChatSettings {
  provider_id: string | null;
  model: string | null;
  reasoning_effort: string | null;
  system_prompt: string | null;
  timezone: string | null;
  /** Bring relevant notes, calendar items and past chats into replies automatically. */
  recall: boolean;
}

export interface EmailAccount {
  from_address: string;
  from_name: string | null;
  smtp_host: string;
  smtp_port: number;
  security: "tls" | "starttls" | "none";
  username: string;
  has_password: boolean;
  updated_at: string;
}

export interface EmailAccountInput {
  from_address: string;
  from_name?: string;
  smtp_host: string;
  smtp_port?: number;
  security: "tls" | "starttls" | "none";
  username?: string;
  password?: string;
}

export interface WorkspaceInfo {
  enabled: boolean;
  kind: "managed" | "folder";
  path: string;
  custom_allowed: boolean;
}

export interface WorkspaceVersion {
  id: string;
  path: string;
  reason: "edit" | "delete" | "restore";
  size: number;
  created_at: string;
  exists_now: boolean;
}

export interface WorkspaceEntry {
  path: string;
  name: string;
  is_dir: boolean;
  size: number;
  modified: string | null;
}

export interface StoredFile {
  id: string;
  filename: string;
  content_type: string;
  size: number;
  created_at: string;
}

export interface EmailDraft {
  to: string[];
  cc?: string[];
  subject: string;
  body: string;
  format?: "markdown" | "plain";
  attachments?: { filename: string; content_type: string; size: number }[];
}

export interface EmailBatch {
  id: string;
  status: "draft" | "sending" | "sent" | "partial" | "failed" | "discarded";
  messages: EmailDraft[];
  results: { ok: boolean; error?: string }[] | null;
  created_at: string;
  sent_at: string | null;
}

export interface PushSubscriptionInfo {
  id: string;
  label: string;
  service: string;
  this_device: boolean;
  created_at: string;
  last_ok_at: string | null;
}

export interface ModelDownload {
  state: "missing" | "downloading" | "ready" | "error";
  bytes: number;
  total: number;
  error: string | null;
}

export type EmbeddingMode = "builtin" | "server" | "off";

export interface EmbeddingSettings {
  mode: EmbeddingMode;
  builtin_available: boolean;
  builtin_name: string;
  builtin_download: ModelDownload;
  builtin_loaded: boolean;
  gguf_path: string | null;
  base_url: string | null;
  model: string | null;
  has_api_key: boolean;
  query_prefix: string;
  recall_threshold: number;
}

export interface MemoryStatus {
  configured: boolean;
  mode: EmbeddingMode;
  builtin_download: ModelDownload | null;
  chunks: number;
  embedded: number;
  pending: number;
  last_error: string | null;
  dims: number | null;
}

export interface MemoryHit {
  kind: "note" | "item" | "message" | "file";
  source_id: string;
  conversation_id: string | null;
  title: string;
  text: string;
  time: string;
  similarity: number | null;
}

export interface RecallRef {
  kind: "note" | "item" | "message" | "file";
  id: string;
  title: string;
  similarity: number;
}

export interface Calendar {
  id: string;
  name: string;
  color: string | null;
  is_default: boolean;
  read_only: boolean;
  created_at: string;
  updated_at: string;
}

export interface Alarm {
  minutes_before?: number;
  at?: string;
  relative_to_end?: boolean;
  description?: string;
}

export interface Item {
  id: string;
  calendar_id: string;
  kind: "event" | "task";
  uid: string;
  summary: string;
  description?: string;
  location?: string;
  start?: string;
  end?: string;
  due?: string;
  rrule?: string;
  exdates?: string[];
  recurrence_id?: string;
  status?: string;
  completed?: string;
  priority?: number;
  categories?: string[];
  alarms?: Alarm[];
  created_at: string;
  updated_at: string;
}

export interface Occurrence {
  event_id: string;
  calendar_id: string;
  occurrence?: string;
  summary: string;
  location?: string;
  start: string;
  end?: string;
  all_day: boolean;
  starts_at: string;
  ends_at?: string;
  recurring: boolean;
  status?: string;
}

export interface Note {
  id: string;
  title: string;
  body: string;
  pinned: boolean;
  created_at: string;
  updated_at: string;
}

export interface SyncLink {
  id: string;
  calendar_id: string;
  remote_url: string;
  remote_name: string | null;
  mode: "two_way" | "pull_only";
  last_sync_at: string | null;
  last_error: string | null;
}

export interface SyncAccount {
  id: string;
  kind: "caldav" | "google" | "microsoft";
  name: string;
  base_url: string;
  username: string | null;
  status: "ok" | "error" | "needs_auth";
  last_error: string | null;
  last_sync_at: string | null;
  created_at: string;
  links: SyncLink[];
}

export interface DiscoveredCalendar {
  url: string;
  name: string | null;
  color: string | null;
  components: string[];
  writable: boolean;
  linked_calendar_id: string | null;
}

export interface LinkReport {
  link_id: string;
  calendar_id: string;
  pulled_changed: number;
  pulled_deleted: number;
  pushed_changed: number;
  pushed_deleted: number;
  conflicts: number;
  skipped: string[];
  error: string | null;
}

export interface SyncConflict {
  id: string;
  calendar_id: string;
  uid: string;
  summary: string;
  reason: string;
  local_ics: string;
  created_at: string;
}

export interface Invite {
  id: string;
  role: Role;
  note: string | null;
  created_by: string | null;
  created_at: string;
  expires_at: string;
  used_by: string | null;
  used_at: string | null;
}

export interface OAuthStart {
  authorize_url: string;
  state: string;
  redirect_uri: string;
}

export interface GoogleOAuthSettings {
  configured: boolean;
  client_id: string | null;
  has_client_secret: boolean;
  api_url?: string;
  redirect_uri: string | null;
}

export interface MicrosoftOAuthSettings extends GoogleOAuthSettings {
  tenant: string;
}

export type ServerEvent =
  | { type: "reminder"; item_id: string; kind: "event" | "task"; summary: string; location?: string; occurrence: string; at: string }
  | { type: "changed"; what: "calendar" | "tasks" | "notes" | "devices" | "workspace" }
  | { type: "pairing_request"; request_id: string; device_name: string }
  | { type: "resync" };

export interface RemoteStatus {
  relays_connected: string[];
  sessions: number;
  public_address: string | null;
}

export interface RemoteSettings {
  enabled: boolean;
  confirm_pairing: boolean;
  relays: string[];
  web_app_url: string;
  name: string;
  turn_url: string | null;
  turn_username: string | null;
  has_turn_credential: boolean;
  server_key: string;
  status: RemoteStatus;
}

export interface PairingInvite {
  id: string;
  code: string;
  link: string;
  payload: string;
  expires_at: string;
  qr_svg: string;
  needs_confirmation: boolean;
}

export interface PendingPairing {
  id: string;
  device_name: string;
  created_at: string;
  expires_at: string;
}

export interface RemoteDevice {
  id: string;
  name: string;
  created_at: string;
  last_seen_at: string | null;
}

export interface TelegramStatus {
  connected: boolean;
  bot_username: string | null;
  last_error: string | null;
}

export interface TelegramSettings {
  enabled: boolean;
  has_bot_token: boolean;
  bot_username: string | null;
  status: TelegramStatus;
}

export interface TelegramLinkInfo {
  chat_id: number;
  username: string | null;
  label: string;
  active_conversation_id: string | null;
  notify_reminders: boolean;
  created_at: string;
  last_seen_at: string | null;
}

export interface TelegramUserStatus {
  enabled: boolean;
  bot_username: string | null;
  link: TelegramLinkInfo | null;
}

export interface TelegramLinkCode {
  code: string;
  deep_link: string | null;
  expires_at: string;
}
