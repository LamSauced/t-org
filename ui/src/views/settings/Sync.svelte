<script lang="ts">
  import Dialog from "../../components/Dialog.svelte";
  import Icon from "../../components/Icon.svelte";
  import { api } from "../../lib/api";
  import { inDesktopApp } from "../../lib/notify";
  import { remote as remoteState } from "../../lib/remoteState.svelte";
  import { fail, session, toast } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { Calendar, DiscoveredCalendar, SyncAccount, SyncConflict } from "../../lib/types";

  let accounts: SyncAccount[] = $state([]);
  let calendars: Calendar[] = $state([]);
  let conflicts: SyncConflict[] = $state([]);
  let syncing: string | null = $state(null);

  // Add CalDAV
  let davOpen = $state(false);
  let dav = $state({ name: "", base_url: "", username: "", password: "" });
  let davBusy = $state(false);

  // Link calendars
  let linkOpen = $state(false);
  let linkAccount: SyncAccount | null = $state(null);
  let remote: DiscoveredCalendar[] = $state([]);
  let remoteLoading = $state(false);
  let target: Record<string, string> = $state({}); // remote url -> local calendar id ("" = new)

  // OAuth
  let waitingFor: string | null = $state(null);
  let authUrl: string | null = $state(null);

  const calName = (id: string) => calendars.find((c) => c.id === id)?.name ?? "calendar";
  const kindLabel: Record<SyncAccount["kind"], string> = { caldav: "CalDAV", google: "Google", microsoft: "Microsoft" };

  async function load() {
    try {
      [accounts, calendars, conflicts] = await Promise.all([api.syncAccounts(), api.calendars(), api.conflicts()]);
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  async function addDav(e: SubmitEvent) {
    e.preventDefault();
    davBusy = true;
    try {
      const r = await api.addCaldav({ ...dav, name: dav.name || undefined });
      davOpen = false;
      dav = { name: "", base_url: "", username: "", password: "" };
      await load();
      openLinks(r.account, r.calendars);
    } catch (err) {
      fail(err);
    } finally {
      davBusy = false;
    }
  }

  /** Open the provider's sign-in in the browser; the server's callback page finishes it. */
  async function connect(provider: "google" | "microsoft") {
    const desktop = inDesktopApp();
    const win = desktop ? null : window.open("", "_blank");
    try {
      const start = await api.oauthStart(provider);
      authUrl = start.authorize_url;
      if (desktop) {
        // In the desktop shell, navigating off-origin opens the system browser without leaving this view.
        location.href = start.authorize_url;
      } else if (win) {
        win.opener = null; // the sign-in page gets no handle back to t-org
        win.location.href = start.authorize_url;
      } else {
        location.href = start.authorize_url;
      }
      const before = new Set(accounts.map((a) => `${a.id}:${a.status}:${a.last_error ?? ""}`));
      waitingFor = provider;
      for (let i = 0; i < 90 && waitingFor === provider; i++) {
        await new Promise((r) => setTimeout(r, 2000));
        const now = await api.syncAccounts();
        const changed = now.find((a) => a.kind === provider && !before.has(`${a.id}:${a.status}:${a.last_error ?? ""}`));
        if (changed) {
          accounts = now;
          waitingFor = null;
          authUrl = null;
          toast(`${kindLabel[provider]} account connected`);
          openLinks(changed);
          return;
        }
      }
    } catch (e) {
      win?.close();
      fail(e);
    } finally {
      waitingFor = null;
      authUrl = null;
    }
  }

  async function openLinks(a: SyncAccount, found?: DiscoveredCalendar[]) {
    linkAccount = a;
    linkOpen = true;
    target = {};
    if (found) {
      remote = found;
      return;
    }
    remoteLoading = true;
    remote = [];
    try {
      remote = await api.remoteCalendars(a.id);
    } catch (e) {
      fail(e);
    } finally {
      remoteLoading = false;
    }
  }

  async function link(rc: DiscoveredCalendar, mode: "two_way" | "pull_only") {
    if (!linkAccount) return;
    try {
      await api.link(linkAccount.id, { remote_url: rc.url, mode, calendar_id: target[rc.url] || undefined });
      await load();
      const a = accounts.find((x) => x.id === linkAccount!.id);
      if (a) {
        linkAccount = a;
        remote = await api.remoteCalendars(a.id);
        syncNow(a);
      }
    } catch (e) {
      fail(e);
    }
  }

  async function unlink(linkId: string) {
    if (!confirm("Stop syncing this calendar? Its events stay in t-org.")) return;
    try {
      await api.unlink(linkId);
      await load();
      if (linkAccount) remote = await api.remoteCalendars(linkAccount.id).catch(() => remote);
    } catch (e) {
      fail(e);
    }
  }

  async function syncNow(a: SyncAccount) {
    syncing = a.id;
    try {
      const reps = await api.syncNow(a.id);
      const err = reps.find((r) => r.error);
      if (err) {
        toast(`Sync failed: ${err.error}`, "error", 8000);
      } else {
        const sum = (k: "pulled_changed" | "pulled_deleted" | "pushed_changed" | "pushed_deleted" | "conflicts") => reps.reduce((n, r) => n + r[k], 0);
        const skipped = reps.flatMap((r) => r.skipped);
        toast(
          `Synced: ${sum("pulled_changed")} in, ${sum("pushed_changed")} out, ${sum("pulled_deleted") + sum("pushed_deleted")} deleted` +
            (sum("conflicts") ? `, ${sum("conflicts")} conflict(s)` : "") +
            (skipped.length ? `, ${skipped.length} skipped` : ""),
        );
      }
      await load();
    } catch (e) {
      fail(e);
    } finally {
      syncing = null;
    }
  }

  async function updatePassword(a: SyncAccount) {
    const password = prompt(`New password for ${a.name}`);
    if (!password) return;
    try {
      await api.updateSyncAccount(a.id, { password });
      toast("Password updated");
      await syncNow(a);
    } catch (e) {
      fail(e);
    }
  }

  async function remove(a: SyncAccount) {
    if (!confirm(`Remove ${a.name}? Synced calendars and their events stay in t-org; nothing is deleted on the server.`)) return;
    try {
      await api.deleteSyncAccount(a.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function restore(c: SyncConflict) {
    try {
      await api.restoreConflict(c.id);
      toast("Your version was restored and will be sent at the next sync");
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function dismiss(c: SyncConflict) {
    try {
      await api.dismissConflict(c.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }
</script>

<div class="card">
  <div class="row wrap">
    <h2 class="spacer">Calendar accounts</h2>
    <button
      class="small"
      onclick={() => connect("google")}
      disabled={!!waitingFor || remoteState.paired}
      title={remoteState.paired ? "Connect Google directly from the server or desktop app (OAuth callbacks aren't available over remote access)" : undefined}
    >Connect Google</button>
    {#if session.oauthSync}
      <button class="small" onclick={() => connect("microsoft")} disabled={!!waitingFor}>Connect Microsoft</button>
    {:else}
      <button class="small" disabled title="Work in progress: use CalDAV for now">Microsoft · coming soon</button>
    {/if}
    <button class="small primary" onclick={() => (davOpen = true)}><Icon name="plus" size={16} />CalDAV</button>
  </div>
  {#if waitingFor}
    <p class="muted small">
      Finish signing in to {kindLabel[waitingFor as SyncAccount["kind"]]} in the window that opened…
      {#if authUrl}<a href={authUrl} target="_blank" rel="noopener">Open sign-in page</a>{/if}
      <button class="ghost small" onclick={() => (waitingFor = null)}>Cancel</button>
    </p>
  {/if}
  <ul class="list">
    {#each accounts as a (a.id)}
      <li>
        <div class="row wrap">
          <div class="spacer">
            <strong>{a.name}</strong>
            <span class="badge">{kindLabel[a.kind]}</span>
            {#if a.status === "ok"}<span class="badge ok">ok</span>{:else if a.status === "needs_auth"}<span class="badge warn">sign in again</span>{:else}<span class="badge danger">error</span>{/if}
            <div class="muted small">{a.last_sync_at ? `Synced ${fmtRelative(a.last_sync_at)}` : "Not synced yet"}{a.last_error ? ` · ${a.last_error}` : ""}</div>
          </div>
          <button class="small" onclick={() => syncNow(a)} disabled={syncing === a.id || !a.links.length}><Icon name="refresh" size={15} />{syncing === a.id ? "Syncing…" : "Sync"}</button>
          <button class="small" onclick={() => openLinks(a)}><Icon name="link" size={15} />Calendars</button>
          {#if a.kind === "caldav"}
            <button class="small ghost" onclick={() => updatePassword(a)}>Password</button>
          {:else if a.status === "needs_auth"}
            <button class="small ghost" onclick={() => connect(a.kind as "google" | "microsoft")}>Reconnect</button>
          {/if}
          <button class="small ghost icon danger" onclick={() => remove(a)} aria-label={`Remove ${a.name}`}><Icon name="trash" size={16} /></button>
        </div>
        {#if a.links.length}
          <ul class="links">
            {#each a.links as l (l.id)}
              <li>
                <span>{l.remote_name ?? l.remote_url}</span> → <strong>{calName(l.calendar_id)}</strong>
                <span class="badge">{l.mode === "two_way" ? "two-way" : "read-only"}</span>
                {#if l.last_error}<span class="danger-text small">{l.last_error}</span>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      </li>
    {:else}
      <li class="muted small">
        No accounts yet. Connect Google or any CalDAV server (iCloud, Fastmail, Nextcloud, Radicale…).{#if !session.oauthSync} Microsoft (Outlook) sync is coming later.{/if}
      </li>
    {/each}
  </ul>
</div>

{#if conflicts.length}
  <div class="card">
    <h2>Sync conflicts</h2>
    <p class="muted small">These events changed on the server while you edited them here. The server's version was kept; you can restore yours.</p>
    <ul class="list">
      {#each conflicts as c (c.id)}
        <li class="row wrap">
          <div class="spacer"><strong>{c.summary}</strong><div class="muted small">{c.reason} · {fmtRelative(c.created_at)}</div></div>
          <button class="small" onclick={() => restore(c)}>Restore mine</button>
          <button class="small ghost" onclick={() => dismiss(c)}>Dismiss</button>
        </li>
      {/each}
    </ul>
  </div>
{/if}

<Dialog bind:open={davOpen} title="Add a CalDAV account">
  <form id="dav-form" class="stack" onsubmit={addDav}>
    <label><span>Server URL</span><input bind:value={dav.base_url} placeholder="https://caldav.fastmail.com/" inputmode="url" required /></label>
    <div class="grid2">
      <label><span>Username</span><input bind:value={dav.username} autocomplete="off" autocapitalize="none" required /></label>
      <label><span>Password</span><input type="password" bind:value={dav.password} autocomplete="off" required /></label>
    </div>
    <label><span>Name <span class="muted">(optional)</span></span><input bind:value={dav.name} placeholder="Work calendar" /></label>
    <p class="muted small">For iCloud use https://caldav.icloud.com with an app-specific password. The password is stored encrypted on the server.</p>
  </form>
  {#snippet footer()}
    <button onclick={() => (davOpen = false)}>Cancel</button>
    <button class="primary" type="submit" form="dav-form" disabled={davBusy}>{davBusy ? "Connecting…" : "Connect"}</button>
  {/snippet}
</Dialog>

<Dialog bind:open={linkOpen} title={`Calendars on ${linkAccount?.name ?? ""}`} wide>
  {#if remoteLoading}
    <p class="muted">Loading…</p>
  {:else}
    <ul class="list">
      {#each remote as rc (rc.url)}
        {@render remoteRow(rc)}
      {:else}
        <li class="muted small">No calendars found on this account.</li>
      {/each}
    </ul>
  {/if}
</Dialog>

{#snippet remoteRow(rc: DiscoveredCalendar)}
  <li class="row wrap">
    <span class="swatch" style:background={rc.color ?? "var(--muted)"}></span>
    <div class="spacer">
      <strong>{rc.name ?? rc.url}</strong>
      {#if !rc.writable}<span class="badge">read-only</span>{/if}
      {#if rc.components.length && !rc.components.includes("VEVENT")}<span class="badge">no events</span>{/if}
    </div>
    {#if rc.linked_calendar_id}
      <span class="small muted">Syncing into <strong>{calName(rc.linked_calendar_id)}</strong></span>
      {#each linkAccount?.links.filter((l) => l.remote_url === rc.url) ?? [] as l (l.id)}
        <button class="small ghost danger" onclick={() => unlink(l.id)}>Stop</button>
      {/each}
    {:else}
      <select bind:value={target[rc.url]} aria-label="Sync into" class="into">
        <option value="">New calendar</option>
        {#each calendars.filter((c) => !c.read_only) as c (c.id)}<option value={c.id}>Into {c.name}</option>{/each}
      </select>
      {#if rc.writable}<button class="small primary" onclick={() => link(rc, "two_way")}>Sync</button>{/if}
      <button class="small" onclick={() => link(rc, "pull_only")}>Read-only</button>
    {/if}
  </li>
{/snippet}

<style>
  .links { list-style: none; margin: 0.4rem 0 0; padding: 0 0 0 0.75rem; border-left: 2px solid var(--border); font-size: 0.88rem; }
  .links li { padding: 0.15rem 0; display: flex; gap: 0.4rem; align-items: center; flex-wrap: wrap; }
  .swatch { width: 12px; height: 12px; border-radius: 3px; flex-shrink: 0; }
  .into { width: auto; min-width: 10rem; }
</style>
