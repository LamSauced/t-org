<script lang="ts">
  import { untrack } from "svelte";
  import Icon from "../components/Icon.svelte";
  import { api } from "../lib/api";
  import { renderMarkdown } from "../lib/markdown";
  import { changes, fail, navigate, router } from "../lib/state.svelte";
  import { fmtRelative } from "../lib/time";
  import type { Note } from "../lib/types";

  let notes: Note[] = $state([]);
  let search = $state("");
  let title = $state("");
  let body = $state("");
  let pinned = $state(false);
  let preview = $state(false);
  let saving = $state(false);
  let dirty = $state(false);
  // Bumped on every edit; a save only marks the note clean if nothing changed meanwhile.
  let version = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const currentId = $derived(router.route.path.split("/")[2] ?? null);
  const current = $derived(notes.find((n) => n.id === currentId) ?? null);

  async function load() {
    try {
      notes = await api.notes(search || undefined);
    } catch (e) {
      fail(e);
    }
  }

  // Reload on search (debounced) and on changes from other devices / the agent.
  let searchTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    void search;
    void changes.notes;
    clearTimeout(searchTimer);
    searchTimer = setTimeout(load, 200);
  });

  // Opening a note copies it into the editor (unless we're mid-edit of the same note).
  let openedId: string | null = null;
  $effect(() => {
    const n = current;
    if (!n || (n.id === openedId && untrack(() => dirty))) return;
    openedId = n.id;
    title = n.title;
    body = n.body;
    pinned = n.pinned;
    preview = false;
  });

  function edited() {
    dirty = true;
    version++;
    clearTimeout(timer);
    timer = setTimeout(save, 800);
  }

  async function save() {
    clearTimeout(timer);
    if (!dirty || !currentId) return;
    saving = true;
    const v = version;
    try {
      const n = await api.updateNote(currentId, { title, body, pinned });
      if (v === version) dirty = false;
      notes = notes.map((x) => (x.id === n.id ? n : x));
    } catch (e) {
      fail(e);
    } finally {
      saving = false;
    }
  }

  async function create() {
    await save();
    try {
      const n = await api.createNote({ title: "Untitled" });
      notes = [n, ...notes];
      navigate(`/notes/${n.id}`);
    } catch (e) {
      fail(e);
    }
  }

  async function remove() {
    if (!currentId || !confirm("Delete this note?")) return;
    try {
      await api.deleteNote(currentId);
      dirty = false;
      notes = notes.filter((n) => n.id !== currentId);
      navigate("/notes");
    } catch (e) {
      fail(e);
    }
  }

  function togglePin() {
    pinned = !pinned;
    edited();
  }
</script>

<div class={["notes", currentId && "has-note"]}>
  <aside>
    <div class="head">
      <h2>Notes</h2>
      <button class="primary small" onclick={create}><Icon name="plus" size={16} />New</button>
    </div>
    <div class="search"><input type="search" bind:value={search} placeholder="Search notes" aria-label="Search notes" /></div>
    <ul>
      {#each notes as n (n.id)}
        <li>
          <a href={`#/notes/${n.id}`} class={[n.id === currentId && "active"]} onclick={save}>
            <span class="t">{#if n.pinned}<Icon name="pin" size={13} />{/if}{n.title || "Untitled"}</span>
            <span class="muted small snippet">{n.body.slice(0, 80) || " "}</span>
            <span class="muted small">{fmtRelative(n.updated_at)}</span>
          </a>
        </li>
      {:else}
        <li class="muted small pad">{search ? "No matching notes." : "No notes yet."}</li>
      {/each}
    </ul>
  </aside>

  <section class="editor">
    {#if current}
      <header>
        <button class="ghost icon back" onclick={() => (save(), navigate("/notes"))} aria-label="All notes"><Icon name="left" /></button>
        <span class="muted small">{saving ? "Saving…" : dirty ? "Edited" : "Saved"}</span>
        <span class="spacer"></span>
        <button class={["ghost", "small", preview && "on"]} onclick={() => (preview = !preview)}>{preview ? "Edit" : "Preview"}</button>
        <button class={["ghost", "icon", pinned && "on"]} onclick={togglePin} aria-pressed={pinned} title="Pin" aria-label="Pin"><Icon name="pin" size={18} /></button>
        <button class="ghost icon" onclick={remove} title="Delete" aria-label="Delete note"><Icon name="trash" size={18} /></button>
      </header>
      <input class="title" bind:value={title} oninput={edited} onblur={save} placeholder="Title" aria-label="Title" />
      {#if preview}
        <div class="md preview">{@html renderMarkdown(body || "*Empty note*")}</div>
      {:else}
        <textarea class="body" bind:value={body} oninput={edited} onblur={save} placeholder="Write something… (Markdown supported)" aria-label="Note"></textarea>
      {/if}
    {:else}
      <div class="empty">Select a note or create one.</div>
    {/if}
  </section>
</div>

<style>
  .notes { display: grid; grid-template-columns: 300px 1fr; height: 100%; }
  aside { border-right: 1px solid var(--border); display: flex; flex-direction: column; min-height: 0; background: var(--surface); }
  .head { display: flex; align-items: center; justify-content: space-between; padding: 0.85rem 0.85rem 0.5rem; }
  .head h2 { margin: 0; }
  .search { padding: 0 0.75rem 0.5rem; }
  ul { list-style: none; margin: 0; padding: 0 0.5rem 0.5rem; overflow-y: auto; }
  li a { display: flex; flex-direction: column; gap: 1px; padding: 0.5rem 0.6rem; border-radius: var(--radius-sm); color: var(--text); text-decoration: none; }
  li a:hover { background: var(--surface-2); }
  li a.active { background: var(--accent-soft); }
  .t { display: flex; align-items: center; gap: 0.3rem; font-weight: 500; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .snippet { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .pad { padding: 0.5rem 0.6rem; }
  .editor { display: flex; flex-direction: column; min-width: 0; min-height: 0; }
  header { display: flex; align-items: center; gap: 0.25rem; padding: 0.5rem 0.75rem; border-bottom: 1px solid var(--border); }
  header .on { color: var(--accent); }
  .back { display: none; }
  .title { border: 0; font-size: 1.35rem; font-weight: 600; padding: 1rem 1.25rem 0.25rem; background: transparent; border-radius: 0; }
  .body { flex: 1; border: 0; padding: 0.5rem 1.25rem 1.25rem; background: transparent; resize: none; border-radius: 0; font-size: 1rem; }
  .title:focus-visible, .body:focus-visible { outline: none; }
  .preview { padding: 0.5rem 1.25rem 1.25rem; overflow-y: auto; }
  @media (max-width: 899px) {
    .notes { grid-template-columns: 1fr; }
    .notes.has-note aside { display: none; }
    .notes:not(.has-note) .editor { display: none; }
    aside { border-right: 0; }
    .back { display: inline-flex; }
  }
</style>
