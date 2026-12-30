<script lang="ts">
  import Dialog from "../../components/Dialog.svelte";
  import Icon from "../../components/Icon.svelte";
  import { api } from "../../lib/api";
  import { changes, fail, toast } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { PairingInvite, PendingPairing, RemoteDevice } from "../../lib/types";

  let enabled = $state<boolean | null>(null);
  let devices: RemoteDevice[] = $state([]);
  let pending: PendingPairing[] = $state([]);
  let invite = $state<PairingInvite | null>(null);
  let open = $state(false);
  let now = $state(Date.now());

  async function load() {
    try {
      const st = await api.remoteStatus();
      enabled = st.enabled;
      [devices, pending] = await Promise.all([api.remoteDevices(), api.pendingPairings()]);
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    void changes.devices;
    load();
  });
  $effect(() => {
    if (!open) return;
    const t = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(t);
  });

  async function pair() {
    try {
      invite = await api.createPairing();
      now = Date.now();
      open = true;
    } catch (e) {
      fail(e);
    }
  }

  async function decide(p: PendingPairing, allow: boolean) {
    try {
      await api.decidePairing(p.id, allow);
      toast(allow ? `${p.device_name} can connect now` : `${p.device_name} was turned away`);
      if (allow) open = false;
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function rename(d: RemoteDevice) {
    const name = prompt("Device name", d.name);
    if (!name || name === d.name) return;
    try {
      await api.renameRemoteDevice(d.id, name);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function revoke(d: RemoteDevice) {
    if (!confirm(`Remove "${d.name}"? It won't be able to connect until it's paired again.`)) return;
    try {
      await api.revokeRemoteDevice(d.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast("Link copied");
    } catch {
      toast("Couldn't copy; select the link instead", "error");
    }
  }

  const left = $derived(invite ? Math.max(0, Math.round((new Date(invite.expires_at).getTime() - now) / 1000)) : 0);
  const leftText = $derived(`${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`);
</script>

<div class="card stack">
  <div class="row wrap">
    <h2 class="spacer">Paired devices</h2>
    {#if enabled}<button class="small primary" onclick={pair}><Icon name="plus" size={14} /> Pair a device</button>{/if}
  </div>
  <p class="muted small">
    Paired phones and computers can reach this t-org from anywhere with internet, with no router setup and no VPN. Only devices paired
    here can connect, and they still sign in.
  </p>
  {#if enabled === false}
    <p class="small muted">Remote access is off. An admin can turn it on under Admin → Server.</p>
  {/if}

  {#if pending.length}
    <ul class="list">
      {#each pending as p (p.id)}
        <li class="row wrap pending-row">
          <span class="spacer"><strong>{p.device_name}</strong> <span class="muted small">wants to connect · {fmtRelative(p.created_at)}</span></span>
          <button class="small primary" onclick={() => decide(p, true)}>Allow</button>
          <button class="small danger" onclick={() => decide(p, false)}>Deny</button>
        </li>
      {/each}
    </ul>
  {/if}

  {#if devices.length}
    <ul class="list">
      {#each devices as d (d.id)}
        <li class="row wrap">
          <span class="spacer"
            ><strong>{d.name}</strong>
            <span class="muted small">paired {fmtRelative(d.created_at)}{d.last_seen_at ? ` · last connected ${fmtRelative(d.last_seen_at)}` : " · not connected yet"}</span></span
          >
          <button class="small ghost icon" onclick={() => rename(d)} aria-label={`Rename ${d.name}`}><Icon name="edit" size={16} /></button>
          <button class="small ghost icon danger" onclick={() => revoke(d)} aria-label={`Remove ${d.name}`}><Icon name="trash" size={16} /></button>
        </li>
      {/each}
    </ul>
  {:else if enabled}
    <p class="muted small">No paired devices yet.</p>
  {/if}
</div>

<Dialog bind:open title="Pair a device">
  {#if invite}
    <div class="stack pair">
      {#if pending.length}
        {#each pending as p (p.id)}
          <div class="ask stack">
            <strong>{p.device_name} wants to connect.</strong>
            <span class="small muted">Allow it only if it's your device and you just scanned this code.</span>
            <div class="row"><button class="primary" onclick={() => decide(p, true)}>Allow</button><button class="danger" onclick={() => decide(p, false)}>Deny</button></div>
          </div>
        {/each}
      {:else if left > 0}
        <p class="small">Scan this with the device's camera, or open the link on it. It works once, for one device.</p>
        <div class="qr" role="img" aria-label="Pairing QR code">{@html invite.qr_svg}</div>
        <div class="row link-row">
          <input readonly value={invite.link} aria-label="Pairing link" onfocus={(e) => e.currentTarget.select()} />
          <button class="small" onclick={() => invite && copy(invite.link)}>Copy</button>
        </div>
        <p class="small muted">
          Expires in {leftText}.{invite.needs_confirmation ? " You'll be asked to allow the device here once it uses the code." : ""}
        </p>
      {:else}
        <p class="small">This code expired.</p>
        <button onclick={pair}>New code</button>
      {/if}
    </div>
  {/if}
</Dialog>

<style>
  .qr { display: flex; justify-content: center; background: #fff; border-radius: 8px; padding: 0.5rem; }
  .qr :global(svg) { width: min(280px, 70vw); height: auto; }
  .link-row input { flex: 1; min-width: 0; font-size: 0.8rem; }
  .ask { padding: 0.75rem; border: 1px solid var(--accent); border-radius: 8px; gap: 0.5rem; }
  .pending-row { background: color-mix(in srgb, var(--accent) 8%, transparent); border-radius: 6px; padding: 0.4rem 0.5rem; }
</style>
