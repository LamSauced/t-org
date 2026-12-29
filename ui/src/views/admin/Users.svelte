<script lang="ts">
  import Dialog from "../../components/Dialog.svelte";
  import Icon from "../../components/Icon.svelte";
  import { api } from "../../lib/api";
  import { fail, session, toast } from "../../lib/state.svelte";
  import type { Role, User } from "../../lib/types";

  let users: User[] = $state([]);
  let open = $state(false);
  let f = $state({ username: "", display_name: "", password: "", role: "user" as Role });

  async function load() {
    try {
      users = await api.users();
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  async function create(e: SubmitEvent) {
    e.preventDefault();
    try {
      await api.createUser({ ...f, display_name: f.display_name || undefined });
      open = false;
      f = { username: "", display_name: "", password: "", role: "user" };
      await load();
    } catch (err) {
      fail(err);
    }
  }

  async function update(u: User, b: Parameters<typeof api.updateUser>[1], msg?: string) {
    try {
      await api.updateUser(u.id, b);
      if (msg) toast(msg);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  function resetPassword(u: User) {
    const pw = prompt(`New password for ${u.username} (at least 8 characters). They'll be signed out everywhere.`);
    if (pw) update(u, { password: pw }, "Password reset");
  }

  async function remove(u: User) {
    if (!confirm(`Delete ${u.username} and all their data? This can't be undone.`)) return;
    try {
      await api.deleteUser(u.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }
</script>

<div class="card">
  <div class="row"><h2 class="spacer">Users</h2><button class="primary small" onclick={() => (open = true)}><Icon name="plus" size={16} />Add user</button></div>
  <ul class="list">
    {#each users as u (u.id)}
      <li class="row wrap">
        <div class="spacer">
          <strong>{u.display_name}</strong> <span class="muted small">@{u.username}</span>
          {#if u.role === "admin"}<span class="badge accent">admin</span>{/if}
          {#if u.disabled}<span class="badge danger">disabled</span>{/if}
          {#if u.id === session.user?.id}<span class="badge">you</span>{/if}
        </div>
        <button class="small" onclick={() => update(u, { role: u.role === "admin" ? "user" : "admin" })}>{u.role === "admin" ? "Make user" : "Make admin"}</button>
        <button class="small" onclick={() => update(u, { disabled: !u.disabled })}>{u.disabled ? "Enable" : "Disable"}</button>
        <button class="small ghost" onclick={() => resetPassword(u)}>Reset password</button>
        <button class="small ghost icon danger" onclick={() => remove(u)} aria-label={`Delete ${u.username}`}><Icon name="trash" size={16} /></button>
      </li>
    {/each}
  </ul>
</div>

<Dialog bind:open title="Add user">
  <form id="user-form" class="stack" onsubmit={create}>
    <div class="grid2">
      <label><span>Username</span><input bind:value={f.username} autocapitalize="none" required minlength="3" maxlength="32" /></label>
      <label><span>Display name</span><input bind:value={f.display_name} /></label>
    </div>
    <label><span>Initial password</span><input type="password" bind:value={f.password} autocomplete="new-password" required minlength="8" /></label>
    <label class="check"><input type="checkbox" checked={f.role === "admin"} onchange={(e) => (f.role = e.currentTarget.checked ? "admin" : "user")} /> Admin</label>
    <p class="muted small">Or send an invite link so people choose their own password (Invites tab).</p>
  </form>
  {#snippet footer()}
    <button onclick={() => (open = false)}>Cancel</button>
    <button class="primary" type="submit" form="user-form">Create</button>
  {/snippet}
</Dialog>
