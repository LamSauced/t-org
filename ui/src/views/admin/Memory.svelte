<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, toast } from "../../lib/state.svelte";
  import type { EmbeddingSettings, MemoryStatus } from "../../lib/types";

  const QWEN3 = "Instruct: Given a question from the user, retrieve their notes, calendar entries and past conversations that help answer it\nQuery: ";

  let settings: EmbeddingSettings | null = $state(null);
  let status: MemoryStatus | null = $state(null);
  let f = $state({ base_url: "", model: "", api_key: "", query_prefix: "", recall_threshold: 0.42 });
  let busy = $state(false);

  async function load() {
    try {
      [settings, status] = await Promise.all([api.embeddingSettings(), api.memoryStatus()]);
      f = {
        base_url: settings.base_url ?? "",
        model: settings.model ?? "",
        api_key: "",
        query_prefix: settings.query_prefix,
        recall_threshold: settings.recall_threshold,
      };
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  // While the index is catching up, keep the counts fresh.
  $effect(() => {
    if (!status || status.pending === 0) return;
    const t = setInterval(async () => {
      try {
        status = await api.memoryStatus();
      } catch {
        /* next tick */
      }
    }, 3000);
    return () => clearInterval(t);
  });

  async function save(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    try {
      settings = await api.setEmbeddingSettings({
        base_url: f.base_url,
        model: f.model,
        query_prefix: f.query_prefix,
        recall_threshold: Number(f.recall_threshold),
        ...(f.api_key ? { api_key: f.api_key } : {}),
      });
      f.api_key = "";
      toast(settings.configured ? "Embedding model saved; the index updates in the background" : "Embeddings turned off");
      status = await api.memoryStatus();
    } catch (err) {
      fail(err);
    } finally {
      busy = false;
    }
  }

  async function test() {
    try {
      const r = await api.testEmbedding();
      toast(`Embedding model answers: ${r.dims} dimensions in ${r.ms} ms`);
    } catch (e) {
      fail(e);
    }
  }

  async function rebuild() {
    if (!confirm("Rebuild the whole memory index? Search by meaning is incomplete until it finishes.")) return;
    try {
      await api.rebuildMemory();
      setTimeout(async () => (status = await api.memoryStatus()), 1500);
    } catch (e) {
      fail(e);
    }
  }
</script>

<form class="card stack" onsubmit={save}>
  <h2>Memory (embedding model)</h2>
  <p class="muted small">
    Lets the assistant find notes, calendar items and earlier chats by meaning. Any OpenAI-compatible <code>/v1/embeddings</code> server works (llama.cpp,
    Ollama, LM Studio, OpenAI). Without one, memory search uses keywords only.
  </p>
  <div class="grid2">
    <label><span>Server URL</span><input bind:value={f.base_url} placeholder="http://127.0.0.1:8081" inputmode="url" /></label>
    <label><span>Model <span class="muted">(if the server needs one)</span></span><input bind:value={f.model} placeholder="nomic-embed-text" /></label>
  </div>
  <label>
    <span>API key {settings?.has_api_key ? "(set; leave empty to keep)" : "(optional)"}</span>
    <input type="password" bind:value={f.api_key} autocomplete="off" />
  </label>
  <label>
    <span>Query prefix <span class="muted">(some models want an instruction before search queries)</span></span>
    <textarea bind:value={f.query_prefix} rows="2" placeholder="none"></textarea>
  </label>
  <div class="row wrap">
    <button type="button" class="small" onclick={() => (f.query_prefix = QWEN3)}>Use the Qwen3-Embedding instruction</button>
    <button type="button" class="small" onclick={() => (f.query_prefix = "search_query: ")}>nomic-embed</button>
    <button type="button" class="small" onclick={() => (f.query_prefix = "query: ")}>E5</button>
  </div>
  <label>
    <span>Recall threshold <span class="muted">(0–1; higher brings up fewer, closer matches)</span></span>
    <input type="number" bind:value={f.recall_threshold} min="0" max="1" step="0.01" />
  </label>
  <div class="row wrap">
    <button class="primary" type="submit" disabled={busy}>{busy ? "Checking…" : "Save"}</button>
    {#if settings?.configured}<button type="button" onclick={test}>Test</button>{/if}
  </div>
  {#if status}
    <p class="small">
      Index: {status.chunks} pieces from notes, calendar and chats
      {#if status.configured}
        · {status.embedded} embedded{#if status.pending} · <span class="badge warn">{status.pending} pending</span>{/if}
        {#if status.dims} · {status.dims} dimensions{/if}
      {:else}· <span class="muted">keyword search only</span>{/if}
    </p>
    {#if status.last_error}<p class="small danger-text">Last error: {status.last_error}</p>{/if}
    <div><button type="button" class="small" onclick={rebuild}>Rebuild index</button></div>
  {/if}
</form>
