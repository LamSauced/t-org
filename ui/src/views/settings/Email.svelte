<script lang="ts">
  import { api } from "../../lib/api";
  import { humanSize } from "../../lib/attachments";
  import { fail, toast } from "../../lib/state.svelte";
  import { fmtRelative } from "../../lib/time";
  import type { EmailAccount, EmailAccountInput, EmailBatch } from "../../lib/types";

  // Common providers; all need an app password (not the normal one) when 2-step sign-in is on.
  const PRESETS: { name: string; host: string; port: number; security: EmailAccountInput["security"]; note: string }[] = [
    { name: "Gmail", host: "smtp.gmail.com", port: 465, security: "tls", note: "Gmail needs an app password (Google Account → Security; requires 2-Step Verification), not your normal password." },
    { name: "Fastmail", host: "smtp.fastmail.com", port: 465, security: "tls", note: "Fastmail needs an app password with SMTP access (Fastmail settings → Privacy & Security)." },
    { name: "iCloud", host: "smtp.mail.me.com", port: 587, security: "starttls", note: "iCloud needs an app-specific password (Apple Account → Sign-In and Security); the username is your full iCloud address." },
    { name: "Yahoo", host: "smtp.mail.yahoo.com", port: 465, security: "tls", note: "Yahoo needs an app password (Yahoo account → Account security)." },
  ];

  let account: EmailAccount | null = $state(null);
  let loaded = $state(false);
  let editing = $state(false);
  let busy = $state(false);
  let f = $state(blank());
  let note = $state("");
  let batches: EmailBatch[] = $state([]);

  function blank() {
    return { from_address: "", from_name: "", smtp_host: "", smtp_port: 465, security: "tls" as EmailAccountInput["security"], username: "", password: "" };
  }

  async function load() {
    try {
      [account, batches] = await Promise.all([api.emailAccount(), api.emailBatches()]);
      editing = !account;
      if (account) {
        f = {
          from_address: account.from_address,
          from_name: account.from_name ?? "",
          smtp_host: account.smtp_host,
          smtp_port: account.smtp_port,
          security: account.security,
          username: account.username === account.from_address ? "" : account.username,
          password: "",
        };
      }
    } catch (e) {
      fail(e);
    } finally {
      loaded = true;
    }
  }
  $effect(() => {
    load();
  });

  function preset(p: (typeof PRESETS)[number]) {
    f.smtp_host = p.host;
    f.smtp_port = p.port;
    f.security = p.security;
    note = p.note;
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    try {
      account = await api.setEmailAccount({
        from_address: f.from_address,
        from_name: f.from_name || undefined,
        smtp_host: f.smtp_host,
        smtp_port: Number(f.smtp_port) || undefined,
        security: f.security,
        username: f.username || undefined,
        password: f.password || undefined,
      });
      f.password = "";
      editing = false;
      toast("Signed in to your mail server. The assistant can now send email for you (after you approve).");
    } catch (err) {
      fail(err);
    } finally {
      busy = false;
    }
  }

  async function test() {
    busy = true;
    try {
      await api.testEmail();
      toast(`Test email sent to ${account?.from_address}`);
    } catch (e) {
      fail(e);
    } finally {
      busy = false;
    }
  }

  async function remove() {
    if (!confirm("Remove the email account? Drafts that weren't sent are discarded.")) return;
    try {
      await api.deleteEmailAccount();
      account = null;
      f = blank();
      editing = true;
      batches = await api.emailBatches();
    } catch (e) {
      fail(e);
    }
  }

  async function discard(b: EmailBatch) {
    try {
      await api.discardEmailBatch(b.id);
      batches = await api.emailBatches();
    } catch (e) {
      fail(e);
    }
  }

  const statusBadge: Record<EmailBatch["status"], string> = { draft: "warn", sending: "", sent: "ok", partial: "warn", failed: "danger", discarded: "" };
</script>

<div class="card stack">
  <h2>Email</h2>
  <p class="muted small">
    Let the assistant send email from your mailbox. It drafts first and shows you the whole batch; nothing is sent until you approve it in the chat.
  </p>
  {#if !loaded}
    <p class="muted">Loading…</p>
  {:else if account && !editing}
    <p>
      Sending as <strong>{account.from_name ? `${account.from_name} <${account.from_address}>` : account.from_address}</strong>
      <span class="muted small">via {account.smtp_host}:{account.smtp_port} ({account.security})</span>
    </p>
    <div class="row wrap">
      <button onclick={test} disabled={busy}>Send me a test email</button>
      <button onclick={() => (editing = true)}>Change</button>
      <button class="danger" onclick={remove}>Remove</button>
    </div>
  {:else}
    <form class="stack" onsubmit={save}>
      <div class="row wrap presets">
        <span class="small muted">Provider:</span>
        {#each PRESETS as p (p.name)}<button type="button" class="small" onclick={() => preset(p)}>{p.name}</button>{/each}
      </div>
      {#if note}<p class="small">{note}</p>{/if}
      <div class="grid2">
        <label><span>Your email address</span><input type="email" bind:value={f.from_address} required autocomplete="email" /></label>
        <label><span>Name <span class="muted">(shown to recipients)</span></span><input bind:value={f.from_name} placeholder="Ana Example" /></label>
      </div>
      <div class="grid-smtp">
        <label><span>SMTP server</span><input bind:value={f.smtp_host} placeholder="smtp.example.com" required autocapitalize="none" /></label>
        <label><span>Port</span><input type="number" bind:value={f.smtp_port} min="1" max="65535" /></label>
        <label>
          <span>Security</span>
          <select bind:value={f.security}>
            <option value="tls">TLS (port 465)</option>
            <option value="starttls">STARTTLS (port 587)</option>
            <option value="none">None</option>
          </select>
        </label>
      </div>
      {#if f.security === "none"}<p class="small danger-text">Without TLS your password and messages travel unencrypted. Only for a mail server on your own network.</p>{/if}
      <div class="grid2">
        <label><span>Username <span class="muted">(if not your address)</span></span><input bind:value={f.username} autocomplete="off" autocapitalize="none" /></label>
        <label>
          <span>Password {account?.has_password ? "(leave empty to keep)" : "(app password)"}</span>
          <input type="password" bind:value={f.password} autocomplete="off" required={!account?.has_password} />
        </label>
      </div>
      <p class="muted small">t-org signs in once to check these settings. The password is stored encrypted.</p>
      <div class="row">
        <button class="primary" type="submit" disabled={busy}>{busy ? "Checking…" : "Save"}</button>
        {#if account}<button type="button" onclick={() => (editing = false)}>Cancel</button>{/if}
      </div>
    </form>
  {/if}
</div>

{#if batches.length}
  <div class="card stack">
    <h2>Recent batches</h2>
    <ul class="list">
      {#each batches as b (b.id)}
        <li>
          <details>
            <summary class="row wrap">
              <span class={["badge", statusBadge[b.status]]}>{b.status}</span>
              <span class="spacer">
                {b.messages.length} email{b.messages.length === 1 ? "" : "s"}: {b.messages.map((m) => m.subject).filter((s, i, a) => a.indexOf(s) === i).slice(0, 2).join(", ")}
                <span class="muted small">· {fmtRelative(b.sent_at ?? b.created_at)}</span>
              </span>
              {#if b.status === "draft"}<button class="small" onclick={() => discard(b)}>Discard</button>{/if}
            </summary>
            <ol class="msgs">
              {#each b.messages as m, i (i)}
                <li>
                  <div class="small">
                    <strong>To {m.to.join(", ")}</strong>{#if m.cc?.length} · cc {m.cc.join(", ")}{/if} — {m.subject}
                    {#if b.results?.[i]}{#if b.results[i].ok}<span class="badge ok">sent</span>{:else}<span class="badge danger" title={b.results[i].error}>failed</span>{/if}{/if}
                  </div>
                  <pre class="body">{m.body}</pre>
                  {#if m.attachments?.length}
                    <div class="small muted">Attached: {m.attachments.map((a) => `${a.filename} (${humanSize(a.size)})`).join(", ")}</div>
                  {/if}
                  {#if b.results?.[i] && !b.results[i].ok}<div class="small danger-text">{b.results[i].error}</div>{/if}
                </li>
              {/each}
            </ol>
          </details>
        </li>
      {/each}
    </ul>
  </div>
{/if}


<p class="muted small">Files you attach in chat are under <a href="#/settings/files">Settings → Files</a>.</p>

<style>
  .grid-smtp { display: grid; grid-template-columns: 1fr 6rem 11rem; gap: 0.75rem; }
  .presets { gap: 0.4rem; align-items: center; }
  summary { cursor: pointer; list-style: none; }
  summary::-webkit-details-marker { display: none; }
  .msgs { padding-left: 1.4rem; margin: 0.5rem 0 0; display: flex; flex-direction: column; gap: 0.5rem; }
  .body { margin: 0.25rem 0 0; white-space: pre-wrap; font-family: inherit; font-size: 0.85rem; color: var(--muted); max-height: 160px; overflow: auto; }
  @media (max-width: 600px) {
    .grid-smtp { grid-template-columns: 1fr 1fr; }
  }
</style>
