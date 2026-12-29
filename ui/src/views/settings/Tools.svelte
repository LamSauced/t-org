<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, session } from "../../lib/state.svelte";
  import type { ToolInfo } from "../../lib/types";
  import CustomTools from "./tools/CustomTools.svelte";
  import McpServers from "./tools/McpServers.svelte";

  let tools: ToolInfo[] = $state([]);
  let loaded = $state(false);
  let commandsAllowed = $state(false);
  const isAdmin = $derived(session.user?.role === "admin");

  async function load() {
    try {
      tools = await api.tools();
    } catch (e) {
      fail(e);
    } finally {
      loaded = true;
    }
  }
  $effect(() => {
    load();
  });
  $effect(() => {
    if (isAdmin) api.networkSettings().then((n) => (commandsAllowed = n.commands_allowed), fail);
  });

  const groups = $derived.by(() => {
    const m = new Map<string, ToolInfo[]>();
    for (const t of tools) {
      const g = t.source.kind === "builtin" ? "Built-in" : t.source.kind === "mcp" ? `MCP: ${t.source.server}` : "Custom";
      m.set(g, [...(m.get(g) ?? []), t]);
    }
    return [...m.entries()];
  });

  async function setPref(t: ToolInfo, change: { enabled?: boolean; confirm?: boolean }) {
    const enabled = change.enabled ?? t.enabled;
    const confirm = change.confirm ?? t.confirm;
    try {
      const u = await api.setToolPref(t.name, {
        enabled: enabled ? null : false,
        confirm: confirm === t.default_confirm ? null : confirm,
      });
      tools = tools.map((x) => (x.name === u.name ? u : x));
    } catch (e) {
      fail(e);
    }
  }
</script>

<div class="card stack">
  <h2>Tools the assistant can use</h2>
  <p class="muted small">
    Turn tools off to hide them from the assistant. With <strong>Ask first</strong> on, the chat pauses and shows you the exact call before it
    runs. Deleting and tools from outside sources ask by default.
  </p>
  {#if !loaded}<p class="muted">Loading…</p>{/if}
  {#each groups as [group, items] (group)}
    <h3>{group}</h3>
    <ul class="list tools">
      {#each items as t (t.name)}
        <li>
          <div class="spacer info">
            <strong>{t.title}</strong>
            <code class="small muted">{t.name}</code>
            <div class="muted small desc" title={t.description}>{t.description.replace(/^\[[^\]]* MCP server\] /, "")}</div>
          </div>
          <label class="check small"><input type="checkbox" checked={t.enabled} onchange={(e) => setPref(t, { enabled: e.currentTarget.checked })} aria-label={`Use ${t.name}`} /> On</label>
          <label class="check small" title={t.confirm_locked ? "Commands always ask before running" : ""}>
            <input
              type="checkbox"
              checked={t.confirm}
              disabled={t.confirm_locked || !t.enabled}
              onchange={(e) => setPref(t, { confirm: e.currentTarget.checked })}
              aria-label={`Ask before ${t.name}`}
            /> Ask first
          </label>
        </li>
      {/each}
    </ul>
  {/each}
</div>

<McpServers {isAdmin} {commandsAllowed} onchange={load} />
<CustomTools {isAdmin} {commandsAllowed} onchange={load} />

<style>
  h3 { font-size: 0.85rem; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); margin: 0.75rem 0 0; }
  .tools li { display: flex; align-items: center; gap: 0.9rem; }
  .info { min-width: 0; }
  .info code { margin-left: 0.35rem; }
  .desc { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  @media (max-width: 600px) {
    .tools li { flex-wrap: wrap; gap: 0.25rem 0.9rem; }
    .info { flex-basis: 100%; }
    .info code { display: none; }
  }
</style>
