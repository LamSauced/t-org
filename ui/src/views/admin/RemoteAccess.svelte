<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, toast } from "../../lib/state.svelte";
  import type { RemoteSettings } from "../../lib/types";

  let s: RemoteSettings | null = $state(null);
  let f = $state({ name: "", relays: "", web_app_url: "", turn_url: "", turn_username: "", turn_credential: "" });

  function fill(r: RemoteSettings) {
    s = r;
    f = {
      name: r.name,
      relays: r.relays.join("\n"),
      web_app_url: r.web_app_url,
      turn_url: r.turn_url ?? "",
      turn_username: r.turn_username ?? "",
      turn_credential: "",
    };
  }

  function refresh() {
    api.remoteSettings().then(fill, fail);
  }

  $effect(() => {
    refresh();
  });

  async function toggle(key: "enabled" | "confirm_pairing", value: boolean) {
    try {
      fill(await api.setRemoteSettings({ [key]: value }));
      toast(key === "enabled" ? (value ? "Remote access on" : "Remote access off") : "Saved");
    } catch (e) {
      fail(e);
    }
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    try {
      fill(
        await api.setRemoteSettings({
          name: f.name,
          relays: f.relays.split(/\s+/).filter(Boolean),
          web_app_url: f.web_app_url,
          turn_url: f.turn_url,
          turn_username: f.turn_username,
          ...(f.turn_credential ? { turn_credential: f.turn_credential } : {}),
        }),
      );
      toast("Remote access settings saved");
    } catch (err) {
      fail(err);
    }
  }
</script>

{#if s}
  <form class="card stack" onsubmit={save}>
    <h2>Remote access</h2>
    <p class="muted small">
      Lets paired devices reach this server from anywhere with internet, without opening ports or a VPN. Devices find the server through
      public relays and then connect directly and encrypted; the relays can't read anything. Users pair their own devices under Settings →
      Devices.
    </p>
    <label class="check"><input type="checkbox" checked={s.enabled} onchange={(e) => toggle("enabled", e.currentTarget.checked)} /> On</label>
    {#if s.enabled}
      <div class="row wrap status small">
        <span class="spacer muted">
          Relays: <strong>{s.status.relays_connected.length}/{s.relays.length}</strong> connected ·
          Active connections: <strong>{s.status.sessions}</strong>{#if s.status.public_address} · Public address: <code>{s.status.public_address}</code>{/if}
        </span>
        <button type="button" class="small ghost" onclick={refresh}>Refresh</button>
      </div>
    {/if}
    <label class="check">
      <input type="checkbox" checked={s.confirm_pairing} onchange={(e) => toggle("confirm_pairing", e.currentTarget.checked)} />
      New devices must be allowed from a signed-in device
    </label>
    <p class="small muted indent">Recommended: someone who gets hold of a pairing link still can't pair without your OK.</p>

    <details>
      <summary class="small">Advanced</summary>
      <div class="stack advanced">
        <label><span>Server name <span class="muted">(shown when pairing)</span></span><input bind:value={f.name} maxlength="60" /></label>
        <label>
          <span>Relays for finding each other <span class="muted">(one wss:// address per line; empty: defaults)</span></span>
          <textarea rows="3" bind:value={f.relays} spellcheck="false" autocapitalize="none"></textarea>
        </label>
        <label><span>Web app address <span class="muted">(where remote devices open t-org)</span></span><input bind:value={f.web_app_url} inputmode="url" /></label>
        <p class="small muted">
          Relay for strict networks (TURN, optional). Most connections are direct; on networks that block that, traffic can go through a TURN
          relay, still encrypted end to end. Free tiers: Cloudflare Realtime, metered.ca.
        </p>
        <div class="grid2">
          <label><span>TURN address</span><input bind:value={f.turn_url} placeholder="turns:turn.example.com:443" autocapitalize="none" /></label>
          <label><span>Username</span><input bind:value={f.turn_username} autocomplete="off" /></label>
        </div>
        <label>
          <span>Credential {s.has_turn_credential ? "(set; leave empty to keep)" : ""}</span>
          <input type="password" bind:value={f.turn_credential} autocomplete="off" />
        </label>
        <p class="small muted">Server key: <code class="key">{s.server_key}</code></p>
        <div><button class="primary" type="submit">Save</button></div>
      </div>
    </details>
  </form>
{/if}

<style>
  .indent { margin-top: -0.4rem; padding-left: 1.6rem; }
  .status { padding: 0.45rem 0.65rem; border-radius: var(--radius-sm); background: var(--surface-2, var(--bg)); }
  .advanced { margin-top: 0.75rem; }
  .key { word-break: break-all; }
  textarea { font-family: inherit; }
</style>
