<script lang="ts">
  import { reconnect, remote } from "../lib/remoteState.svelte";

  let { banner = false }: { banner?: boolean } = $props();

  const label = $derived(
    remote.state === "connected"
      ? `${remote.name} · ${remote.path === "relayed" ? "relayed" : "direct"}`
      : remote.state === "connecting"
        ? `Connecting to ${remote.name}…`
        : remote.state === "failed"
          ? `Can't reach ${remote.name}`
          : remote.name,
  );
</script>

{#if remote.paired}
  {#if banner}
    {#if remote.state === "failed"}
      <div class="banner" role="alert">
        <span>Can't reach {remote.name}. Is the computer running t-org on and online?</span>
        <button class="small" onclick={reconnect}>Retry</button>
      </div>
    {/if}
  {:else}
    <div class="indicator small" title="Remote connection: end-to-end encrypted">
      <span class={["dot", remote.state]} aria-hidden="true"></span>
      <span class="text">{label}</span>
      {#if remote.state === "failed"}<button class="link small" onclick={reconnect}>Retry</button>{/if}
    </div>
  {/if}
{/if}

<style>
  .indicator { display: flex; align-items: center; gap: 0.4rem; padding: 0.3rem 0.6rem; color: var(--muted); min-width: 0; }
  .text { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--muted); flex: none; }
  .dot.connected { background: var(--ok); }
  .dot.connecting { background: var(--accent); animation: pulse 1s infinite alternate; }
  .dot.failed { background: var(--danger); }
  @keyframes pulse { to { opacity: 0.3; } }
  .banner { display: flex; align-items: center; gap: 0.75rem; justify-content: space-between; padding: 0.5rem 1rem; background: color-mix(in srgb, var(--danger) 12%, var(--surface)); border-bottom: 1px solid var(--border); }
  button.link { background: none; border: none; padding: 0; color: var(--accent); cursor: pointer; }
</style>
