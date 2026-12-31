<script lang="ts">
  import type { Snippet } from "svelte";
  import Icon from "./Icon.svelte";

  // Native <dialog>: focus trapping, Esc and backdrop handled by the browser.
  let {
    open = $bindable(false),
    title,
    children,
    footer,
    wide = false,
  }: { open?: boolean; title: string; children: Snippet; footer?: Snippet; wide?: boolean } = $props();

  let el: HTMLDialogElement | undefined = $state();

  $effect(() => {
    if (!el) return;
    if (open && !el.open) el.showModal();
    if (!open && el.open) el.close();
  });
</script>

<dialog
  bind:this={el}
  aria-label={title}
  class={[wide && "wide"]}
  onclose={() => (open = false)}
  onclick={(e) => {
    if (e.target === el) open = false;
  }}
>
  {#if open}
    <div class="inner">
      <header>
        <h2>{title}</h2>
        <button class="ghost icon" onclick={() => (open = false)} aria-label="Close"><Icon name="x" /></button>
      </header>
      <div class="body">{@render children()}</div>
      {#if footer}<footer>{@render footer()}</footer>{/if}
    </div>
  {/if}
</dialog>

<style>
  dialog {
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    color: var(--text);
    padding: 0;
    width: min(520px, calc(100vw - 1.5rem));
    max-height: calc(100dvh - 2rem);
    box-shadow: var(--shadow);
  }
  dialog.wide { width: min(760px, calc(100vw - 1.5rem)); }
  dialog::backdrop { background: rgb(0 0 0 / 40%); }
  .inner { display: flex; flex-direction: column; max-height: calc(100dvh - 2rem); }
  header { display: flex; align-items: center; padding: 0.75rem 0.75rem 0.5rem 1rem; }
  :global(html[data-tui="1"]) header { border-bottom: 1px solid var(--border); padding-bottom: 0.6rem; }
  header h2 { flex: 1; margin: 0; }
  .body { padding: 0.5rem 1rem 1rem; overflow-y: auto; }
  footer { display: flex; gap: 0.5rem; justify-content: flex-end; padding: 0.75rem 1rem; border-top: 1px solid var(--border); flex-wrap: wrap; }
</style>
