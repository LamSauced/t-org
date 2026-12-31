<script lang="ts">
  import { tick } from "svelte";
  import Dialog from "./Dialog.svelte";
  import { api } from "../lib/api";
  import { fail, navigate } from "../lib/state.svelte";
  import { fmtRelative } from "../lib/time";
  import type { MemoryHit } from "../lib/types";

  let { open = $bindable(false) }: { open?: boolean } = $props();

  let query = $state("");
  let hits: MemoryHit[] = $state([]);
  let loading = $state(false);
  let inputEl: HTMLInputElement | undefined = $state();
  let timer: ReturnType<typeof setTimeout> | null = null;
  let seq = 0;

  $effect(() => {
    if (!open) return;
    tick().then(() => inputEl?.focus());
  });

  $effect(() => {
    const q = query.trim();
    if (timer) clearTimeout(timer);
    if (!open || !q) {
      hits = [];
      loading = false;
      return;
    }
    const mine = ++seq;
    loading = true;
    timer = setTimeout(async () => {
      try {
        const res = await api.memorySearch(q, 20);
        if (mine === seq) hits = res;
      } catch (e) {
        if (mine === seq) fail(e);
      } finally {
        if (mine === seq) loading = false;
      }
    }, 200);
    return () => {
      if (timer) clearTimeout(timer);
    };
  });

  const kindLabel: Record<MemoryHit["kind"], string> = {
    note: "Note",
    item: "Calendar",
    message: "Chat",
    file: "File",
  };

  function hrefOf(h: MemoryHit): string {
    if (h.kind === "note") return `#/notes/${h.source_id}`;
    if (h.kind === "item") return "#/calendar";
    if (h.kind === "message" && h.conversation_id) return `#/chat/${h.conversation_id}`;
    if (h.kind === "file") return "#/settings/files";
    return "#/chat";
  }

  function go(h: MemoryHit) {
    open = false;
    navigate(hrefOf(h).slice(1));
  }

  function snippet(text: string): string {
    const flat = text.replace(/\s+/g, " ").trim();
    return flat.length > 180 ? flat.slice(0, 180) + "…" : flat;
  }
</script>

<Dialog bind:open title="Search everything" wide>
  <div class="stack">
    <input
      bind:this={inputEl}
      bind:value={query}
      type="search"
      placeholder="Search notes, calendar, chats, and files…"
      aria-label="Search everything"
      onkeydown={(e) => {
        if (e.key === "Enter" && hits[0]) {
          e.preventDefault();
          go(hits[0]);
        }
      }}
    />
    {#if loading}
      <p class="muted small">Searching…</p>
    {:else if query.trim() && !hits.length}
      <p class="muted small">No matches found.</p>
    {:else if hits.length}
      <ul class="results">
        {#each hits as h (h.kind + h.source_id + h.title + h.time)}
          <li>
            <button type="button" class="hit" onclick={() => go(h)}>
              <div class="row wrap">
                <span class="badge">{kindLabel[h.kind]}</span>
                <strong class="spacer">{h.title}</strong>
                {#if h.similarity !== null}
                  <span class="muted small">{Math.round(h.similarity * 100)}%</span>
                {/if}
                <span class="muted small">{fmtRelative(h.time)}</span>
              </div>
              <p class="small muted snippet">{snippet(h.text)}</p>
            </button>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="muted small">Type a keyword or phrase to search across all your data.</p>
    {/if}
  </div>
</Dialog>

<style>
  .results { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 0.4rem; }
  .hit {
    width: 100%;
    text-align: left;
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    padding: 0.6rem 0.75rem;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text);
  }
  .hit:hover { background: var(--surface-2); }
  .snippet { margin: 0; }
</style>
