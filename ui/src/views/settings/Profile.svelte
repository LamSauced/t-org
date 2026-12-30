<script lang="ts">
  import { api } from "../../lib/api";
  import { inDesktopApp } from "../../lib/notify";
  import { disablePush, enablePush, pushSupport } from "../../lib/push";
  import { fmtRelative } from "../../lib/time";
  import type { PushSubscriptionInfo } from "../../lib/types";
  import { fail, session, signOut, toast } from "../../lib/state.svelte";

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

  // Push: notifications while t-org is closed.
  const support = pushSupport();
  let devices: PushSubscriptionInfo[] = $state([]);
  let pushBusy = $state(false);
  const thisDevice = $derived(devices.find((d) => d.this_device));

  async function loadDevices() {
    try {
      devices = await api.pushSubscriptions();
    } catch (e) {
      fail(e);
    }
  }
  $effect(() => {
    loadDevices();
  });

  async function turnOnPush() {
    pushBusy = true;
    try {
      await enablePush();
      permission = Notification.permission;
      await loadDevices();
      toast("Push notifications are on for this device");
    } catch (e) {
      fail(e);
    } finally {
      pushBusy = false;
    }
  }

  async function turnOffPush(d: PushSubscriptionInfo) {
    try {
      if (d.this_device) await disablePush(d.id);
      else await api.deletePushSubscription(d.id);
      await loadDevices();
    } catch (e) {
      fail(e);
    }
  }

  async function testPush() {
    try {
      const r = await api.testPush();
      toast(r.sent ? `Sent to ${r.sent} device${r.sent === 1 ? "" : "s"}` : "No device received it", r.sent ? "info" : "error");
      await loadDevices();
    } catch (e) {
      fail(e);
    }
  }
</script>

<form class="card stack" onsubmit={saveName}>
  <h2>Profile</h2>
  <p class="muted small">Signed in as <strong>{session.user?.username}</strong>{session.user?.role === "admin" ? " (admin)" : ""}.</p>
  <label><span>Display name</span><input bind:value={name} required maxlength="64" /></label>
  <div class="row wrap">
    <button class="primary" type="submit">Save</button>
    <span class="spacer"></span>
    <button type="button" onclick={signOut}>Sign out</button>
  </div>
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

<div class="card stack">
  <h2>Push notifications</h2>
  <p class="muted small">Get reminders and approval requests on this device even when t-org is closed.</p>
  {#if !support.ok}
    <p class="small">{support.reason}</p>
  {:else if thisDevice}
    <p class="ok-text small">On for this device.</p>
  {:else}
    <div><button class="primary" onclick={turnOnPush} disabled={pushBusy}>{pushBusy ? "Turning on…" : "Turn on for this device"}</button></div>
  {/if}
  {#if devices.length}
    <ul class="list">
      {#each devices as d (d.id)}
        <li class="row wrap">
          <div class="spacer">
            <strong>{d.label}</strong>{#if d.this_device} <span class="badge accent">this device</span>{/if}
            <div class="muted small">via {d.service} · {d.last_ok_at ? `last delivered ${fmtRelative(d.last_ok_at)}` : `added ${fmtRelative(d.created_at)}`}</div>
          </div>
          <button class="small" onclick={() => turnOffPush(d)}>Turn off</button>
        </li>
      {/each}
    </ul>
    <div><button class="small" onclick={testPush}>Send a test notification</button></div>
  {/if}
</div>
