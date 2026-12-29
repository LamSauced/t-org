<script lang="ts">
  import { inDesktopApp } from "../../lib/notify";
  import { api } from "../../lib/api";
  import { fail, session, toast } from "../../lib/state.svelte";

  let name = $state(session.user?.display_name ?? "");
  let current = $state("");
  let next = $state("");
  let confirmPw = $state("");
  // The desktop app shows notifications natively, no browser permission needed.
  let permission = $state(inDesktopApp() ? "granted" : "Notification" in window ? Notification.permission : "unsupported");

  async function saveName(e: SubmitEvent) {
    e.preventDefault();
    try {
      session.user = await api.updateMe(name);
      toast("Name saved");
    } catch (err) {
      fail(err);
    }
  }

  async function changePassword(e: SubmitEvent) {
    e.preventDefault();
    if (next !== confirmPw) return toast("The new passwords don't match", "error");
    try {
      await api.changePassword(current, next);
      current = next = confirmPw = "";
      toast("Password changed. Other devices were signed out.");
    } catch (err) {
      fail(err);
    }
  }

  async function enableNotifications() {
    permission = await Notification.requestPermission();
  }
</script>

<form class="card stack" onsubmit={saveName}>
  <h2>Profile</h2>
  <p class="muted small">Signed in as <strong>{session.user?.username}</strong>{session.user?.role === "admin" ? " (admin)" : ""}.</p>
  <label><span>Display name</span><input bind:value={name} required maxlength="64" /></label>
  <div><button class="primary" type="submit">Save</button></div>
</form>

<form class="card stack" onsubmit={changePassword}>
  <h2>Password</h2>
  <label><span>Current password</span><input type="password" bind:value={current} autocomplete="current-password" required /></label>
  <div class="grid2">
    <label><span>New password</span><input type="password" bind:value={next} autocomplete="new-password" minlength="8" required /></label>
    <label><span>Repeat new password</span><input type="password" bind:value={confirmPw} autocomplete="new-password" minlength="8" required /></label>
  </div>
  <div><button type="submit">Change password</button></div>
</form>

<div class="card stack">
  <h2>Reminders</h2>
  {#if permission === "granted"}
    <p class="ok-text small">Reminders also appear as system notifications on this device while t-org is open.</p>
  {:else if permission === "denied"}
    <p class="muted small">Notifications are blocked for this site in your browser settings. Reminders still show inside t-org.</p>
  {:else if permission === "unsupported"}
    <p class="muted small">This browser doesn't support notifications. Reminders show inside t-org. On iPhone, add t-org to your Home Screen first.</p>
  {:else}
    <p class="muted small">Reminders show inside t-org. Allow notifications to also get them from your system.</p>
    <div><button onclick={enableNotifications}>Allow notifications</button></div>
  {/if}
</div>
