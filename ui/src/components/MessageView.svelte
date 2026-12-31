<script lang="ts">
  import { api } from "../lib/api";
  import { humanSize, splitAttachments } from "../lib/attachments";
  import { renderMarkdown } from "../lib/markdown";
  import { fail } from "../lib/state.svelte";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import type { ApprovalRequest, ChatMessage, RecallRef } from "../lib/types";
  import ToolCard from "./ToolCard.svelte";

  // One assistant step (with its tool calls and their results) or a user message.
  let {
    message,
    results,
    approvals = new Map(),
    ondecide,
    streaming = false,
  }: {
    message: ChatMessage;
    results: Map<string, ChatMessage>;
    approvals?: Map<string, ApprovalRequest>;
    ondecide?: (callId: string, approve: boolean, remember?: boolean) => void;
    streaming?: boolean;
  } = $props();

  const parts = $derived(message.role === "user" ? splitAttachments(message.content) : { text: message.content, files: [] });
  const meta = $derived((message.meta ?? {}) as { error?: string; cancelled?: boolean; model?: string; recalled?: RecallRef[] });
  const recallHref = (r: RecallRef) =>
    r.kind === "note" ? `#/notes/${r.id}` : r.kind === "item" ? "#/calendar" : r.kind === "file" ? "#/settings/files" : null;

  const isImage = (f: { name: string; content_type?: string }) =>
    Boolean(f.content_type?.startsWith("image/")) || /\.(png|jpe?g|gif|webp)$/i.test(f.name);

  let thumbs: Record<string, string> = $state({});
  let lightbox: { id: string; name: string; url: string } | null = $state(null);
  let lightboxOpen = $state(false);

  $effect(() => {
    const imgs = parts.files.filter(isImage);
    if (!imgs.length) return;
    let alive = true;
    const created: string[] = [];
    for (const f of imgs) {
      api
        .fileBlob(f.id)
        .then((blob) => {
          if (!alive) return;
          const url = URL.createObjectURL(blob);
          created.push(url);
          thumbs = { ...thumbs, [f.id]: url };
        })
        .catch(() => {});
    }
    return () => {
      alive = false;
      for (const u of created) URL.revokeObjectURL(u);
      thumbs = {};
    };
  });

  function openLightbox(id: string, name: string, url: string) {
    lightbox = { id, name, url };
    lightboxOpen = true;
  }


</script>

{#if message.role === "user"}
  <div class="msg user">
    {#if parts.text}<div class="bubble">{parts.text}</div>{/if}
    {#if parts.files.length}
      <div class="files">
        {#each parts.files as f (f.id)}
          <div class="file-wrap">
            {#if thumbs[f.id]}
              <button type="button" class="thumb-btn" onclick={() => openLightbox(f.id, f.name, thumbs[f.id]!)} title={`Preview ${f.name}`}>
                <img class="thumb" src={thumbs[f.id]} alt={f.name} />
              </button>
            {/if}
            <button class="file" onclick={() => api.downloadFile(f.id, f.name).catch(fail)} title="Download">
              <Icon name="paperclip" size={14} />{f.name} <span class="muted">{humanSize(f.size)}</span>
            </button>
          </div>
        {/each}
      </div>
    {/if}
  </div>
{:else if message.role === "assistant"}
  <div class="msg assistant">
    {#if meta.recalled?.length}
      <details class="recalled">
        <summary>Remembered {meta.recalled.length} {meta.recalled.length === 1 ? "item" : "items"}</summary>
        <ul>
          {#each meta.recalled as r (r.kind + r.id)}
            <li>{#if recallHref(r)}<a href={recallHref(r)}>{r.title}</a>{:else}{r.title}{/if}</li>
          {/each}
        </ul>
      </details>
    {/if}
    {#if message.reasoning}
      <details class="thinking" open={streaming && !message.content}>
        <summary>{streaming && !message.content ? "Thinking…" : "Thoughts"}</summary>
        <div class="reasoning">{message.reasoning}</div>
      </details>
    {/if}
    {#if message.content}
      <div class="md">{@html renderMarkdown(message.content)}</div>
    {/if}
    {#each message.tool_calls ?? [] as call (call.id)}
      <ToolCard {call} result={results.get(call.id)} approval={approvals.get(call.id)} {ondecide} />
    {/each}
    {#if meta.error}<p class="danger-text small">⚠ {meta.error}</p>{/if}
    {#if meta.cancelled}<p class="muted small">Stopped.</p>{/if}
  </div>
{/if}

<Dialog bind:open={lightboxOpen} title={lightbox?.name ?? "Preview"} wide>
  {#if lightbox}
    <div class="stack lightbox">
      <img src={lightbox.url} alt={lightbox.name} />
      <div>
        <button type="button" class="small" onclick={() => api.downloadFile(lightbox!.id, lightbox!.name).catch(fail)}>
          <Icon name="download" size={15} />Download
        </button>
      </div>
    </div>
  {/if}
</Dialog>

<style>
  .files { display: flex; flex-wrap: wrap; gap: 0.45rem; justify-content: flex-end; }
  .file-wrap { display: flex; flex-direction: column; align-items: flex-end; gap: 0.25rem; }
  .thumb-btn { padding: 0; border: 1px solid var(--border); border-radius: var(--radius-sm); overflow: hidden; background: var(--surface-2); cursor: zoom-in; }
  .thumb { display: block; max-width: 220px; max-height: 180px; object-fit: cover; }
  .lightbox img { max-width: 100%; max-height: 68vh; object-fit: contain; border-radius: var(--radius-sm); margin: 0 auto; }
  .file { display: inline-flex; align-items: center; gap: 0.3rem; font-size: 0.85rem; border-radius: var(--radius-pill); padding: 0.2rem 0.6rem; }
  .recalled { font-size: 0.8rem; color: var(--muted); }
  .recalled summary { cursor: pointer; }
  .recalled ul { margin: 0.25rem 0 0; padding-left: 1.2rem; }
  .msg { display: flex; flex-direction: column; gap: 0.4rem; margin: 0 0 1rem; }
  .user { align-items: flex-end; }
  .bubble {
    background: var(--accent);
    color: var(--accent-fg);
    padding: 0.55rem 0.85rem;
    border-radius: var(--radius);
    max-width: min(80%, 640px);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  :global(html[data-tui="1"]) .bubble {
    background: var(--accent-soft);
    color: var(--text);
    border: 1px solid color-mix(in srgb, var(--accent) 45%, var(--border));
    border-left: 3px solid var(--accent);
  }
  .assistant { max-width: 760px; overflow-wrap: anywhere; }
  .thinking summary { cursor: pointer; list-style: none; display: flex; align-items: center; gap: 0.4rem; }
  .thinking summary::-webkit-details-marker { display: none; }
  .thinking summary { color: var(--muted); font-size: 0.85rem; }
  .thinking summary::before { content: "▸"; font-size: 0.7rem; }
  .thinking[open] summary::before { content: "▾"; }
  .reasoning {
    white-space: pre-wrap;
    color: var(--muted);
    font-size: 0.85rem;
    border-left: 2px solid var(--border);
    padding: 0.25rem 0 0.25rem 0.75rem;
    margin-top: 0.3rem;
    max-height: 260px;
    overflow-y: auto;
  }
</style>
