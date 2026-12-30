<script lang="ts">
  import { api } from "../lib/api";
  import { humanSize, splitAttachments } from "../lib/attachments";
  import { renderMarkdown } from "../lib/markdown";
  import { fail } from "../lib/state.svelte";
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


</script>

{#if message.role === "user"}
  <div class="msg user">
    {#if parts.text}<div class="bubble">{parts.text}</div>{/if}
    {#if parts.files.length}
      <div class="files">
        {#each parts.files as f (f.id)}
          <button class="file" onclick={() => api.downloadFile(f.id, f.name).catch(fail)} title="Download">
            <Icon name="paperclip" size={14} />{f.name} <span class="muted">{humanSize(f.size)}</span>
          </button>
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

<style>
  .files { display: flex; flex-wrap: wrap; gap: 0.35rem; justify-content: flex-end; }
  .file { display: inline-flex; align-items: center; gap: 0.3rem; font-size: 0.85rem; border-radius: 999px; padding: 0.2rem 0.6rem; }
  .recalled { font-size: 0.8rem; color: var(--muted); }
  .recalled summary { cursor: pointer; }
  .recalled ul { margin: 0.25rem 0 0; padding-left: 1.2rem; }
  .msg { display: flex; flex-direction: column; gap: 0.4rem; margin: 0 0 1rem; }
  .user { align-items: flex-end; }
  .bubble {
    background: var(--accent);
    color: var(--accent-fg);
    padding: 0.55rem 0.85rem;
    border-radius: 16px 16px 4px 16px;
    max-width: min(80%, 640px);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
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
