<script lang="ts">
  import { api } from "../../lib/api";
  import { fail } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { SessionInfo } from "../../lib/types";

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
