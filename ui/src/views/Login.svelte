<script lang="ts">
  import { api, deviceName } from "../lib/api";
  import { forgetServer, remote } from "../lib/remoteState.svelte";
  import { navigate, router, signedIn } from "../lib/state.svelte";
  import type { Health } from "../lib/types";

  let health: Health | null = $state(null);
  let healthError = $state("");
  let username = $state("");
  let password = $state("");
  let displayName = $state("");
  let busy = $state(false);
  let error = $state("");

  const invite = $derived(router.route.path === "/register" ? (router.route.params.get("invite") ?? "") : "");

  function checkHealth() {
    healthError = "";
    api
      .health()
      .then((h) => (health = h))
      .catch((e) => (healthError = e instanceof Error && e.message ? e.message : "Can't reach the t-org server."));
  }

  $effect(() => {
    checkHealth();
  });

  function forget() {
    if (!confirm(`Forget ${remote.name || "this server"} on this device? You'll need to pair it again to connect.`)) return;
    forgetServer();
    navigate("/connect");
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = "";
    try {
      const res = invite
        ? await api.register({ invite, username, display_name: displayName || undefined, password, device_name: deviceName() })
        : await api.login(username, password, deviceName());
      await signedIn(res.token, res.user);
      navigate("/chat");
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="wrap">
  <form class="card" onsubmit={submit}>
    <div class="brand"><span class="logo" aria-hidden="true"></span>t-org</div>
    {#if healthError}
      <p class="danger-text">{healthError}</p>
      <div class="row wrap">
        <button type="button" class="primary" onclick={checkHealth}>Try again</button>
        {#if remote.paired}<button type="button" class="ghost" onclick={forget}>Forget this server</button>{/if}
      </div>
    {:else if health?.setup_required && !invite}
      <h1>Welcome</h1>
      <p>This server has no accounts yet. Create the first admin on the server machine:</p>
      <pre>t-org-server user add &lt;name&gt; --admin</pre>
      <p class="muted small">Then reload this page and sign in.</p>
    {:else}
      <h1>{invite ? "Create your account" : "Sign in"}</h1>
      <label><span>Username</span><input bind:value={username} autocomplete="username" autocapitalize="none" required /></label>
      {#if invite}
        <label><span>Display name <span class="muted">(optional)</span></span><input bind:value={displayName} autocomplete="name" /></label>
      {/if}
      <label>
        <span>Password</span>
        <input type="password" bind:value={password} autocomplete={invite ? "new-password" : "current-password"} minlength={invite ? 8 : undefined} required />
      </label>
      {#if error}<p class="danger-text small" role="alert">{error}</p>{/if}
      <button class="primary" type="submit" disabled={busy}>{busy ? "…" : invite ? "Create account" : "Sign in"}</button>
      {#if invite}
        <button type="button" class="ghost small" onclick={() => navigate("/")}>I already have an account</button>
      {/if}
      {#if remote.paired}
        <button type="button" class="ghost small" onclick={forget}>Forget this server</button>
      {/if}
    {/if}
  </form>
  {#if health}<p class="muted small ver">t-org {health.version}</p>{/if}
</div>

<style>
  .wrap { min-height: 100%; display: grid; place-content: center; padding: 1rem; gap: 0.5rem; }
  form { width: min(380px, calc(100vw - 2rem)); display: flex; flex-direction: column; gap: 0.85rem; padding: 1.5rem; }
  .brand { display: flex; align-items: center; gap: 0.5rem; font-weight: 700; font-size: 1.1rem; margin-bottom: 0.25rem; }
  .logo { width: 22px; height: 22px; border-radius: var(--radius-sm); background: var(--accent); }
  .ver { text-align: center; }
  pre { margin: 0; }
  :global(.wrap h1) { margin: 0; }
</style>
