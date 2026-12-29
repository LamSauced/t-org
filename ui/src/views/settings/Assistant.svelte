<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, session, toast } from "../../lib/state.svelte";
  import { browserTz } from "../../lib/time";
  import type { ModelInfo, ProviderProfile } from "../../lib/types";

  let providers: ProviderProfile[] = $state([]);
  let models: ModelInfo[] = $state([]);
  let modelsError = $state("");
  let providerId = $state(session.settings?.provider_id ?? "");
  let model = $state(session.settings?.model ?? "");
  let effort = $state(session.settings?.reasoning_effort ?? "");
  let timezone = $state(session.settings?.timezone ?? browserTz());
  let prompt = $state(session.settings?.system_prompt ?? "");
  let recall = $state(session.settings?.recall ?? true);
  let busy = $state(false);

  const zones: string[] = (Intl as unknown as { supportedValuesOf?: (k: string) => string[] }).supportedValuesOf?.("timeZone") ?? [browserTz()];
  // Without a choice, the first shared provider with a default model is used.
  const fallback = $derived(providers.find((p) => p.scope === "shared" && p.default_model));
  const effective = $derived(providers.find((p) => p.id === providerId) ?? (providerId ? undefined : fallback));

  $effect(() => {
    api.providers().then((p) => (providers = p)).catch(fail);
  });

  $effect(() => {
    const p = effective;
    models = [];
    modelsError = "";
    if (!p) return;
    api.models(p.id).then((m) => (models = m)).catch((e) => (modelsError = e instanceof Error ? e.message : String(e)));
  });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    try {
      session.settings = await api.setChatSettings({
        provider_id: providerId || null,
        model: providerId ? model || null : null,
        reasoning_effort: effort || null,
        system_prompt: prompt || null,
        timezone: timezone || null,
        recall,
      });
      toast("Assistant settings saved");
    } catch (err) {
      fail(err);
    } finally {
      busy = false;
    }
  }
</script>

<form class="card stack" onsubmit={save}>
  <h2>Assistant</h2>
  <div class="grid2">
    <label>
      <span>Model provider</span>
      <select bind:value={providerId}>
        <option value="">Server default{fallback ? ` (${fallback.name})` : ""}</option>
        {#each providers as p (p.id)}<option value={p.id}>{p.name}{p.scope === "personal" ? " (personal)" : ""}</option>{/each}
      </select>
    </label>
    <label>
      <span>Model</span>
      {#if providerId}
        <input bind:value={model} list="model-list" placeholder={effective?.default_model ?? "model id"} />
        <datalist id="model-list">{#each models as m (m.id)}<option value={m.id}></option>{/each}</datalist>
      {:else}
        <input value={fallback?.default_model ?? "—"} disabled />
      {/if}
    </label>
  </div>
  {#if modelsError}<p class="danger-text small">Couldn't list models: {modelsError}</p>{:else if models.length}<p class="muted small">{models.length} models available{effective ? ` on ${effective.name}` : ""}.</p>{/if}
  {#if !providers.length}<p class="muted small">No model providers yet. <a href="#/settings/models">Add one</a>.</p>{/if}
  <div class="grid2">
    <label>
      <span>Reasoning effort</span>
      <select bind:value={effort}>
        <option value="">Model default</option>
        <option value="low">Low</option>
        <option value="medium">Medium</option>
        <option value="high">High</option>
      </select>
    </label>
    <label>
      <span>Time zone</span>
      <select bind:value={timezone}>{#each zones as z (z)}<option value={z}>{z}</option>{/each}</select>
    </label>
  </div>
  <label>
    <span>Custom instructions <span class="muted">(added to the assistant's system prompt)</span></span>
    <textarea bind:value={prompt} rows="4" maxlength="8000" placeholder="e.g. Keep answers short. My work hours are 9–5."></textarea>
  </label>
  <label class="check">
    <input type="checkbox" bind:checked={recall} />
    Remember: bring up relevant notes, calendar items and earlier chats in replies automatically
  </label>
  <p class="muted small indent">Only your own data is used. Replies show what was brought up. The assistant can also search your data when you ask, either way.</p>
  <div><button class="primary" type="submit" disabled={busy}>Save</button></div>
</form>

<style>
  .indent { margin-top: -0.4rem; padding-left: 1.6rem; }
</style>
