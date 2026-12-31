<script lang="ts">
  import { dismissToast, toasts } from "../lib/state.svelte";
  import Icon from "./Icon.svelte";
</script>

<div class="toasts" aria-live="polite">
  {#each toasts.list as t (t.id)}
    <div class="toast {t.kind}" role={t.kind === "error" ? "alert" : "status"}>
      {#if t.kind === "reminder"}<Icon name="bell" size={18} />{/if}
      <span>{t.text}</span>
      <button class="ghost icon small" onclick={() => dismissToast(t.id)} aria-label="Dismiss"><Icon name="x" size={16} /></button>
    </div>
  {/each}
</div>

<style>
  .toasts {
    position: fixed;
    right: 1rem;
    bottom: calc(1rem + env(safe-area-inset-bottom));
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    z-index: 50;
    max-width: min(420px, calc(100vw - 2rem));
  }
  @media (max-width: 899px) {
    .toasts { bottom: calc(70px + env(safe-area-inset-bottom)); left: 1rem; right: 1rem; max-width: none; }
  }
  .toast {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    padding: 0.55rem 0.4rem 0.55rem 0.85rem;
    border-radius: var(--radius);
    border: 1px solid var(--border-strong);
    background: var(--text);
    color: var(--bg);
    box-shadow: var(--shadow);
    font-size: 0.92rem;
  }
  .toast span { flex: 1; }
  .toast.error { background: var(--danger); color: #fff; }
  .toast.reminder { background: var(--accent); color: var(--accent-fg); }
  .toast button { color: inherit; }
</style>
