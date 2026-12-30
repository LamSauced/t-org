<script lang="ts">
  import Dialog from "../../components/Dialog.svelte";
  import Icon from "../../components/Icon.svelte";
  import { api } from "../../lib/api";
  import { fail, session, toast } from "../../lib/state.svelte";
  import type { ProviderProfile } from "../../lib/types";

  let providers: ProviderProfile[] = $state([]);
  let open = $state(false);
  let editing: ProviderProfile | null = $state(null);
  let f = $state({ name: "", base_url: "", api_key: "", default_model: "", vision: false, shared: false });
  let testing: string | null = $state(null);

  const isAdmin = $derived(session.user?.role === "admin");

  async function load() {
    try {
      providers = await api.providers();
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  function add() {
    editing = null;
    f = { name: "", base_url: "", api_key: "", default_model: "", vision: false, shared: false };
    open = true;
  }

  function edit(p: ProviderProfile) {
    editing = p;
    f = { name: p.name, base_url: p.base_url, api_key: "", default_model: p.default_model ?? "", vision: p.vision, shared: p.scope === "shared" };
    open = true;
  }

  async function save() {
    try {
      if (editing) {
        await api.updateProvider(editing.id, {
          name: f.name,
          base_url: f.base_url,
          default_model: f.default_model,
          vision: f.vision,
          ...(f.api_key ? { api_key: f.api_key } : {}),
        });
      } else {
        await api.createProvider({ name: f.name, base_url: f.base_url, api_key: f.api_key || undefined, default_model: f.default_model || undefined, vision: f.vision, shared: f.shared });
      }
      open = false;
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function removeKey() {
    if (!editing || !confirm("Remove the stored API key?")) return;
    try {
      await api.updateProvider(editing.id, { api_key: "" });
      open = false;
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function remove(p: ProviderProfile) {
    if (!confirm(`Delete "${p.name}"?`)) return;
    try {
      await api.deleteProvider(p.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function test(p: ProviderProfile) {
    testing = p.id;
    try {
      const m = await api.models(p.id);
      toast(`${p.name}: reachable, ${m.length} model${m.length === 1 ? "" : "s"}${m.length ? ` (${m.slice(0, 3).map((x) => x.id).join(", ")}${m.length > 3 ? ", …" : ""})` : ""}`);
    } catch (e) {
      fail(e);
    } finally {
      testing = null;
    }
  }
</script>

<div class="card">
  <div class="row"><h2 class="spacer">Model providers</h2><button class="primary small" onclick={add}><Icon name="plus" size={16} />Add</button></div>
  <p class="muted small">Any OpenAI-compatible server works: Ollama, llama.cpp, LM Studio, vLLM, OpenRouter, OpenAI. Shared providers are set up by an admin for everyone; personal ones (with your own API key) are visible only to you.</p>
  <ul class="list">
    {#each providers as p (p.id)}
      <li class="row wrap">
        <div class="spacer">
          <strong>{p.name}</strong> <span class={["badge", p.scope === "shared" ? "accent" : ""]}>{p.scope}</span>
          <div class="muted small">{p.base_url}{p.default_model ? ` · ${p.default_model}` : ""}{p.has_api_key ? " · key set" : ""}{p.vision ? " · sees images" : ""}</div>
        </div>
        <button class="small" onclick={() => test(p)} disabled={testing === p.id}>{testing === p.id ? "Testing…" : "Test"}</button>
        {#if p.can_edit}
          <button class="small ghost icon" onclick={() => edit(p)} aria-label={`Edit ${p.name}`}><Icon name="edit" size={16} /></button>
          <button class="small ghost icon danger" onclick={() => remove(p)} aria-label={`Delete ${p.name}`}><Icon name="trash" size={16} /></button>
        {/if}
      </li>
    {:else}
      <li class="muted small">No providers yet.</li>
    {/each}
  </ul>
</div>

<Dialog bind:open title={editing ? "Edit provider" : "Add provider"}>
  <form
    id="provider-form"
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      save();
    }}
  >
    <label><span>Name</span><input bind:value={f.name} placeholder="Ollama on my desktop" required /></label>
    <label><span>Server URL</span><input bind:value={f.base_url} placeholder="http://localhost:11434" required inputmode="url" /></label>
    <label>
      <span>API key {editing?.has_api_key ? "(leave empty to keep the current one)" : "(if required)"}</span>
      <input type="password" bind:value={f.api_key} autocomplete="off" />
    </label>
    <label><span>Default model</span><input bind:value={f.default_model} placeholder="e.g. llama3.1:8b" /></label>
    <label class="check">
      <input type="checkbox" bind:checked={f.vision} /> The model can see images
    </label>
    <p class="small muted hint">Turn on for vision models (e.g. Gemma 3, Qwen2.5-VL, GPT-4o): attached images are sent to them. Other models get the text found in images instead.</p>
    {#if isAdmin && !editing}<label class="check"><input type="checkbox" bind:checked={f.shared} /> Shared with all users</label>{/if}
  </form>
  {#snippet footer()}
    {#if editing?.has_api_key}<button class="danger" onclick={removeKey}>Remove key</button>{/if}
    <span class="spacer"></span>
    <button onclick={() => (open = false)}>Cancel</button>
    <button class="primary" type="submit" form="provider-form">Save</button>
  {/snippet}
</Dialog>
