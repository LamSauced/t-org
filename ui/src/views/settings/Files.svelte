<script lang="ts">
  import Icon from "../../components/Icon.svelte";
  import { api } from "../../lib/api";
  import { humanSize } from "../../lib/attachments";
  import { fail, toast } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { StoredFile, WorkspaceEntry, WorkspaceInfo, WorkspaceVersion } from "../../lib/types";

  let ws = $state<WorkspaceInfo | null>(null);
  let dir = $state("");
  let entries: WorkspaceEntry[] = $state([]);
  let folderInput = $state("");
  let busy = $state(false);
  let files: StoredFile[] = $state([]);
  let picker: HTMLInputElement | undefined = $state();
  let versions: WorkspaceVersion[] = $state([]);
  /** Versions of this path only ("" = recent versions of everything). */
  let versionsOf = $state("");
  let preview = $state<{ id: string; summary: string } | null>(null);
  let versionsCard: HTMLElement | undefined = $state();

  async function load() {
    try {
      [ws, files] = await Promise.all([api.workspace(), api.files()]);
      folderInput = ws.kind === "folder" ? ws.path : "";
      if (ws.enabled) await Promise.all([browse(""), loadVersions()]);
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  async function browse(path: string) {
    try {
      entries = await api.workspaceEntries(path);
      dir = path;
    } catch (e) {
      fail(e);
    }
  }

  async function loadVersions(path = versionsOf) {
    try {
      versions = await api.workspaceVersions(path);
      versionsOf = path;
      preview = null;
    } catch (e) {
      fail(e);
    }
  }

  async function historyOf(path: string) {
    await loadVersions(path);
    versionsCard?.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  async function showPreview(v: WorkspaceVersion) {
    if (preview?.id === v.id) return void (preview = null);
    try {
      preview = { id: v.id, ...(await api.workspaceVersionPreview(v.id)) };
    } catch (e) {
      fail(e);
    }
  }

  async function restore(v: WorkspaceVersion) {
    const what = v.exists_now ? `Replace ${v.path} with this earlier version? The current file is kept as a version too.` : `Bring back ${v.path}?`;
    if (!confirm(what)) return;
    try {
      const r = await api.workspaceRestore(v.id);
      toast(`Restored ${r.path}`);
      await Promise.all([browse(dir), loadVersions()]);
    } catch (e) {
      fail(e);
    }
  }

  const reasonLabel = { edit: "before an edit", delete: "deleted", restore: "before a restore" } as const;

  async function setWs(enabled: boolean, path?: string) {
    busy = true;
    try {
      ws = await api.setWorkspace({ enabled, path });
      folderInput = ws.kind === "folder" ? ws.path : "";
      if (ws.enabled) await browse("");
      toast(ws.enabled ? "Working folder on" : "Working folder off");
    } catch (e) {
      fail(e);
    } finally {
      busy = false;
    }
  }

  async function upload(list: FileList | null) {
    if (!list?.length) return;
    try {
      for (const f of Array.from(list)) await api.workspaceUpload(dir ? `${dir}/${f.name}` : f.name, f);
      await browse(dir);
    } catch (e) {
      fail(e);
    } finally {
      if (picker) picker.value = "";
    }
  }

  async function remove(e: WorkspaceEntry) {
    if (!confirm(`Delete ${e.path}?${e.is_dir ? "" : " A copy is kept in t-org's history."}`)) return;
    try {
      await api.workspaceDelete(e.path);
      await Promise.all([browse(dir), loadVersions()]);
    } catch (err) {
      fail(err);
    }
  }

  async function removeFile(f: StoredFile) {
    if (!confirm(`Delete ${f.filename}? Drafts and sent emails keep their own copy.`)) return;
    try {
      await api.deleteFile(f.id);
      files = files.filter((x) => x.id !== f.id);
    } catch (e) {
      fail(e);
    }
  }

  const crumbs = $derived(dir ? dir.split("/").map((name, i, all) => ({ name, path: all.slice(0, i + 1).join("/") })) : []);
</script>

<div class="card stack">
  <h2>Working folder</h2>
  <p class="muted small">
    A folder where the assistant can keep and edit files for you: drafts, lists, reports. It can only see this folder. Reading and creating files
    happen on their own; changing, moving or deleting asks you first (with a preview of the change), and earlier versions are kept.
  </p>
  {#if ws}
    <label class="check"><input type="checkbox" checked={ws.enabled} disabled={busy} onchange={(e) => setWs(e.currentTarget.checked, folderInput || undefined)} /> On</label>
    {#if ws.custom_allowed}
      <form class="row wrap" onsubmit={(e) => { e.preventDefault(); setWs(true, folderInput); }}>
        <label class="spacer"><span>Folder on this computer <span class="muted">(empty: t-org's own storage)</span></span>
          <input bind:value={folderInput} placeholder="/home/you/Documents/t-org" autocapitalize="none" spellcheck="false" />
        </label>
        <button type="submit" disabled={busy}>Use this folder</button>
      </form>
    {/if}
    {#if ws.enabled}
      <p class="small muted">{ws.kind === "folder" ? "Folder:" : "Stored by t-org at"} <code>{ws.path}</code></p>
      <div class="row wrap browse-bar">
        <nav class="crumbs small" aria-label="Folder path">
          <button class="link" onclick={() => browse("")}>Working folder</button>
          {#each crumbs as c (c.path)}<span class="muted">/</span><button class="link" onclick={() => browse(c.path)}>{c.name}</button>{/each}
        </nav>
        <span class="spacer"></span>
        <input type="file" multiple hidden bind:this={picker} onchange={(e) => upload(e.currentTarget.files)} />
        <button class="small" onclick={() => picker?.click()}><Icon name="upload" size={14} /> Upload</button>
      </div>
      <ul class="list">
        {#each entries as e (e.path)}
          <li class="row wrap">
            {#if e.is_dir}
              <button class="link spacer entry" onclick={() => browse(e.path)}>📁 {e.name}</button>
            {:else}
              <span class="spacer entry">{e.name} <span class="muted small">{humanSize(e.size)}{e.modified ? ` · ${fmtRelative(e.modified)}` : ""}</span></span>
              <button class="small ghost icon" onclick={() => historyOf(e.path)} aria-label={`Earlier versions of ${e.name}`} title="Earlier versions"><Icon name="history" size={16} /></button>
              <button class="small ghost icon" onclick={() => api.workspaceDownload(e.path).catch(fail)} aria-label={`Download ${e.name}`}><Icon name="download" size={16} /></button>
            {/if}
            <button class="small ghost icon danger" onclick={() => remove(e)} aria-label={`Delete ${e.name}`}><Icon name="trash" size={16} /></button>
          </li>
        {:else}
          <li class="muted small">Empty. Ask the assistant to save something here, or upload files.</li>
        {/each}
      </ul>
    {/if}
  {/if}
</div>

{#if ws?.enabled}
  <div class="card stack" bind:this={versionsCard}>
    <div class="row wrap">
      <h2 class="spacer">Earlier versions{versionsOf ? ` of ${versionsOf}` : ""}</h2>
      {#if versionsOf}<button class="small ghost" onclick={() => loadVersions("")}>Show all</button>{/if}
    </div>
    <p class="muted small">Kept automatically before the assistant (or you) changes or deletes a file; the latest 200 are kept.</p>
    {#if versions.length}
      <ul class="list versions">
        {#each versions as v (v.id)}
          <li class="stack">
            <div class="row wrap">
              <span class="spacer entry"><strong>{v.path}</strong>
                <span class="muted small">{reasonLabel[v.reason]} · {fmtRelative(v.created_at)} · {humanSize(v.size)}{v.exists_now ? "" : " · not in the folder now"}</span></span>
              <button class="small ghost" onclick={() => showPreview(v)} aria-expanded={preview?.id === v.id}>Preview</button>
              <button class="small" onclick={() => restore(v)}>{v.exists_now ? "Restore" : "Bring back"}</button>
              <button class="small ghost icon" onclick={() => api.workspaceVersionDownload(v).catch(fail)} aria-label={`Download this version of ${v.path}`}><Icon name="download" size={16} /></button>
            </div>
            {#if preview?.id === v.id}
              <pre class="summary">{#each preview.summary.split("\n") as line, i (i)}<span class={[line.startsWith("+") && !line.startsWith("+++") && "add", line.startsWith("-") && !line.startsWith("---") && "del"]}>{line}</span>{"\n"}{/each}</pre>
            {/if}
          </li>
        {/each}
      </ul>
    {:else}
      <p class="muted small">No earlier versions{versionsOf ? " of this file" : ""} yet.</p>
    {/if}
  </div>
{/if}

<div class="card stack">
  <h2>Uploaded files</h2>
  <p class="muted small">Files you attach in chat (paperclip). The assistant can read them and attach them to emails, also later.</p>
  {#if files.length}
    <ul class="list">
      {#each files as f (f.id)}
        <li class="row wrap">
          <span class="spacer"><strong>{f.filename}</strong> <span class="muted small">{humanSize(f.size)} · {fmtRelative(f.created_at)}</span></span>
          <button class="small" onclick={() => api.downloadFile(f.id, f.filename).catch(fail)}>Download</button>
          <button class="small danger" onclick={() => removeFile(f)}>Delete</button>
        </li>
      {/each}
    </ul>
  {:else}
    <p class="muted small">No files yet.</p>
  {/if}
</div>

<style>
  .crumbs { display: flex; flex-wrap: wrap; align-items: center; gap: 0.25rem; }
  button.link { background: none; border: none; padding: 0; color: var(--accent); cursor: pointer; font: inherit; }
  .entry { text-align: left; overflow: hidden; text-overflow: ellipsis; }
  .browse-bar { align-items: center; }
  .versions li { gap: 0.4rem; }
  .summary { margin: 0; padding: 0.5rem 0.75rem; max-height: 22rem; overflow: auto; font-size: 0.8rem; white-space: pre-wrap; background: var(--surface-2, var(--bg)); border-radius: 6px; }
  .summary .add { color: var(--ok); background: color-mix(in srgb, var(--ok) 10%, transparent); }
  .summary .del { color: var(--danger); background: color-mix(in srgb, var(--danger) 10%, transparent); }
</style>
