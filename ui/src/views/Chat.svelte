<script lang="ts">
  import { tick } from "svelte";
  import Dialog from "../components/Dialog.svelte";
  import Icon from "../components/Icon.svelte";
  import MessageView from "../components/MessageView.svelte";
  import { api, ApiError } from "../lib/api";
  import { fileMarker, humanSize } from "../lib/attachments";
  import { notify } from "../lib/notify";
  import { readSse } from "../lib/sse";
  import { fail, navigate, router } from "../lib/state.svelte";
  import { fmtRelative } from "../lib/time";
  import type { AgentEvent, ApprovalRequest, ChatMessage, Conversation, ModelInfo, ProviderProfile, StoredFile } from "../lib/types";

  let conversations: Conversation[] = $state([]);
  let messages: ChatMessage[] = $state([]);
  let title = $state("");
  let loading = $state(false);

  // The reply being generated.
  let busy = $state(false);
  let liveText = $state("");
  let liveReasoning = $state("");
  let liveTools: string[] = $state([]);
  // Tool calls waiting for the user's OK, by call id.
  let approvals: Map<string, ApprovalRequest> = $state(new Map());
  let error = $state("");
  let abort: AbortController | null = null;

  let input = $state("");
  // Files uploaded for the next message.
  let pending: StoredFile[] = $state([]);
  let pendingThumbs: Record<string, string> = $state({});
  let uploading = $state(false);
  let picker: HTMLInputElement | undefined = $state();

  // Per-conversation model picker.
  let providers: ProviderProfile[] = $state([]);
  let convProviderId: string | null = $state(null);
  let convModel: string | null = $state(null);
  let modelOpen = $state(false);
  let pickProviderId = $state("");
  let pickModel = $state("");
  let pickModels: ModelInfo[] = $state([]);
  let pickModelsLoading = $state(false);

  const isImgFile = (f: StoredFile) =>
    f.content_type.startsWith("image/") || /\.(png|jpe?g|gif|webp)$/i.test(f.filename);

  $effect(() => {
    const imgs = pending.filter(isImgFile);
    if (!imgs.length) {
      pendingThumbs = {};
      return;
    }
    let alive = true;
    const created: string[] = [];
    for (const f of imgs) {
      api
        .fileBlob(f.id)
        .then((blob) => {
          if (!alive) return;
          const url = URL.createObjectURL(blob);
          created.push(url);
          pendingThumbs = { ...pendingThumbs, [f.id]: url };
        })
        .catch(() => {});
    }
    return () => {
      alive = false;
      for (const u of created) URL.revokeObjectURL(u);
    };
  });

  async function attach(list: FileList | null) {
    if (!list?.length) return;
    uploading = true;
    try {
      for (const f of Array.from(list)) pending = [...pending, await api.uploadFile(f)];
    } catch (e) {
      fail(e);
    } finally {
      uploading = false;
      if (picker) picker.value = "";
    }
  }
  let scroller: HTMLElement | undefined = $state();
  let textarea: HTMLTextAreaElement | undefined = $state();

  // "/chat/<id>", "/chat/new" (empty thread, needed on phones) or "/chat".
  const segment = $derived(router.route.path.split("/")[2] ?? null);
  const currentId = $derived(segment && segment !== "new" ? segment : null);
  // Set while send() creates a conversation, so the route change doesn't reload it mid-stream.
  let justCreated: string | null = null;

  // Tool results by call id, so each call card can show its result.
  const results = $derived(new Map(messages.filter((m) => m.role === "tool" && m.tool_call_id).map((m) => [m.tool_call_id!, m])));
  const visible = $derived(messages.filter((m) => m.role === "user" || m.role === "assistant"));
  const model = $derived(
    [...messages].reverse().find((m) => m.role === "assistant" && m.meta?.model)?.meta?.model as string | undefined,
  );

  async function loadList() {
    try {
      conversations = await api.conversations();
    } catch (e) {
      fail(e);
    }
  }

  async function open(id: string | null) {
    if (id && id === justCreated) {
      justCreated = null;
      return;
    }
    abort?.abort();
    resetLive();
    error = "";
    if (!id) {
      messages = [];
      title = "";
      convProviderId = null;
      convModel = null;
      return;
    }
    loading = true;
    try {
      const c = await api.conversation(id);
      messages = c.messages;
      title = c.title;
      convProviderId = c.provider_id ?? null;
      convModel = c.model ?? null;
      approvals = new Map(c.pending_approvals.map((a) => [a.call_id, a]));
      if (c.active) followRunning(id);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) navigate("/chat");
      else fail(e);
    } finally {
      loading = false;
      scrollDown(true);
    }
  }

  $effect(() => {
    loadList();
    api.providers().then((p) => (providers = p)).catch(() => {});
  });

  async function openModelPicker() {
    pickProviderId = convProviderId ?? "";
    pickModel = convModel ?? "";
    pickModels = [];
    modelOpen = true;
    if (pickProviderId) await loadPickModels(pickProviderId);
  }

  async function loadPickModels(pid: string) {
    if (!pid) {
      pickModels = [];
      return;
    }
    pickModelsLoading = true;
    try {
      pickModels = await api.models(pid);
    } catch {
      pickModels = [];
    } finally {
      pickModelsLoading = false;
    }
  }

  async function applyModelPicker(e: SubmitEvent) {
    e.preventDefault();
    const provider_id = pickProviderId || null;
    const model = pickModel.trim() || null;
    if (currentId) {
      try {
        const c = await api.updateConversation(currentId, { provider_id, model });
        convProviderId = c.provider_id ?? null;
        convModel = c.model ?? null;
        modelOpen = false;
      } catch (err) {
        fail(err);
      }
    } else {
      convProviderId = provider_id;
      convModel = model;
      modelOpen = false;
    }
  }

  const activeModelLabel = $derived.by(() => {
    if (convModel) return convModel;
    if (convProviderId) return providers.find((p) => p.id === convProviderId)?.default_model ?? providers.find((p) => p.id === convProviderId)?.name ?? "Custom";
    return model ?? "Model";
  });
  $effect(() => {
    open(currentId);
  });

  function resetLive() {
    busy = false;
    liveText = "";
    liveReasoning = "";
    liveTools = [];
    approvals = new Map();
  }

  /** A reply is still being generated server-side (e.g. after a reload): poll until done. */
  async function followRunning(id: string) {
    busy = true;
    while (currentId === id) {
      await new Promise((r) => setTimeout(r, 1500));
      try {
        const c = await api.conversation(id);
        messages = c.messages;
        approvals = new Map(c.pending_approvals.map((a) => [a.call_id, a]));
        if (!c.active) break;
      } catch {
        break;
      }
    }
    if (currentId === id) resetLive();
    scrollDown();
  }

  async function scrollDown(force = false) {
    await tick();
    if (!scroller) return;
    const near = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 160;
    if (force || near) scroller.scrollTop = scroller.scrollHeight;
  }

  function onEvent(ev: AgentEvent) {
    switch (ev.type) {
      case "text":
        liveText += ev.text;
        break;
      case "reasoning":
        liveReasoning += ev.text;
        break;
      case "tool_call_started":
        liveTools = [...liveTools, ev.name];
        break;
      case "approval_required": {
        const { type: _, ...req } = ev;
        approvals = new Map(approvals).set(req.call_id, req);
        if (document.hidden || !document.hasFocus()) notify("t-org needs your OK", req.title, `approval:${req.call_id}`);
        break;
      }
      case "approval_resolved": {
        const next = new Map(approvals);
        next.delete(ev.call_id);
        approvals = next;
        break;
      }
      case "message":
        messages = [...messages, ev.message];
        // A stored assistant step replaces what was streamed for it.
        if (ev.message.role === "assistant") {
          liveText = "";
          liveReasoning = "";
          liveTools = [];
        }
        break;
      case "error":
        error = ev.message;
        break;
      case "done":
        break;
    }
    scrollDown();
  }

  async function send() {
    const typed = input.trim();
    if ((!typed && !pending.length) || busy || uploading) return;
    const files = pending;
    const text = [typed, files.map(fileMarker).join("\n")].filter(Boolean).join("\n\n");
    let id = currentId;
    error = "";
    // Busy from the first keypress: a second Enter while a new conversation is
    // being created must not start another one.
    busy = true;
    try {
      if (!id) {
        const opts =
          convProviderId || convModel
            ? { ...(convProviderId ? { provider_id: convProviderId } : {}), ...(convModel ? { model: convModel } : {}) }
            : undefined;
        const c = await api.createConversation(opts);
        id = c.id;
        conversations = [c, ...conversations];
        justCreated = id;
        title = c.title;
        navigate(`/chat/${id}`);
        await tick();
      }
      input = "";
      pending = [];
      resizeInput();
      abort = new AbortController();
      const resp = await api.sendMessage(id, text, abort.signal);
      await readSse<AgentEvent>(resp, onEvent, abort.signal);
    } catch (e) {
      if (!(e instanceof DOMException && e.name === "AbortError")) {
        error = e instanceof Error ? e.message : String(e);
        if (!messages.some((m) => m.role === "user" && m.content === text)) {
          input = typed;
          pending = files;
        }
      }
    } finally {
      resetLive();
      abort = null;
      // The server titles a new conversation from its first message.
      await loadList();
      const c = conversations.find((x) => x.id === id);
      if (c && id === currentId) title = c.title;
    }
  }

  async function decide(callId: string, approve: boolean, remember = false) {
    if (!currentId) return;
    try {
      await api.decideToolCall(currentId, callId, approve, remember);
      const next = new Map(approvals);
      next.delete(callId);
      approvals = next;
    } catch (e) {
      // 404: already answered elsewhere or expired.
      if (e instanceof ApiError && e.status === 404) {
        const next = new Map(approvals);
        next.delete(callId);
        approvals = next;
      } else fail(e);
    }
  }

  async function stop() {
    if (!currentId) return;
    try {
      await api.cancel(currentId);
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 404)) fail(e);
    }
  }

  async function rename() {
    if (!currentId) return;
    const t = prompt("Rename conversation", title);
    if (!t?.trim()) return;
    try {
      const c = await api.renameConversation(currentId, t);
      title = c.title;
      loadList();
    } catch (e) {
      fail(e);
    }
  }

  async function remove() {
    if (!currentId || !confirm("Delete this conversation?")) return;
    try {
      await api.deleteConversation(currentId);
      conversations = conversations.filter((c) => c.id !== currentId);
      navigate("/chat");
    } catch (e) {
      fail(e);
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      send();
    }
  }

  function resizeInput() {
    if (!textarea) return;
    textarea.style.height = "auto";
    textarea.style.height = Math.min(textarea.scrollHeight, 200) + "px";
  }

  const liveMessage = $derived<ChatMessage>({
    id: "live",
    role: "assistant",
    content: liveText,
    reasoning: liveReasoning || undefined,
    created_at: "",
  });
</script>

<div class={["chat", segment && "has-thread"]}>
  <aside class="list">
    <div class="list-head">
      <h2>Chats</h2>
      <button class="primary small" onclick={() => navigate("/chat/new")}><Icon name="plus" size={16} />New</button>
    </div>
    <ul>
      {#each conversations as c (c.id)}
        <li>
          <a href={`#/chat/${c.id}`} class={[c.id === currentId && "active"]}>
            <span class="t">{c.title}</span>
            <span class="muted small">{fmtRelative(c.updated_at)}</span>
          </a>
        </li>
      {:else}
        <li class="muted small pad">No conversations yet.</li>
      {/each}
    </ul>
  </aside>

  <section class="thread">
    <header>
      <button class="ghost icon back" onclick={() => navigate("/chat")} aria-label="All chats"><Icon name="left" /></button>
      <div class="title">
        <strong>{currentId ? title : "New chat"}</strong>
        {#if providers.length}
          <button
            type="button"
            class={["badge model-btn", (convProviderId || convModel) && "accent"]}
            onclick={openModelPicker}
            title="Choose model for this conversation"
          >
            {activeModelLabel}
          </button>
        {:else if model}
          <span class="badge">{model}</span>
        {/if}
      </div>
      {#if currentId}
        <button class="ghost icon" onclick={rename} title="Rename" aria-label="Rename"><Icon name="edit" size={18} /></button>
        <button class="ghost icon" onclick={remove} title="Delete" aria-label="Delete"><Icon name="trash" size={18} /></button>
      {/if}
    </header>

    <div class="scroll" bind:this={scroller}>
      <div class="inner">
        {#if loading}
          <p class="muted">Loading…</p>
        {:else if !visible.length && !busy}
          <div class="hello">
            <h1>What can I help with?</h1>
            <p class="muted">Ask about your schedule, add events and tasks, or save notes.</p>
          </div>
        {/if}
        {#each visible as m (m.id)}
          <MessageView message={m} {results} {approvals} ondecide={decide} />
        {/each}
        {#if busy}
          {#if liveText || liveReasoning}
            <MessageView message={liveMessage} {results} {approvals} ondecide={decide} streaming />
          {/if}
          {#each liveTools as name, i (i)}
            <div class="pending-tool"><Icon name="tool" size={15} /> {name.replace(/_/g, " ")}…</div>
          {/each}
          {#if !liveText && !liveTools.length}<div class="typing" aria-label="Working"><span></span><span></span><span></span></div>{/if}
        {/if}
        {#if error}
          <div class="err" role="alert">
            {error}
            {#if /no model configured|provider/i.test(error)}<a href="#/settings/models">Set up a model</a>{/if}
          </div>
        {/if}
      </div>
    </div>

    {#if pending.length || uploading}
      <div class="pending">
        {#each pending as f (f.id)}
          <span class="chip">
            {#if pendingThumbs[f.id]}
              <img class="pending-thumb" src={pendingThumbs[f.id]} alt={f.filename} />
            {:else}
              <Icon name="paperclip" size={14} />
            {/if}
            {f.filename} <span class="muted">{humanSize(f.size)}</span>
            <button type="button" class="ghost icon tiny" aria-label={`Remove ${f.filename}`} onclick={() => (pending = pending.filter((p) => p.id !== f.id))}><Icon name="x" size={12} /></button>
          </span>
        {/each}
        {#if uploading}<span class="muted small">Uploading…</span>{/if}
      </div>
    {/if}
    <form
      class="composer"
      onsubmit={(e) => {
        e.preventDefault();
        send();
      }}
    >
      <input type="file" multiple hidden bind:this={picker} onchange={(e) => attach(e.currentTarget.files)} />
      <button type="button" class="ghost icon attach" onclick={() => picker?.click()} disabled={uploading} aria-label="Attach files" title="Attach files">
        <Icon name="paperclip" />
      </button>
      <textarea
        bind:this={textarea}
        bind:value={input}
        oninput={resizeInput}
        onkeydown={onKey}
        rows="1"
        placeholder="Message t-org"
        aria-label="Message"
      ></textarea>
      {#if busy}
        <button type="button" class="icon" onclick={stop} aria-label="Stop" title="Stop"><Icon name="stop" /></button>
      {:else}
        <button type="submit" class="primary icon" disabled={(!input.trim() && !pending.length) || uploading} aria-label="Send" title="Send"><Icon name="send" /></button>
      {/if}
    </form>
  </section>
</div>

<Dialog bind:open={modelOpen} title="Model for this chat">
  <form id="conv-model-form" class="stack" onsubmit={applyModelPicker}>
    <label>
      <span>Provider</span>
      <select
        bind:value={pickProviderId}
        onchange={() => {
          pickModel = "";
          loadPickModels(pickProviderId);
        }}
      >
        <option value="">Default (from Settings → Assistant)</option>
        {#each providers as p (p.id)}
          <option value={p.id}>{p.name} ({p.scope})</option>
        {/each}
      </select>
    </label>
    <label>
      <span>Model {pickModelsLoading ? "(loading…)" : "(optional)"}</span>
      <input bind:value={pickModel} list="conv-model-list" placeholder="Provider default" autocomplete="off" />
      <datalist id="conv-model-list">
        {#each pickModels as m (m.id)}
          <option value={m.id}></option>
        {/each}
      </datalist>
    </label>
  </form>
  {#snippet footer()}
    <button type="button" onclick={() => (modelOpen = false)}>Cancel</button>
    <button class="primary" type="submit" form="conv-model-form">Apply</button>
  {/snippet}
</Dialog>

<style>
  .chat { display: grid; grid-template-columns: 270px 1fr; height: 100%; }
  .list { border-right: 1px solid var(--border); display: flex; flex-direction: column; min-height: 0; background: var(--surface); }
  .list-head { display: flex; align-items: center; justify-content: space-between; padding: 0.85rem 0.85rem 0.5rem; }
  .list-head h2 { margin: 0; }
  ul { list-style: none; margin: 0; padding: 0 0.5rem 0.5rem; overflow-y: auto; }
  li a {
    display: flex;
    flex-direction: column;
    padding: 0.5rem 0.6rem;
    border-radius: var(--radius-sm);
    color: var(--text);
    text-decoration: none;
  }
  li a:hover { background: var(--surface-2); }
  li a.active { background: var(--accent-soft); }
  .t { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pad { padding: 0.5rem 0.6rem; }

  .thread { display: flex; flex-direction: column; min-width: 0; min-height: 0; }
  header { display: flex; align-items: center; gap: 0.25rem; padding: 0.5rem 0.75rem; border-bottom: 1px solid var(--border); min-height: 52px; }
  .title { flex: 1; display: flex; align-items: center; gap: 0.5rem; min-width: 0; }
  .title strong { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .back { display: none; }
  .scroll { flex: 1; overflow-y: auto; }
  .inner { max-width: 800px; margin: 0 auto; padding: 1.25rem 1rem; }
  .hello { text-align: center; padding: 15vh 1rem 0; }
  .pending-tool { color: var(--muted); font-size: 0.88rem; display: flex; gap: 0.4rem; align-items: center; margin: 0 0 0.5rem; }
  .err { background: color-mix(in srgb, var(--danger) 12%, transparent); color: var(--danger); padding: 0.6rem 0.8rem; border-radius: var(--radius-sm); display: flex; gap: 0.75rem; flex-wrap: wrap; }
  .typing { display: flex; gap: 4px; padding: 0.5rem 0; }
  .typing span { width: 7px; height: 7px; border-radius: var(--radius-pill); background: var(--accent); animation: blink 1.2s infinite ease-in-out; }
  .typing span:nth-child(2) { animation-delay: 0.15s; }
  .typing span:nth-child(3) { animation-delay: 0.3s; }
  @keyframes blink { 0%, 80%, 100% { opacity: 0.25; } 40% { opacity: 1; } }

  .composer {
    display: flex;
    gap: 0.5rem;
    align-items: flex-end;
    max-width: 800px;
    width: 100%;
    margin: 0 auto;
    padding: 0.5rem 1rem 1rem;
  }
  .pending { display: flex; flex-wrap: wrap; gap: 0.4rem; max-width: 800px; width: 100%; margin: 0 auto; padding: 0.25rem 1rem 0; }
  .chip { display: inline-flex; align-items: center; gap: 0.3rem; background: var(--surface-2); border: 1px solid var(--border); border-radius: var(--radius-pill); padding: 0.15rem 0.3rem 0.15rem 0.6rem; font-size: 0.85rem; }
  .pending-thumb { width: 28px; height: 28px; object-fit: cover; border-radius: var(--radius-sm); }
  .model-btn { cursor: pointer; border: 1px solid var(--border); }
  .model-btn:hover { background: var(--surface-2); }
  .chip .tiny { width: 22px; height: 22px; border-radius: var(--radius-sm); padding: 0; }
  .composer textarea { min-height: 42px; max-height: 200px; resize: none; border-radius: var(--radius); padding: 0.55rem 0.85rem; }
  .composer button { border-radius: var(--radius-sm); width: 42px; height: 42px; flex-shrink: 0; }

  @media (max-width: 899px) {
    .chat { grid-template-columns: 1fr; }
    .chat.has-thread .list { display: none; }
    .chat:not(.has-thread) .thread { display: none; }
    .chat:not(.has-thread) .list { border-right: 0; }
    .back { display: inline-flex; }
  }
</style>
