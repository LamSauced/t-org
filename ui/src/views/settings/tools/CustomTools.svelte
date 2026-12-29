<script lang="ts">
  import Dialog from "../../../components/Dialog.svelte";
  import Icon from "../../../components/Icon.svelte";
  import { api } from "../../../lib/api";
  import { formatLines, parseLines } from "../../../lib/kv";
  import { fail, toast } from "../../../lib/state.svelte";
  import type { CustomTool, CustomToolInput, HttpSpec, ShellSpec, ToolParam } from "../../../lib/types";

  let { isAdmin, commandsAllowed, onchange }: { isAdmin: boolean; commandsAllowed: boolean; onchange: () => void } = $props();

  let tools: CustomTool[] = $state([]);
  let open = $state(false);
  let busy = $state(false);
  let editing: CustomTool | null = $state(null);
  let f = $state(blank());

  // Test runner
  let testOpen = $state(false);
  let testing: CustomTool | null = $state(null);
  let testArgs = $state("{}");
  let testResult: { ok: boolean; output: string } | null = $state(null);

  function blank() {
    return {
      name: "",
      description: "",
      kind: "http" as "http" | "shell",
      method: "GET" as HttpSpec["method"],
      url: "",
      headers: "",
      secretHeaders: "",
      argv: "",
      timeout: 30,
      params: [] as ToolParam[],
      enabled: true,
      shared: false,
    };
  }

  async function load() {
    try {
      tools = await api.customTools();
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

  function edit(t: CustomTool) {
    editing = t;
    const b = blank();
    if (t.kind === "http" && t.spec) {
      const s = t.spec as HttpSpec;
      Object.assign(b, { method: s.method, url: s.url, headers: formatLines(s.headers, ":"), params: s.params.map((p) => ({ ...p })) });
    } else if (t.spec) {
      const s = t.spec as ShellSpec;
      Object.assign(b, { argv: s.argv.join("\n"), timeout: s.timeout_secs, params: s.params.map((p) => ({ ...p })) });
    }
    f = { ...b, name: t.name, description: t.description, kind: t.kind, enabled: t.enabled, shared: t.shared };
    open = true;
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    const params = f.params.filter((p) => p.name.trim()).map((p) => ({ ...p, name: p.name.trim() }));
    const body: CustomToolInput = {
      name: f.name.trim(),
      description: f.description,
      kind: f.kind,
      enabled: f.enabled,
      shared: f.kind === "shell" || f.shared,
    };
    if (f.kind === "http") {
      body.http = { method: f.method, url: f.url, params, headers: parseLines(f.headers, ":") };
      if (f.secretHeaders.trim() || !editing) body.secret_headers = parseLines(f.secretHeaders, ":");
    } else {
      body.shell = { argv: f.argv.split("\n").map((a) => a.trim()).filter(Boolean), params, timeout_secs: Number(f.timeout) };
    }
    try {
      editing ? await api.updateCustomTool(editing.id, body) : await api.createCustomTool(body);
      open = false;
      await load();
      onchange();
    } catch (err) {
      fail(err);
    } finally {
      busy = false;
    }
  }

  async function remove(t: CustomTool) {
    if (!confirm(`Delete the tool "${t.name}"?`)) return;
    try {
      await api.deleteCustomTool(t.id);
      await load();
      onchange();
    } catch (e) {
      fail(e);
    }
  }

  function startTest(t: CustomTool) {
    testing = t;
    const params = (t.spec as HttpSpec | ShellSpec | null)?.params ?? [];
    testArgs = JSON.stringify(Object.fromEntries(params.map((p) => [p.name, p.type === "string" ? "" : p.type === "boolean" ? false : 0])), null, 2);
    testResult = null;
    testOpen = true;
  }

  async function runTest(e: SubmitEvent) {
    e.preventDefault();
    if (!testing) return;
    let args: unknown;
    try {
      args = JSON.parse(testArgs || "{}");
    } catch {
      return toast("Arguments must be valid JSON", "error");
    }
    busy = true;
    try {
      testResult = await api.testCustomTool(testing.id, args);
    } catch (err) {
      fail(err);
    } finally {
      busy = false;
    }
  }

  const addParam = () => (f.params = [...f.params, { name: "", type: "string", description: "", required: true }]);
  const dropParam = (i: number) => (f.params = f.params.filter((_, j) => j !== i));
</script>

<div class="card stack">
  <div class="row wrap">
    <h2 class="spacer">Custom tools</h2>
    <button class="primary small" onclick={add}><Icon name="plus" size={16} /> New tool</button>
  </div>
  <p class="muted small">Let the assistant call a web API{isAdmin && commandsAllowed ? " or run a command on this server" : ""}. The description tells it when to use the tool.</p>
  <ul class="list">
    {#each tools as t (t.id)}
      <li class="row wrap">
        <div class="spacer">
          <strong>{t.name}</strong>
          <span class="badge">{t.kind === "http" ? ((t.spec as HttpSpec | null)?.method ?? "HTTP") : "command"}</span>
          {#if !t.enabled}<span class="badge">off</span>{/if}
          {#if t.shared}<span class="badge accent">everyone</span>{/if}
          <div class="muted small">{t.description}</div>
        </div>
        {#if t.can_edit}
          <button class="small" onclick={() => startTest(t)}>Test</button>
          <button class="small ghost icon" onclick={() => edit(t)} aria-label={`Edit ${t.name}`}><Icon name="edit" size={16} /></button>
          <button class="small ghost icon danger" onclick={() => remove(t)} aria-label={`Delete ${t.name}`}><Icon name="trash" size={16} /></button>
        {/if}
      </li>
    {:else}
      <li class="muted small">No custom tools yet.</li>
    {/each}
  </ul>
</div>

<Dialog bind:open title={editing ? `Edit ${editing.name}` : "New tool"} wide>
  <form id="tool-form" class="stack" onsubmit={save}>
    <div class="grid2">
      <label><span>Name</span><input bind:value={f.name} placeholder="get_weather" pattern="[A-Za-z0-9_\-]{'{1,64}'}" title="Letters, digits, - and _" required /></label>
      {#if isAdmin && commandsAllowed && !editing}
        <label>
          <span>Type</span>
          <select bind:value={f.kind}>
            <option value="http">Web request</option>
            <option value="shell">Command on this server</option>
          </select>
        </label>
      {/if}
    </div>
    <label><span>Description</span><textarea bind:value={f.description} rows="2" placeholder="Current weather for a city. Use when the user asks about weather." required></textarea></label>

    {#if f.kind === "http"}
      <div class="grid-url">
        <label>
          <span>Method</span>
          <select bind:value={f.method}>{#each ["GET", "POST", "PUT", "PATCH", "DELETE"] as m (m)}<option>{m}</option>{/each}</select>
        </label>
        <label><span>URL</span><input bind:value={f.url} placeholder={"https://api.example.com/weather/{city}"} inputmode="url" required /></label>
      </div>
      <p class="muted small">Use <code>{"{param}"}</code> in the path or query. Other parameters go in the query string (GET, DELETE) or a JSON body.</p>
      <div class="grid2">
        <label><span>Headers <span class="muted">(Name: value)</span></span><textarea bind:value={f.headers} rows="2" placeholder="Accept: application/json"></textarea></label>
        <label>
          <span>Secret headers <span class="muted">(stored encrypted)</span></span>
          <textarea bind:value={f.secretHeaders} rows="2" autocomplete="off" placeholder={editing?.secret_keys.length ? `Stored: ${editing.secret_keys.join(", ")}. Leave empty to keep.` : "Authorization: Bearer …"}></textarea>
        </label>
      </div>
      {#if isAdmin}<label class="check"><input type="checkbox" bind:checked={f.shared} disabled={!!editing} /> Available to everyone on this server</label>{/if}
    {:else}
      <label><span>Program and arguments <span class="muted">(one per line)</span></span><textarea bind:value={f.argv} rows="3" placeholder={"df\n-h\n{path}"} required></textarea></label>
      <label><span>Timeout (seconds)</span><input type="number" bind:value={f.timeout} min="1" max="300" /></label>
      <p class="muted small">Runs without a shell; each <code>{"{param}"}</code> stays inside its own argument and values can't start with "-". Commands always ask before running.</p>
    {/if}

    <fieldset class="params">
      <legend>Parameters</legend>
      {#each f.params as p, i (i)}
        <div class="param">
          <input bind:value={p.name} placeholder="name" aria-label="Parameter name" />
          <select bind:value={p.type} aria-label="Parameter type">
            <option value="string">text</option><option value="number">number</option><option value="integer">integer</option><option value="boolean">yes/no</option>
          </select>
          <input bind:value={p.description} placeholder="description" aria-label="Parameter description" />
          <label class="check small"><input type="checkbox" bind:checked={p.required} /> required</label>
          <button type="button" class="small ghost icon" onclick={() => dropParam(i)} aria-label="Remove parameter"><Icon name="x" size={14} /></button>
        </div>
      {/each}
      <div><button type="button" class="small" onclick={addParam}><Icon name="plus" size={14} /> Parameter</button></div>
    </fieldset>
    <label class="check"><input type="checkbox" bind:checked={f.enabled} /> On</label>
  </form>
  {#snippet footer()}
    <button onclick={() => (open = false)}>Cancel</button>
    <button class="primary" type="submit" form="tool-form" disabled={busy}>Save</button>
  {/snippet}
</Dialog>

<Dialog bind:open={testOpen} title={`Test ${testing?.name ?? ""}`}>
  <form id="test-form" class="stack" onsubmit={runTest}>
    <label><span>Arguments (JSON)</span><textarea bind:value={testArgs} rows="5" class="mono"></textarea></label>
    {#if testResult}
      <div class="label small">{testResult.ok ? "Result" : "Failed"}</div>
      <pre class={["out", !testResult.ok && "bad"]}>{testResult.output}</pre>
    {/if}
  </form>
  {#snippet footer()}
    <button onclick={() => (testOpen = false)}>Close</button>
    <button class="primary" type="submit" form="test-form" disabled={busy}>{busy ? "Running…" : "Run"}</button>
  {/snippet}
</Dialog>

<style>
  .grid-url { display: grid; grid-template-columns: 7rem 1fr; gap: 0.75rem; }
  .params { border: 1px solid var(--border); border-radius: var(--radius-sm); padding: 0.5rem 0.75rem; display: flex; flex-direction: column; gap: 0.4rem; }
  .params legend { font-size: 0.85rem; color: var(--muted); padding: 0 0.25rem; }
  .param { display: grid; grid-template-columns: 9rem 6.5rem 1fr auto auto; gap: 0.4rem; align-items: center; }
  .mono, .out { font-family: var(--mono); font-size: 0.85rem; }
  .out { margin: 0; max-height: 260px; overflow: auto; white-space: pre-wrap; background: var(--surface-2); padding: 0.5rem; border-radius: var(--radius-sm); }
  .out.bad { color: var(--danger); }
  @media (max-width: 600px) {
    .param { grid-template-columns: 1fr 1fr; }
    .grid-url { grid-template-columns: 1fr; }
  }
</style>
