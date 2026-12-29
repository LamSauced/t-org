<script lang="ts">
  import Dialog from "../../../components/Dialog.svelte";
  import Icon from "../../../components/Icon.svelte";
  import { api } from "../../../lib/api";
  import { parseLines } from "../../../lib/kv";
  import { fail, toast } from "../../../lib/state.svelte";
  import type { McpServer } from "../../../lib/types";

  let { isAdmin, commandsAllowed, onchange }: { isAdmin: boolean; commandsAllowed: boolean; onchange: () => void } = $props();

  let servers: McpServer[] = $state([]);
  let open = $state(false);
  let busy = $state(false);
  let editing: McpServer | null = $state(null);
  let f = $state(blank());

  function blank() {
    return { name: "", transport: "http" as "http" | "stdio", url: "", command: "", args: "", secrets: "", enabled: true, shared: false };
  }

  async function load() {
    try {
      servers = await api.mcpServers();
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  function add() {
    editing = null;
    f = blank();
    open = true;
  }

  function edit(s: McpServer) {
    editing = s;
    f = {
      name: s.name,
      transport: s.transport,
      url: s.url ?? "",
      command: s.command ?? "",
      args: s.args.join("\n"),
      secrets: "",
      enabled: s.enabled,
      shared: s.shared,
    };
    open = true;
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    const secrets = f.secrets.trim() ? parseLines(f.secrets, f.transport === "http" ? ":" : "=") : undefined;
    const body = {
      name: f.name,
      transport: f.transport,
      url: f.transport === "http" ? f.url : undefined,
      command: f.transport === "stdio" ? f.command : undefined,
      args: f.transport === "stdio" ? f.args.split("\n").map((a) => a.trim()).filter(Boolean) : [],
      // New server with nothing entered: no secrets. Editing with nothing entered: keep.
      secrets: secrets ?? (editing ? undefined : {}),
      enabled: f.enabled,
      shared: f.transport === "stdio" || f.shared,
    };
    try {
      const s = editing ? await api.updateMcpServer(editing.id, body) : await api.createMcpServer(body);
      toast(s.status.state === "connected" ? `Connected to ${s.name}: ${s.status.tools.length} tools` : `Saved ${s.name}`);
      open = false;
      await load();
      onchange();
    } catch (err) {
      fail(err);
    } finally {
      busy = false;
    }
  }

  async function refresh(s: McpServer) {
    try {
      const r = await api.refreshMcpServer(s.id);
      servers = servers.map((x) => (x.id === r.id ? r : x));
      if (r.status.state === "error") toast(`${r.name}: ${r.status.error}`, "error");
      onchange();
    } catch (e) {
      fail(e);
    }
  }

  async function remove(s: McpServer) {
    if (!confirm(`Remove the MCP server "${s.name}"? Its tools stop being available.`)) return;
    try {
      await api.deleteMcpServer(s.id);
      await load();
      onchange();
    } catch (e) {
      fail(e);
    }
  }

  const stateBadge = { connected: "ok", error: "danger", not_connected: "", disabled: "" } as const;
  const stateLabel = { connected: "connected", error: "error", not_connected: "not connected", disabled: "off" } as const;
</script>

<div class="card stack">
  <div class="row wrap">
    <h2 class="spacer">MCP servers</h2>
    <button class="primary small" onclick={add}><Icon name="plus" size={16} /> Add server</button>
  </div>
  <p class="muted small">Connect Model Context Protocol servers to give the assistant more tools. Their tools ask before running unless the server marks them read-only.</p>
  <ul class="list">
    {#each servers as s (s.id)}
      <li class="row wrap">
        <div class="spacer">
          <strong>{s.name}</strong>
          <span class="badge">{s.transport === "http" ? "HTTP" : "command"}</span>
          <span class={["badge", stateBadge[s.status.state]]}>{stateLabel[s.status.state]}</span>
          {#if s.shared}<span class="badge accent">everyone</span>{/if}
          <div class="muted small">
            {#if s.status.tools.length}{s.status.tools.length} tools: {s.status.tools.join(", ")}{/if}
            {#if s.status.error}<span class="danger-text">{s.status.error}</span>{/if}
          </div>
        </div>
        <button class="small ghost icon" onclick={() => refresh(s)} aria-label={`Reconnect ${s.name}`} title="Reconnect"><Icon name="refresh" size={16} /></button>
        {#if s.can_edit}
          <button class="small ghost icon" onclick={() => edit(s)} aria-label={`Edit ${s.name}`}><Icon name="edit" size={16} /></button>
          <button class="small ghost icon danger" onclick={() => remove(s)} aria-label={`Remove ${s.name}`}><Icon name="trash" size={16} /></button>
        {/if}
      </li>
    {:else}
      <li class="muted small">No MCP servers yet.</li>
    {/each}
  </ul>
</div>

<Dialog bind:open title={editing ? `Edit ${editing.name}` : "Add an MCP server"}>
  <form id="mcp-form" class="stack" onsubmit={save}>
    <label><span>Name</span><input bind:value={f.name} placeholder="files" pattern="[a-z0-9][a-z0-9_\-]{'{0,23}'}" title="Lowercase letters, digits, - and _" required /></label>
    <p class="muted small">Tools are named <code>{f.name || "name"}_tool</code>.</p>
    {#if isAdmin && commandsAllowed && !editing}
      <label>
        <span>Type</span>
        <select bind:value={f.transport}>
          <option value="http">HTTP (streamable)</option>
          <option value="stdio">Command on this server</option>
        </select>
      </label>
    {/if}
    {#if f.transport === "http"}
      <label><span>URL</span><input bind:value={f.url} placeholder="https://mcp.example.com/mcp" inputmode="url" required /></label>
      <label>
        <span>Headers <span class="muted">(one per line, e.g. Authorization: Bearer …)</span></span>
        <textarea bind:value={f.secrets} rows="2" autocomplete="off" placeholder={editing?.secret_keys.length ? `Stored: ${editing.secret_keys.join(", ")}. Leave empty to keep.` : "Authorization: Bearer …"}></textarea>
      </label>
      {#if isAdmin}<label class="check"><input type="checkbox" bind:checked={f.shared} disabled={!!editing} /> Available to everyone on this server</label>{/if}
    {:else}
      <label><span>Command</span><input bind:value={f.command} placeholder="npx" required /></label>
      <label><span>Arguments <span class="muted">(one per line)</span></span><textarea bind:value={f.args} rows="3" placeholder={"-y\n@modelcontextprotocol/server-filesystem\n/srv/shared"}></textarea></label>
      <label>
        <span>Environment <span class="muted">(NAME=value per line)</span></span>
        <textarea bind:value={f.secrets} rows="2" autocomplete="off" placeholder={editing?.secret_keys.length ? `Stored: ${editing.secret_keys.join(", ")}. Leave empty to keep.` : "API_KEY=…"}></textarea>
      </label>
      <p class="muted small">Runs on the server as the server's user and is available to everyone. Only add programs you trust.</p>
    {/if}
    <label class="check"><input type="checkbox" bind:checked={f.enabled} /> On</label>
    <p class="muted small">Secrets are stored encrypted and never shown again.</p>
  </form>
  {#snippet footer()}
    <button onclick={() => (open = false)}>Cancel</button>
    <button class="primary" type="submit" form="mcp-form" disabled={busy}>{busy ? "Connecting…" : editing ? "Save" : "Connect"}</button>
  {/snippet}
</Dialog>
