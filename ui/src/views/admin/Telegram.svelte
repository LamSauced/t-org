<script lang="ts">
  import { api } from "../../lib/api";
  import { fail, toast } from "../../lib/state.svelte";
  import type { TelegramSettings } from "../../lib/types";

  let s: TelegramSettings | null = $state(null);
  let token = $state("");

  function refresh() {
    api.telegramSettings().then((r) => (s = r), fail);
  }

  $effect(() => {
    refresh();
  });

  async function toggle(enabled: boolean) {
    try {
      s = await api.setTelegramSettings({ enabled });
      toast(enabled ? "Telegram bot on" : "Telegram bot off");
    } catch (e) {
      fail(e);
      refresh();
    }
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    if (!token.trim()) return;
    try {
      s = await api.setTelegramSettings({ bot_token: token.trim() });
      token = "";
      toast("Telegram bot token saved");
    } catch (err) {
      fail(err);
    }
  }

  async function clearToken() {
    if (!confirm("Remove the Telegram bot token and turn the bot off?")) return;
    try {
      s = await api.setTelegramSettings({ bot_token: "", enabled: false });
      token = "";
      toast("Telegram bot token removed");
    } catch (err) {
      fail(err);
    }
  }
</script>

{#if s}
  <form class="card stack" onsubmit={save}>
    <h2>Telegram bot</h2>
    <p class="muted small">
      Chat with your assistant, approve tool calls with buttons, and receive reminders in Telegram. Uses outbound long polling, so it works
      from anywhere with no open ports or TURN relay. Create a bot with <code>@BotFather</code> and paste its token here; users link their own
      chat under Settings → Devices.
    </p>
    <label class="check">
      <input type="checkbox" checked={s.enabled} disabled={!s.has_bot_token && !s.enabled} onchange={(e) => toggle(e.currentTarget.checked)} />
      On
    </label>
    {#if s.enabled}
      <div class="row wrap status small">
        <span class="spacer muted">
          {#if s.status.connected}
            <span class="badge ok">connected</span>
            {#if s.status.bot_username || s.bot_username}
              @{s.status.bot_username || s.bot_username}
            {/if}
          {:else if s.status.last_error}
            <span class="badge warn">error</span> {s.status.last_error}
          {:else}
            Connecting…
          {/if}
        </span>
        <button type="button" class="small ghost" onclick={refresh}>Refresh</button>
      </div>
    {/if}
    <label>
      <span>Bot token {s.has_bot_token ? "(set; enter a new token to replace)" : ""}</span>
      <input type="password" bind:value={token} placeholder="123456:ABC-DEF…" autocomplete="off" autocapitalize="none" />
    </label>
    <div class="row wrap">
      <button class="primary" type="submit" disabled={!token.trim()}>Save token</button>
      {#if s.has_bot_token}
        <button type="button" class="small danger" onclick={clearToken}>Clear token</button>
      {/if}
    </div>
  </form>
{/if}

<style>
  .status { padding: 0.45rem 0.65rem; border-radius: var(--radius-sm); background: var(--surface-2, var(--bg)); }
</style>
