<script lang="ts">
  import {
    ACCENT_SWATCHES,
    THEMES,
    basePalette,
    type CornerStyle,
    type Density,
    type FontChoice,
    type FontSize,
    type ThemeId,
    type ThemePreset,
  } from "../../lib/theme";
  import { resetTheme, themePrefs, updateTheme } from "../../lib/theme.svelte";

  const FONTS: [FontChoice, string][] = [
    ["mono", "Monospace (TUI)"],
    ["sans", "System sans"],
  ];

  const FONT_SIZES: [FontSize, string][] = [
    ["sm", "Small"],
    ["md", "Medium"],
    ["lg", "Large"],
  ];

  const CORNERS: [CornerStyle, string][] = [
    ["sharp", "Sharp (0px)"],
    ["subtle", "Subtle"],
    ["rounded", "Rounded"],
  ];

  const DENSITIES: [Density, string][] = [
    ["compact", "Compact"],
    ["comfortable", "Comfortable"],
  ];

  function osPrefersLight(): boolean {
    return typeof window !== "undefined" && (window.matchMedia?.("(prefers-color-scheme: light)").matches ?? false);
  }

  function swatchPalette(preset: ThemePreset) {
    return preset.palette ?? basePalette("system", osPrefersLight());
  }

  function swatchPaletteById(id: ThemeId) {
    return basePalette(id, osPrefersLight());
  }

  function schemeLabel(preset: ThemePreset): string {
    if (!preset.palette) return "auto";
    return preset.palette.scheme;
  }

  const activeAccentHex = $derived(themePrefs.accent ?? swatchPaletteById(themePrefs.theme).accent);
</script>

<div class="stack">
  <section class="card stack">
    <h2>Theme</h2>
    <p class="small muted">Changes apply immediately and are saved on this device.</p>
    <div class="theme-grid">
      {#each THEMES.map((preset) => ({ preset, p: swatchPalette(preset), active: themePrefs.theme === preset.id })) as { preset, p, active } (preset.id)}
        <button
          type="button"
          class={["theme-card", active && "active"]}
          aria-pressed={active}
          onclick={() => updateTheme({ theme: preset.id })}
        >
          <div
            class="mini"
            style:background={p.bg}
            style:border-color={p.border}
            style:color={p.text}
          >
            <div class="mini-bar" style:background={p.surface} style:border-bottom-color={p.border}>
              <span class="mini-title" style:color={p.accent}>t-org</span>
              <span class="mini-dots">
                <i style:background={p.ok}></i>
                <i style:background={p.warn}></i>
                <i style:background={p.danger}></i>
              </span>
            </div>
            <div class="mini-body">
              <div class="mini-line"><span style:color={p.accent}>$</span> <span>ready</span></div>
              <div class="mini-muted" style:color={p.muted}>// {preset.id}</div>
            </div>
          </div>
          <div class="theme-meta">
            <strong>{preset.name}</strong>
            <span class="badge small-tag">{schemeLabel(preset)}</span>
          </div>
          <div class="small muted theme-desc">{preset.description}</div>
        </button>
      {/each}
    </div>
  </section>

  <section class="card stack">
    <h2>Typography &amp; Layout</h2>
    <div class="grid2">
      <div class="field">
        <span class="field-label">Font family</span>
        <div class="seg-row" role="group" aria-label="Font family">
          {#each FONTS as [id, label] (id)}
            <button
              type="button"
              class={["small", themePrefs.font === id && "on"]}
              aria-pressed={themePrefs.font === id}
              onclick={() => updateTheme({ font: id })}
            >{label}</button>
          {/each}
        </div>
      </div>

      <div class="field">
        <span class="field-label">Font size</span>
        <div class="seg-row" role="group" aria-label="Font size">
          {#each FONT_SIZES as [id, label] (id)}
            <button
              type="button"
              class={["small", themePrefs.fontSize === id && "on"]}
              aria-pressed={themePrefs.fontSize === id}
              onclick={() => updateTheme({ fontSize: id })}
            >{label}</button>
          {/each}
        </div>
      </div>

      <div class="field">
        <span class="field-label">Corners</span>
        <div class="seg-row" role="group" aria-label="Corners">
          {#each CORNERS as [id, label] (id)}
            <button
              type="button"
              class={["small", themePrefs.radius === id && "on"]}
              aria-pressed={themePrefs.radius === id}
              onclick={() => updateTheme({ radius: id })}
            >{label}</button>
          {/each}
        </div>
      </div>

      <div class="field">
        <span class="field-label">Density</span>
        <div class="seg-row" role="group" aria-label="Density">
          {#each DENSITIES as [id, label] (id)}
            <button
              type="button"
              class={["small", themePrefs.density === id && "on"]}
              aria-pressed={themePrefs.density === id}
              onclick={() => updateTheme({ density: id })}
            >{label}</button>
          {/each}
        </div>
      </div>
    </div>
  </section>

  <section class="card stack">
    <h2>Accent &amp; TUI Chrome</h2>
    <div class="field">
      <span class="field-label">Accent color</span>
      <div class="row wrap">
        <input
          type="color"
          aria-label="Custom accent color"
          value={activeAccentHex}
          oninput={(e) => updateTheme({ accent: e.currentTarget.value })}
        />
        <code class="hex">{activeAccentHex}</code>
        {#each ACCENT_SWATCHES as sw (sw.hex)}
          <button
            type="button"
            class={["swatch", themePrefs.accent === sw.hex.toLowerCase() && "active"]}
            style:background={sw.hex}
            title={sw.name}
            aria-label={`Use ${sw.name} accent`}
            aria-pressed={themePrefs.accent === sw.hex.toLowerCase()}
            onclick={() => updateTheme({ accent: sw.hex })}
          ></button>
        {/each}
        {#if themePrefs.accent !== null}
          <button type="button" class="small" onclick={() => updateTheme({ accent: null })}>Theme default</button>
        {/if}
      </div>
    </div>

    <hr />

    <label class="check">
      <input
        type="checkbox"
        checked={themePrefs.tuiChrome}
        onchange={(e) => updateTheme({ tuiChrome: e.currentTarget.checked })}
      />
      <span>TUI chrome (flat borders, bracketed badges, uppercase headings, prompt markers)</span>
    </label>

    <label class="check">
      <input
        type="checkbox"
        checked={themePrefs.scanlines}
        onchange={(e) => updateTheme({ scanlines: e.currentTarget.checked })}
      />
      <span>Subtle CRT scanlines</span>
    </label>
  </section>

  <section class="card stack">
    <div class="row wrap">
      <h2 class="spacer preview-head">Preview</h2>
      <button type="button" class="small" onclick={resetTheme}>Reset to defaults</button>
    </div>
    <div class="preview-box stack">
      <div class="row wrap">
        <span class="badge ok">done</span>
        <span class="badge warn">needs your OK</span>
        <span class="badge danger">failed</span>
        <span class="badge accent">model</span>
      </div>
      <div class="preview-msg">
        <code>$ t-org status --local</code>
        <span class="muted"> — ready on terminal</span>
      </div>
      <div class="row wrap">
        <button type="button" class="primary small">Primary</button>
        <button type="button" class="small">Secondary</button>
        <button type="button" class="danger small">Danger</button>
        <input class="preview-input" type="text" value="sample command input" readonly aria-label="Preview input" />
      </div>
    </div>
  </section>
</div>

<style>
  .theme-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(175px, 1fr));
    gap: 0.65rem;
  }
  .theme-card {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 0.45rem;
    padding: 0.55rem;
    text-align: left;
    white-space: normal;
    min-height: 0;
  }
  .theme-card.active {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .mini {
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    overflow: hidden;
    font-family: var(--mono);
    font-size: 0.72rem;
    line-height: 1.3;
  }
  .mini-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0.22rem 0.4rem;
    border-bottom: 1px solid transparent;
  }
  .mini-title { font-weight: 700; }
  .mini-dots { display: flex; gap: 3px; }
  .mini-dots i { display: inline-block; width: 6px; height: 6px; border-radius: var(--radius-pill); }
  .mini-body { padding: 0.4rem; display: flex; flex-direction: column; gap: 0.12rem; }
  .mini-line { font-weight: 600; }
  .mini-muted { font-size: 0.68rem; }
  .theme-meta { display: flex; align-items: center; justify-content: space-between; gap: 0.35rem; }
  .theme-desc { line-height: 1.25; }
  .small-tag { font-size: 0.68rem; }

  .field { display: flex; flex-direction: column; gap: 0.4rem; }
  .field-label { font-size: 0.85rem; color: var(--muted); font-weight: 500; }
  .seg-row { display: flex; flex-wrap: wrap; gap: 0.35rem; }
  .seg-row button.on {
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
    font-weight: 600;
  }

  .hex { color: var(--muted); }
  .swatch {
    width: 26px;
    height: 26px;
    min-height: 26px;
    min-width: 26px;
    padding: 0;
    border-radius: var(--radius-sm);
    border: 2px solid var(--border);
  }
  .swatch.active {
    border-color: var(--text);
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  .preview-head { margin: 0; }
  .preview-box {
    border: 1px dashed var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg);
    padding: 0.85rem;
  }
  .preview-msg {
    border-left: 3px solid var(--accent);
    background: var(--accent-soft);
    padding: 0.45rem 0.65rem;
    font-size: 0.9rem;
  }
  .preview-input { width: auto; flex: 1; min-width: 160px; }
</style>
