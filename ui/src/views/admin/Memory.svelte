<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, toast } from "../../lib/state.svelte";
  import type { EmbeddingMode, EmbeddingSettings, MemoryStatus, ModelDownload } from "../../lib/types";

  const QWEN3 = "Instruct: Given a question from the user, retrieve their notes, calendar entries and past conversations that help answer it\nQuery: ";

  let settings = $state<EmbeddingSettings | null>(null);
  let status = $state<MemoryStatus | null>(null);
  let f = $state({ mode: "builtin" as EmbeddingMode, base_url: "", model: "", api_key: "", query_prefix: "", recall_threshold: 0.42 });
  let busy = $state(false);

  async function load() {
    try {
      [settings, status] = await Promise.all([api.embeddingSettings(), api.memoryStatus()]);
      f = {
        mode: settings.mode,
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

  const download = $derived(status?.builtin_download ?? null);
  // While the model downloads or the index catches up, keep the numbers fresh.
  $effect(() => {
    if (!status || (status.pending === 0 && download?.state !== "downloading")) return;
    const t = setInterval(async () => {
      try {
        status = await api.memoryStatus();
      } catch {
        /* next tick */
      }
    }, 2000);
    return () => clearInterval(t);
  });

  const pct = (d: ModelDownload) => (d.total ? Math.floor((d.bytes * 100) / d.total) : 0);
  const mb = (n: number) => `${Math.round(n / 1048576)} MB`;

  async function save(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    try {
      const server = f.mode === "server";
      settings = await api.setEmbeddingSettings({
        mode: f.mode,
        recall_threshold: Number(f.recall_threshold),
        ...(server ? { base_url: f.base_url, model: f.model, query_prefix: f.query_prefix } : {}),
        ...(server && f.api_key ? { api_key: f.api_key } : {}),
      });
      f.api_key = "";
      f.query_prefix = settings.query_prefix;
      toast(
        settings.mode === "off"
          ? "Embeddings turned off"
          : settings.mode === "builtin" && settings.builtin_download.state !== "ready"
            ? "Saved; the built-in model is downloading"
            : "Saved; the index updates in the background",
      );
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
  <h2>Memory</h2>
  <p class="muted small">
    Lets the assistant find notes, calendar items and earlier chats by meaning ("teeth checkup" finds "Dentist"). Keyword search always works.
  </p>

  <fieldset class="modes">
    <legend>Embedding model</legend>
    <label class="check">
      <input type="radio" bind:group={f.mode} value="builtin" disabled={settings ? !settings.builtin_available : false} />
      <span>
        <strong>Built-in</strong> · {settings?.builtin_name ?? "Qwen3-Embedding-0.6B"}, runs on this server's CPU
        <span class="muted small block">About 640 MB, downloaded once; uses ~650 MB of memory while in use and is unloaded after 10 idle minutes. Multilingual.</span>
        {#if settings && !settings.builtin_available}<span class="small danger-text block">Not included in this build.</span>{/if}
      </span>
    </label>
    <label class="check">
      <input type="radio" bind:group={f.mode} value="server" />
      <span>
        <strong>Embedding server</strong>
        <span class="muted small block">Any OpenAI-compatible <code>/v1/embeddings</code> endpoint: llama.cpp, Ollama, LM Studio, OpenAI…</span>
      </span>
    </label>
    <label class="check">
      <input type="radio" bind:group={f.mode} value="off" />
      <span><strong>Off</strong> <span class="muted small block">Keyword search only; nothing to download.</span></span>
    </label>
  </fieldset>

  {#if f.mode === "builtin" && settings?.mode === "builtin" && download}
    <div class="small">
      {#if download.state === "ready"}
        <span class="badge ok">ready</span> {settings.builtin_loaded ? "loaded" : "loads on first use"}
        {#if settings.gguf_path}<span class="muted">· from {settings.gguf_path}</span>{/if}
      {:else if download.state === "downloading"}
        <div class="row"><span>Downloading… {pct(download)}% ({mb(download.bytes)} of {mb(download.total)})</span></div>
        <progress max="100" value={pct(download)}></progress>
      {:else if download.state === "error"}
        <span class="danger-text">Download failed: {download.error}. Retrying in a while.</span>
      {:else}
        <span class="muted">Not downloaded yet; starts automatically.</span>
      {/if}
    </div>
  {/if}

  {#if f.mode === "server"}
    <div class="grid2">
      <label><span>Server URL</span><input bind:value={f.base_url} placeholder="http://127.0.0.1:8081" inputmode="url" required /></label>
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
      <button type="button" class="small" onclick={() => (f.query_prefix = QWEN3)}>Qwen3-Embedding</button>
      <button type="button" class="small" onclick={() => (f.query_prefix = "search_query: ")}>nomic-embed</button>
      <button type="button" class="small" onclick={() => (f.query_prefix = "query: ")}>E5</button>
      <button type="button" class="small" onclick={() => (f.query_prefix = "")}>None</button>
    </div>
  {/if}

  {#if f.mode !== "off"}
    <label>
      <span>Recall threshold <span class="muted">(0–1; higher brings up fewer, closer matches)</span></span>
      <input type="number" bind:value={f.recall_threshold} min="0" max="1" step="0.01" />
    </label>
  {/if}
  <div class="row wrap">
    <button class="primary" type="submit" disabled={busy}>{busy ? "Checking…" : "Save"}</button>
    {#if status?.configured}<button type="button" onclick={test}>Test</button>{/if}
  </div>
  {#if status}
    <p class="small">
      Index: {status.chunks} pieces from notes, calendar and chats
      {#if status.configured}
        · {status.embedded} embedded{#if status.pending} · <span class="badge warn">{status.pending} pending</span>{/if}
        {#if status.dims} · {status.dims} dimensions{/if}
      {:else}· <span class="muted">keyword search only for now</span>{/if}
    </p>
    {#if status.last_error}<p class="small danger-text">Last error: {status.last_error}</p>{/if}
    <div><button type="button" class="small" onclick={rebuild}>Rebuild index</button></div>
  {/if}
</form>

<style>
  .modes { border: 1px solid var(--border); border-radius: var(--radius-sm); padding: 0.5rem 0.75rem; display: flex; flex-direction: column; gap: 0.6rem; }
  .modes legend { font-size: 0.85rem; color: var(--muted); padding: 0 0.25rem; }
  .modes label { align-items: flex-start; }
  .block { display: block; }
  progress { width: 100%; }
</style>
