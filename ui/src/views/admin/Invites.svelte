<script lang="ts">
  import Icon from "../../components/Icon.svelte";
  import { api } from "../../lib/api";
  import { remote } from "../../lib/remoteState.svelte";
  import { fail, toast } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { Invite, Role } from "../../lib/types";

  let invites: Invite[] = $state([]);
  let role: Role = $state("user");
  let note = $state("");
  let hours = $state(168);
  let publicUrl = $state("");
  let created: string | null = $state(null);
  let createdIsLink = $state(true);

  async function load() {
    try {
      const [list, srv] = await Promise.all([api.invites(), api.serverSettings().catch(() => ({ public_url: null }))]);
      invites = list;
      publicUrl = srv.public_url ?? "";
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  function isLocalOrigin(origin: string): boolean {
    return /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$/.test(origin);
  }

  async function create(e: SubmitEvent) {
    e.preventDefault();
    try {
      const r = await api.createInvite({ role, note: note || undefined, valid_hours: hours });
      const base = publicUrl.trim().replace(/\/+$/, "");
      if (base) {
        created = `${base}/#/register?invite=${encodeURIComponent(r.code)}`;
        createdIsLink = true;
      } else if (!remote.paired && !isLocalOrigin(location.origin)) {
        const path = location.pathname.replace(/\/+$/, "");
        created = `${location.origin}${path}/#/register?invite=${encodeURIComponent(r.code)}`;
        createdIsLink = true;
      } else {
        created = r.code;
        createdIsLink = false;
      }
      note = "";
      await load();
    } catch (err) {
      fail(err);
    }
  }

  async function copy() {
    if (!created) return;
    try {
      await navigator.clipboard.writeText(created);
      toast("Invite link copied");
    } catch {
      toast("Couldn't copy; select the link and copy it manually", "error");
    }
  }

  async function remove(i: Invite) {
    try {
      await api.deleteInvite(i.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  const status = (i: Invite) => (i.used_at ? "used" : new Date(i.expires_at) < new Date() ? "expired" : "open");
</script>

<form class="card stack" onsubmit={create}>
  <h2>Invite someone</h2>
  <div class="grid2">
    <label><span>Note</span><input bind:value={note} placeholder="For Alex" maxlength="200" /></label>
    <label>
      <span>Valid for</span>
      <select bind:value={hours}>
        <option value={24}>1 day</option>
        <option value={168}>7 days</option>
        <option value={720}>30 days</option>
      </select>
    </label>
  </div>
  <label class="check"><input type="checkbox" checked={role === "admin"} onchange={(e) => (role = e.currentTarget.checked ? "admin" : "user")} /> Admin account</label>
  <div><button class="primary" type="submit">Create invite link</button></div>
  {#if created}
    <div class="created">
      {#if createdIsLink}
        <p class="small">Send this link. It works once and is shown only now:</p>
        <div class="row"><input readonly value={created} aria-label="Invite link" onfocus={(e) => e.currentTarget.select()} /><button type="button" onclick={copy}>Copy</button></div>
      {:else}
        <p class="small">Invite code (works once, shown only now). Set <strong>Public URL</strong> under Admin → Server to get a shareable link:</p>
        <div class="row"><input readonly value={created} aria-label="Invite code" onfocus={(e) => e.currentTarget.select()} /><button type="button" onclick={copy}>Copy</button></div>
      {/if}
    </div>
  {/if}
</form>

<div class="card">
  <h2>Invites</h2>
  <ul class="list">
    {#each invites as i (i.id)}
      <li class="row wrap">
        <div class="spacer">
          <strong>{i.note ?? "Invite"}</strong>
          <span class={["badge", status(i) === "open" ? "ok" : ""]}>{status(i)}</span>
          {#if i.role === "admin"}<span class="badge accent">admin</span>{/if}
          <div class="muted small">Created {fmtRelative(i.created_at)} · {status(i) === "open" ? `expires ${new Date(i.expires_at).toLocaleString()}` : ""}</div>
        </div>
        {#if !i.used_at}<button class="small ghost icon danger" onclick={() => remove(i)} aria-label="Revoke invite"><Icon name="trash" size={16} /></button>{/if}
      </li>
    {:else}
      <li class="muted small">No invites.</li>
    {/each}
  </ul>
</div>

<style>
  .created { background: var(--accent-soft); border-radius: var(--radius-sm); padding: 0.75rem; }
</style>
