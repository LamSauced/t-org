<script lang="ts">
  import { api } from "../../lib/api";
  import { inDesktopApp, switchServer } from "../../lib/notify";
  import { fail } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { SessionInfo } from "../../lib/types";
  import PairedDevices from "./PairedDevices.svelte";
  import TelegramLink from "./TelegramLink.svelte";
  import { forgetServer, remote } from "../../lib/remoteState.svelte";

  function forget() {
    if (!confirm(`Forget ${remote.name} on this device? You'll need to pair it again to connect.`)) return;
    forgetServer();
    location.reload();
  }

  let sessions: SessionInfo[] = $state([]);

  async function load() {
    try {
      sessions = await api.sessions();
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  async function revoke(s: SessionInfo) {
    if (!confirm(`Sign out "${s.device_name}"?`)) return;
    try {
      await api.revokeSession(s.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }
</script>

{#if inDesktopApp()}
  <div class="card stack">
    <h2>Server connection</h2>
    <p class="small muted">Switch to a different t-org server or pair with another one.</p>
    <div><button class="small" onclick={switchServer}>Switch server…</button></div>
  </div>
{/if}

{#if remote.paired}
  <div class="card stack">
    <h2>This device</h2>
    <p class="small">
      Connects to <strong>{remote.name}</strong> remotely, end-to-end encrypted{remote.state === "connected"
        ? `, ${remote.path === "relayed" ? "through a relay" : "directly"}`
        : ""}.
    </p>
    <div><button class="small danger" onclick={forget}>Forget this server</button></div>
  </div>
{/if}

<PairedDevices />

<TelegramLink />

<div class="card">
  <h2>Signed-in devices</h2>
  <ul class="list">
    {#each sessions as s (s.id)}
      <li class="row">
        <div class="spacer">
          <strong>{s.device_name}</strong>
          {#if s.current}<span class="badge ok">this device</span>{/if}
          <div class="muted small">Last active {fmtRelative(s.last_used_at)} · signed in {new Date(s.created_at).toLocaleDateString()}</div>
        </div>
        {#if !s.current}<button class="small danger" onclick={() => revoke(s)}>Sign out</button>{/if}
      </li>
    {/each}
  </ul>
</div>
