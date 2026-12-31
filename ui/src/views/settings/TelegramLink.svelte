<script lang="ts">
  import Dialog from "../../components/Dialog.svelte";
  import { api } from "../../lib/api";
  import { fail, toast } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { TelegramLinkCode, TelegramUserStatus } from "../../lib/types";

  let status: TelegramUserStatus | null = $state(null);
  let linkCode: TelegramLinkCode | null = $state(null);
  let open = $state(false);
  let now = $state(Date.now());

  async function load() {
    try {
      status = await api.telegramStatus();
    } catch (e) {
      fail(e);
    }
  }

  $effect(() => {
    load();
  });

  $effect(() => {
    if (!open) return;
    const tick = setInterval(() => (now = Date.now()), 1000);
    const poll = setInterval(async () => {
      try {
        const next = await api.telegramStatus();
        status = next;
        if (next.link) {
          open = false;
          linkCode = null;
          toast("Telegram linked");
        }
      } catch {
        // Ignore transient polling failures while dialog is open.
      }
    }, 3000);
    return () => {
      clearInterval(tick);
      clearInterval(poll);
    };
  });

  async function startLink() {
    try {
      linkCode = await api.createTelegramLink();
      now = Date.now();
      open = true;
    } catch (e) {
      fail(e);
    }
  }

  async function toggleReminders(checked: boolean) {
    try {
      const link = await api.updateTelegramLink({ notify_reminders: checked });
      if (status) status = { ...status, link };
    } catch (e) {
      fail(e);
      await load();
    }
  }

  async function unlink() {
    if (!confirm("Unlink your Telegram chat from t-org? The bot will stop replying and sending reminders there.")) return;
    try {
      await api.unlinkTelegram();
      toast("Telegram unlinked");
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast("Copied");
    } catch {
      toast("Couldn't copy; select the text instead", "error");
    }
  }

  const left = $derived.by(() => {
    const c = linkCode;
    return c ? Math.max(0, Math.round((new Date(c.expires_at).getTime() - now) / 1000)) : 0;
  });
  const leftText = $derived(`${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`);
</script>

{#if status}
  <div class="card stack">
    <div class="row wrap">
      <h2 class="spacer">Telegram</h2>
      {#if status.enabled && !status.link}
        <button class="small primary" onclick={startLink}>Link Telegram</button>
      {/if}
    </div>
    <p class="muted small">
      Chat with your assistant, approve tool calls with buttons, and receive reminders directly in Telegram.
    </p>
    {#if !status.enabled}
      <p class="small muted">Telegram bot is off. An admin can set it up under Admin → Server.</p>
    {:else if status.link}
      <div class="row wrap">
        <div class="spacer">
          <strong>{status.link.label}</strong>
          {#if status.link.username}<span class="muted small"> @{status.link.username}</span>{/if}
          {#if status.link.last_seen_at}
            <div class="muted small">Last active {fmtRelative(status.link.last_seen_at)}</div>
          {/if}
        </div>
        <button class="small danger" onclick={unlink}>Unlink</button>
      </div>
      <label class="check">
        <input
          type="checkbox"
          checked={status.link.notify_reminders}
          onchange={(e) => toggleReminders(e.currentTarget.checked)}
        />
        Send calendar &amp; task reminders to Telegram
      </label>
    {/if}
  </div>
{/if}

<Dialog bind:open title="Link Telegram">
  {#if linkCode}
    <div class="stack">
      <p class="small muted">
        Open your bot in Telegram and send the command below (code expires in <strong>{leftText}</strong>):
      </p>
      {#if linkCode.deep_link}
        <div>
          <a class="btn primary" href={linkCode.deep_link} target="_blank" rel="noopener">Open in Telegram</a>
        </div>
      {/if}
      <div class="row wrap">
        <code class="spacer code">/link {linkCode.code}</code>
        <button type="button" class="small" onclick={() => copy(`/link ${linkCode!.code}`)}>Copy</button>
      </div>
      <p class="small muted">This dialog will close automatically once Telegram is linked.</p>
    </div>
  {/if}
</Dialog>

<style>
  .code { word-break: break-all; }
  a.btn { display: inline-flex; align-items: center; text-decoration: none; padding: 0.45rem 0.85rem; border-radius: var(--radius-sm); }
</style>
