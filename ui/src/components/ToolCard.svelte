<script lang="ts">
  import type { ChatMessage, ToolCall } from "../lib/types";
  import Icon from "./Icon.svelte";

  // A tool call the model made, with its result once available.
  let { call, result }: { call: ToolCall; result: ChatMessage | undefined } = $props();

  const ok = $derived(result ? (result.meta as { ok?: boolean } | undefined)?.ok !== false : undefined);

  function pretty(text: string): string {
    try {
      return JSON.stringify(JSON.parse(text), null, 2);
    } catch {
      return text;
    }
  }
</script>

<details class={["tool", ok === false && "failed"]}>
  <summary>
    <Icon name="tool" size={15} />
    <span class="name">{call.name.replace(/_/g, " ")}</span>
    {#if result === undefined}<span class="badge">running…</span>{:else if ok}<span class="badge ok">done</span>{:else}<span class="badge danger">failed</span>{/if}
  </summary>
  <div class="io">
    <div class="label">Input</div>
    <pre>{pretty(call.arguments)}</pre>
    {#if result}
      <div class="label">Result</div>
      <pre>{pretty(result.content)}</pre>
    {/if}
  </div>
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
  summary { cursor: pointer; list-style: none; display: flex; align-items: center; gap: 0.4rem; padding: 0.35rem 0.6rem; color: var(--muted); }
  summary::-webkit-details-marker { display: none; }
  .name { color: var(--text); text-transform: capitalize; }
  .io { padding: 0 0.6rem 0.6rem; }
  .label { font-size: 0.75rem; color: var(--muted); margin: 0.4rem 0 0.2rem; }
  pre { margin: 0; max-height: 220px; overflow: auto; white-space: pre-wrap; }
</style>
