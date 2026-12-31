<script lang="ts">
  // Route-based tabs: each tab is a link to `${base}/${id}` (first tab = base).
  let { base, tabs, current }: { base: string; tabs: [string, string][]; current: string } = $props();
</script>

<nav class="tabs" aria-label="Sections">
  {#each tabs as [id, label], i (id)}
    <a href={"#" + base + (i === 0 ? "" : `/${id}`)} class={[current === id && "active"]} aria-current={current === id ? "page" : undefined}>{label}</a>
  {/each}
</nav>

<style>
  .tabs { display: flex; gap: 0.25rem; border-bottom: 1px solid var(--border); margin-bottom: 1.25rem; overflow-x: auto; }
  a { padding: 0.5rem 0.8rem; color: var(--muted); text-decoration: none; border-bottom: 2px solid transparent; white-space: nowrap; }
  a:hover { color: var(--text); }
  a.active { color: var(--accent); border-bottom-color: var(--accent); font-weight: 600; }
  :global(html[data-tui="1"]) a { font-family: var(--mono); text-transform: uppercase; font-size: 0.85rem; letter-spacing: 0.04em; }
</style>
