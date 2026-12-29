<script lang="ts">
  import type { ApprovalRequest, ChatMessage, ToolCall } from "../lib/types";
  import Icon from "./Icon.svelte";

  // A tool call the model made, with its result once available, and the
  // approve/deny prompt while it waits for the user.
  let {
    call,
    result,
    approval,
    ondecide,
  }: {
    call: ToolCall;
    result: ChatMessage | undefined;
    approval?: ApprovalRequest;
    ondecide?: (callId: string, approve: boolean, remember?: boolean) => void;
  } = $props();

  const meta = $derived((result?.meta ?? {}) as { ok?: boolean; approval?: string; title?: string });
  const ok = $derived(result ? meta.ok !== false : undefined);
  let busy = $state(false);

  function pretty(text: string): string {
    try {
      return JSON.stringify(JSON.parse(text), null, 2);
    } catch {
      return text;
    }
  }

  function decide(approve: boolean, remember = false) {
    busy = true;
    ondecide?.(call.id, approve, remember);
  }
</script>

<details class={["tool", ok === false && "failed", approval && "pending"]} open={!!approval}>
  <summary>
    <Icon name="tool" size={15} />
    <span class="name">{approval?.title ?? meta.title ?? call.name.replace(/_/g, " ")}</span>
    {#if approval}<span class="badge warn">needs your OK</span>
    {:else if result === undefined}<span class="badge">running…</span>
    {:else if meta.approval === "denied"}<span class="badge">declined</span>
    {:else if meta.approval === "timed_out"}<span class="badge">not approved in time</span>
    {:else if ok}<span class="badge ok">done</span>
    {:else}<span class="badge danger">failed</span>{/if}
  </summary>
  <div class="io">
    <div class="label">Input</div>
    <pre>{pretty(call.arguments)}</pre>
    {#if result}
      <div class="label">Result</div>
      <pre>{pretty(result.content)}</pre>
    {/if}
  </div>
  {#if approval}
    <div class="ask">
      <p class="small">The assistant wants to run this. Allow it?</p>
      <div class="row wrap">
        <button class="primary small" disabled={busy} onclick={() => decide(true)}>Allow</button>
        <button class="small" disabled={busy} onclick={() => decide(true, true)} title="Allow now and stop asking for this tool (change it in Settings → Tools)">Always allow</button>
        <button class="small danger" disabled={busy} onclick={() => decide(false)}>Deny</button>
      </div>
    </div>
  {/if}
</details>

<style>
  .tool {
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
    font-size: 0.88rem;
    align-self: flex-start;
    max-width: 100%;
  }
  .tool.failed { border-color: color-mix(in srgb, var(--danger) 45%, var(--border)); }
  .tool.pending { border-color: var(--warn); box-shadow: 0 0 0 1px color-mix(in srgb, var(--warn) 40%, transparent); }
  summary { cursor: pointer; list-style: none; display: flex; align-items: center; gap: 0.4rem; padding: 0.35rem 0.6rem; color: var(--muted); }
  summary::-webkit-details-marker { display: none; }
  .name { color: var(--text); }
  .io { padding: 0 0.6rem 0.6rem; }
  .label { font-size: 0.75rem; color: var(--muted); margin: 0.4rem 0 0.2rem; }
  pre { margin: 0; max-height: 220px; overflow: auto; white-space: pre-wrap; }
  .ask { border-top: 1px solid var(--border); padding: 0.5rem 0.6rem 0.6rem; display: flex; flex-direction: column; gap: 0.4rem; }
  .ask p { margin: 0; }
</style>
