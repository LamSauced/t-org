<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, session, toast } from "../../lib/state.svelte";
  import RemoteAccess from "./RemoteAccess.svelte";
  import Telegram from "./Telegram.svelte";
  import type { GoogleOAuthSettings, MicrosoftOAuthSettings, NetworkSettings } from "../../lib/types";

  let publicUrl = $state("");
  let google: GoogleOAuthSettings | null = $state(null);
  let microsoft: MicrosoftOAuthSettings | null = $state(null);
  let g = $state({ client_id: "", client_secret: "" });
  let m = $state({ client_id: "", client_secret: "", tenant: "common" });
  let net: NetworkSettings | null = $state(null);

  async function load() {
    try {
      const [s, gs, ms, ns] = await Promise.all([
        api.serverSettings(),
        api.googleSettings(),
        session.oauthSync ? api.microsoftSettings() : null,
        api.networkSettings(),
      ]);
      net = ns;
      publicUrl = s.public_url ?? "";
      google = gs;
      microsoft = ms;
      if (gs) g = { client_id: gs.client_id ?? "", client_secret: "" };
      if (ms) m = { client_id: ms.client_id ?? "", client_secret: "", tenant: ms.tenant };
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    load();
  });

  async function savePublic(e: SubmitEvent) {
    e.preventDefault();
    try {
      await api.setServerSettings(publicUrl);
      toast("Saved");
      await load();
    } catch (err) {
      fail(err);
    }
  }

  async function saveNetwork(e: SubmitEvent) {
    e.preventDefault();
    if (!net) return;
    try {
      net = await api.setNetworkSettings({
        allow_user_private_urls: net.allow_user_private_urls,
        allow_user_network_tools: net.allow_user_network_tools,
      });
      toast("Network settings saved");
    } catch (err) {
      fail(err);
    }
  }

  async function saveGoogle(e: SubmitEvent) {
    e.preventDefault();
    try {
      google = await api.setGoogleSettings({ client_id: g.client_id, ...(g.client_secret ? { client_secret: g.client_secret } : {}) });
      g.client_secret = "";
      toast("Google settings saved");
    } catch (err) {
      fail(err);
    }
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast("Redirect URI copied");
    } catch {
      toast("Couldn't copy; select the URI instead", "error");
    }
  }

  async function saveMicrosoft(e: SubmitEvent) {
    e.preventDefault();
    try {
      microsoft = await api.setMicrosoftSettings({ client_id: m.client_id, tenant: m.tenant, ...(m.client_secret ? { client_secret: m.client_secret } : {}) });
      m.client_secret = "";
      toast("Microsoft settings saved");
    } catch (err) {
      fail(err);
    }
  }
</script>

<form class="card stack" onsubmit={savePublic}>
  <h2>Public URL</h2>
  <p class="muted small">The address people use to reach this server, e.g. https://org.example.com. Needed for Google/Microsoft sign-in redirects.</p>
  <label><span>Public URL</span><input bind:value={publicUrl} placeholder="https://org.example.com" inputmode="url" /></label>
  <div><button class="primary" type="submit">Save</button></div>
</form>

{#if net}
  <form class="card stack" onsubmit={saveNetwork}>
    <h2>Network and tools</h2>
    <p class="muted small">Applies to everything regular users set up themselves: model providers, CalDAV accounts, MCP servers and web-request tools. Admins are not restricted.</p>
    <label class="check">
      <input type="checkbox" bind:checked={net.allow_user_private_urls} />
      Let users connect to this server's local network (localhost, 192.168.x.x, 10.x.x.x, …)
    </label>
    <p class="muted small indent">Off protects services only this machine or your LAN can reach (routers, admin panels, cloud metadata). Turn on if users run their own CalDAV or model server at home.</p>
    <label class="check"><input type="checkbox" bind:checked={net.allow_user_network_tools} /> Let users add their own MCP servers and web-request tools</label>
    <p class="small">
      Commands (MCP servers run as programs, shell tools):
      {#if net.commands_allowed}<span class="badge warn">allowed</span> admins can add them under Settings → Tools.
      {:else}<span class="badge">off</span> <span class="muted">start the server with <code>--allow-commands</code> to allow them.</span>{/if}
    </p>
    <div><button class="primary" type="submit">Save</button></div>
  </form>
{/if}

<RemoteAccess />

<Telegram />

<form class="card stack" onsubmit={saveGoogle}>
  <h2>Google Calendar sync</h2>
  <p class="muted small">Create an OAuth client in Google Cloud (Google Calendar API enabled). See docs/google-sync.md.</p>
  {#if google?.redirect_uri}
    <div class="row wrap small">
      <span class="spacer">Redirect URI to register: <code>{google.redirect_uri}</code></span>
      <button type="button" class="small" onclick={() => copy(google!.redirect_uri!)}>Copy</button>
    </div>
  {/if}
  <div class="grid2">
    <label><span>Client ID</span><input bind:value={g.client_id} autocomplete="off" /></label>
    <label><span>Client secret {google?.has_client_secret ? "(set; leave empty to keep)" : ""}</span><input type="password" bind:value={g.client_secret} autocomplete="off" /></label>
  </div>
  <div><button class="primary" type="submit">Save</button> {#if google?.configured}<span class="badge ok">configured</span>{/if}</div>
</form>

{#if !session.oauthSync}
  <div class="card stack">
    <h2>Microsoft (Outlook) sync</h2>
    <p class="muted small">
      Work in progress: calendar sign-in with Microsoft (Outlook) is built but not yet verified with the real service, so it's
      turned off. The operator can try it with <code>--experimental-oauth-sync</code>.
    </p>
  </div>
{:else}
<form class="card stack" onsubmit={saveMicrosoft}>
  <h2>Microsoft (Outlook) sync</h2>
  <p class="muted small">Register an app in Microsoft Entra with the Calendars.ReadWrite permission. See docs/microsoft-sync.md.</p>
  {#if microsoft?.redirect_uri}<p class="small">Redirect URI to register (Web platform): <code>{microsoft.redirect_uri}</code></p>{/if}
  <div class="grid2">
    <label><span>Application (client) ID</span><input bind:value={m.client_id} autocomplete="off" /></label>
    <label><span>Client secret {microsoft?.has_client_secret ? "(set; leave empty to keep)" : ""}</span><input type="password" bind:value={m.client_secret} autocomplete="off" /></label>
  </div>
  <label>
    <span>Tenant</span>
    <input bind:value={m.tenant} list="tenants" />
    <datalist id="tenants"><option value="common"></option><option value="organizations"></option><option value="consumers"></option></datalist>
  </label>
  <div><button class="primary" type="submit">Save</button> {#if microsoft?.configured}<span class="badge ok">configured</span>{/if}</div>
</form>
{/if}

<style>
  .indent { margin-top: -0.4rem; padding-left: 1.6rem; }
</style>
