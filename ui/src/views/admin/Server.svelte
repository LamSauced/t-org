<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, toast } from "../../lib/state.svelte";
  import type { GoogleOAuthSettings, MicrosoftOAuthSettings } from "../../lib/types";

  let publicUrl = $state("");
  let google: GoogleOAuthSettings | null = $state(null);
  let microsoft: MicrosoftOAuthSettings | null = $state(null);
  let g = $state({ client_id: "", client_secret: "" });
  let m = $state({ client_id: "", client_secret: "", tenant: "common" });

  async function load() {
    try {
      const [s, gs, ms] = await Promise.all([api.serverSettings(), api.googleSettings(), api.microsoftSettings()]);
      publicUrl = s.public_url ?? "";
      google = gs;
      microsoft = ms;
      g = { client_id: gs.client_id ?? "", client_secret: "" };
      m = { client_id: ms.client_id ?? "", client_secret: "", tenant: ms.tenant };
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

<form class="card stack" onsubmit={saveGoogle}>
  <h2>Google Calendar sync</h2>
  <p class="muted small">Create an OAuth client in Google Cloud (CalDAV API enabled). See docs/google-sync.md.</p>
  {#if google?.redirect_uri}<p class="small">Redirect URI to register: <code>{google.redirect_uri}</code></p>{/if}
  <div class="grid2">
    <label><span>Client ID</span><input bind:value={g.client_id} autocomplete="off" /></label>
    <label><span>Client secret {google?.has_client_secret ? "(set; leave empty to keep)" : ""}</span><input type="password" bind:value={g.client_secret} autocomplete="off" /></label>
  </div>
  <div><button class="primary" type="submit">Save</button> {#if google?.configured}<span class="badge ok">configured</span>{/if}</div>
</form>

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
