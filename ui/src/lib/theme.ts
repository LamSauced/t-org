export type ThemeId =
  | "terminal"
  | "phosphor"
  | "amber"
  | "tokyo-night"
  | "gruvbox"
  | "nord"
  | "catppuccin"
  | "paper"
  | "system";

export type FontChoice = "mono" | "sans";
export type FontSize = "sm" | "md" | "lg";
export type CornerStyle = "sharp" | "subtle" | "rounded";
export type Density = "compact" | "comfortable";

export interface ThemePalette {
  bg: string;
  surface: string;
  surface2: string;
  border: string;
  borderStrong: string;
  text: string;
  muted: string;
  accent: string;
  accentFg: string;
  accentSoft: string;
  danger: string;
  ok: string;
  warn: string;
  scheme: "dark" | "light";
}

export interface ThemePreset {
  id: ThemeId;
  name: string;
  description: string;
  palette: Omit<ThemePalette, "accentSoft"> | null;
}

export interface ThemePrefs {
  theme: ThemeId;
  accent: string | null;
  font: FontChoice;
  fontSize: FontSize;
  radius: CornerStyle;
  density: Density;
  tuiChrome: boolean;
  scanlines: boolean;
}

export const STORAGE_KEY = "t-org.theme.v1";

export const DEFAULT_THEME_PREFS: ThemePrefs = {
  theme: "terminal",
  accent: null,
  font: "mono",
  fontSize: "md",
  radius: "sharp",
  density: "compact",
  tuiChrome: true,
  scanlines: false,
};

export const MONO_STACK =
  '"JetBrains Mono", "Fira Code", "IBM Plex Mono", "Cascadia Mono", ui-monospace, "SF Mono", Menlo, Consolas, monospace';
export const SANS_STACK = 'system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", sans-serif';

const DEFAULT_PALETTE: Omit<ThemePalette, "accentSoft"> = {
  bg: "#0d1014",
  surface: "#13171d",
  surface2: "#1a2029",
  border: "#27303d",
  borderStrong: "#3a4759",
  text: "#dce3ec",
  muted: "#7d8a9c",
  accent: "#3dd68c",
  accentFg: "#08130d",
  danger: "#f06a6a",
  ok: "#3dd68c",
  warn: "#e5b554",
  scheme: "dark",
};

export const THEMES: readonly ThemePreset[] = [
  {
    id: "terminal",
    name: "Terminal",
    description: "Crisp slate & mint",
    palette: DEFAULT_PALETTE,
  },
  {
    id: "phosphor",
    name: "Phosphor",
    description: "Classic green CRT",
    palette: {
      bg: "#080d0a",
      surface: "#0d1410",
      surface2: "#131e18",
      border: "#1f3528",
      borderStrong: "#2f533e",
      text: "#b8f2c8",
      muted: "#5d8f6d",
      accent: "#39ff88",
      accentFg: "#05140a",
      danger: "#ff6b6b",
      ok: "#39ff88",
      warn: "#d9c855",
      scheme: "dark",
    },
  },
  {
    id: "amber",
    name: "Amber CRT",
    description: "Warm monochrome amber",
    palette: {
      bg: "#100d08",
      surface: "#17120b",
      surface2: "#211a10",
      border: "#3a2d1b",
      borderStrong: "#574429",
      text: "#f5d8a8",
      muted: "#9b815b",
      accent: "#ffb02e",
      accentFg: "#140d04",
      danger: "#f06449",
      ok: "#98c379",
      warn: "#ffb02e",
      scheme: "dark",
    },
  },
  {
    id: "tokyo-night",
    name: "Tokyo Night",
    description: "Indigo dusk & blue",
    palette: {
      bg: "#1a1b26",
      surface: "#1f2335",
      surface2: "#292e42",
      border: "#3b4261",
      borderStrong: "#545c7e",
      text: "#c0caf5",
      muted: "#737aa2",
      accent: "#7aa2f7",
      accentFg: "#15161e",
      danger: "#f7768e",
      ok: "#9ece6a",
      warn: "#e0af68",
      scheme: "dark",
    },
  },
  {
    id: "gruvbox",
    name: "Gruvbox",
    description: "Retro warm charcoal",
    palette: {
      bg: "#1d2021",
      surface: "#282828",
      surface2: "#32302f",
      border: "#504945",
      borderStrong: "#665c54",
      text: "#ebdbb2",
      muted: "#a89984",
      accent: "#fe8019",
      accentFg: "#1d2021",
      danger: "#fb4934",
      ok: "#b8bb26",
      warn: "#fabd2f",
      scheme: "dark",
    },
  },
  {
    id: "nord",
    name: "Nord",
    description: "Arctic blue-grey",
    palette: {
      bg: "#242933",
      surface: "#2e3440",
      surface2: "#3b4252",
      border: "#4c566a",
      borderStrong: "#616e88",
      text: "#eceff4",
      muted: "#9aa5b8",
      accent: "#88c0d0",
      accentFg: "#1e232b",
      danger: "#bf616a",
      ok: "#a3be8c",
      warn: "#ebcb8b",
      scheme: "dark",
    },
  },
  {
    id: "catppuccin",
    name: "Catppuccin",
    description: "Mocha & lavender",
    palette: {
      bg: "#181825",
      surface: "#1e1e2e",
      surface2: "#28283d",
      border: "#45475a",
      borderStrong: "#585b70",
      text: "#cdd6f4",
      muted: "#9399b2",
      accent: "#cba6f7",
      accentFg: "#11111b",
      danger: "#f38ba8",
      ok: "#a6e3a1",
      warn: "#f9e2af",
      scheme: "dark",
    },
  },
  {
    id: "paper",
    name: "Paper",
    description: "Light ink & forest",
    palette: {
      bg: "#f4f2ec",
      surface: "#fbfaf7",
      surface2: "#eae6dc",
      border: "#cec8ba",
      borderStrong: "#a8a090",
      text: "#1c1b18",
      muted: "#666258",
      accent: "#1d6f42",
      accentFg: "#fbfaf7",
      danger: "#b9382c",
      ok: "#1d6f42",
      warn: "#a36a14",
      scheme: "light",
    },
  },
  {
    id: "system",
    name: "System",
    description: "Follows OS light/dark",
    palette: null,
  },
];

export const ACCENT_SWATCHES: readonly { name: string; hex: string }[] = [
  { name: "Mint", hex: "#3dd68c" },
  { name: "Phosphor", hex: "#39ff88" },
  { name: "Cyan", hex: "#4cc9f0" },
  { name: "Blue", hex: "#7aa2f7" },
  { name: "Lavender", hex: "#cba6f7" },
  { name: "Amber", hex: "#ffb02e" },
  { name: "Orange", hex: "#fe8019" },
  { name: "Rose", hex: "#f7768e" },
];

const THEME_IDS = new Set<string>(THEMES.map((t) => t.id));
const FONTS = new Set<FontChoice>(["mono", "sans"]);
const FONT_SIZES = new Set<FontSize>(["sm", "md", "lg"]);
const RADII = new Set<CornerStyle>(["sharp", "subtle", "rounded"]);
const DENSITIES = new Set<Density>(["compact", "comfortable"]);

const HEX_RE = /^#[0-9a-fA-F]{6}$/;

export function isHexColor(v: string): boolean {
  return HEX_RE.test(v);
}

function srgbToLinear(c: number): number {
  const s = c / 255;
  return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
}

export function contrastFg(hex: string): "#0b0e12" | "#ffffff" {
  if (!isHexColor(hex)) return "#ffffff";
  const r = parseInt(hex.slice(1, 3), 16);
  const g = parseInt(hex.slice(3, 5), 16);
  const b = parseInt(hex.slice(5, 7), 16);
  const lum = 0.2126 * srgbToLinear(r) + 0.7152 * srgbToLinear(g) + 0.0722 * srgbToLinear(b);
  return lum > 0.42 ? "#0b0e12" : "#ffffff";
}

export function sanitizePrefs(raw: unknown): ThemePrefs {
  if (!raw || typeof raw !== "object") return { ...DEFAULT_THEME_PREFS };
  const r = raw as Record<string, unknown>;
  const theme = typeof r.theme === "string" && THEME_IDS.has(r.theme) ? (r.theme as ThemeId) : DEFAULT_THEME_PREFS.theme;
  const accent = typeof r.accent === "string" && isHexColor(r.accent) ? r.accent.toLowerCase() : null;
  const font = typeof r.font === "string" && FONTS.has(r.font as FontChoice) ? (r.font as FontChoice) : DEFAULT_THEME_PREFS.font;
  const fontSize =
    typeof r.fontSize === "string" && FONT_SIZES.has(r.fontSize as FontSize) ? (r.fontSize as FontSize) : DEFAULT_THEME_PREFS.fontSize;
  const radius = typeof r.radius === "string" && RADII.has(r.radius as CornerStyle) ? (r.radius as CornerStyle) : DEFAULT_THEME_PREFS.radius;
  const density = typeof r.density === "string" && DENSITIES.has(r.density as Density) ? (r.density as Density) : DEFAULT_THEME_PREFS.density;
  const tuiChrome = typeof r.tuiChrome === "boolean" ? r.tuiChrome : DEFAULT_THEME_PREFS.tuiChrome;
  const scanlines = typeof r.scanlines === "boolean" ? r.scanlines : DEFAULT_THEME_PREFS.scanlines;
  return { theme, accent, font, fontSize, radius, density, tuiChrome, scanlines };
}

export function basePalette(id: ThemeId, prefersLight: boolean): Omit<ThemePalette, "accentSoft"> {
  const effectiveId: ThemeId = id === "system" ? (prefersLight ? "paper" : "terminal") : id;
  const preset = THEMES.find((t) => t.id === effectiveId);
  return preset?.palette ?? DEFAULT_PALETTE;
}

export function resolvePalette(prefs: ThemePrefs, prefersLight: boolean): ThemePalette {
  const base = basePalette(prefs.theme, prefersLight);
  const hasOverride = prefs.accent !== null && isHexColor(prefs.accent);
  const accent = hasOverride ? prefs.accent! : base.accent;
  const accentFg = hasOverride ? contrastFg(accent) : base.accentFg;
  const accentSoft = `color-mix(in srgb, ${accent} 16%, transparent)`;
  return { ...base, accent, accentFg, accentSoft };
}

const FONT_SIZE_MAP: Record<FontSize, string> = {
  sm: "13px",
  md: "14px",
  lg: "15.5px",
};

const RADIUS_MAP: Record<CornerStyle, { radius: string; radiusSm: string; radiusPill: string }> = {
  sharp: { radius: "0px", radiusSm: "0px", radiusPill: "0px" },
  subtle: { radius: "4px", radiusSm: "3px", radiusPill: "3px" },
  rounded: { radius: "10px", radiusSm: "6px", radiusPill: "999px" },
};

const DENSITY_MAP: Record<Density, { ctrlH: string; cardPad: string; pagePad: string }> = {
  compact: { ctrlH: "34px", cardPad: "0.85rem", pagePad: "1rem" },
  comfortable: { ctrlH: "40px", cardPad: "1.15rem", pagePad: "1.35rem" },
};

export function buildCssVars(prefs: ThemePrefs, prefersLight: boolean): Record<string, string> {
  const p = resolvePalette(prefs, prefersLight);
  const rad = RADIUS_MAP[prefs.radius];
  const den = DENSITY_MAP[prefs.density];
  const shadow = prefs.tuiChrome
    ? "none"
    : p.scheme === "dark"
      ? "0 1px 2px rgb(0 0 0 / 40%), 0 4px 16px rgb(0 0 0 / 30%)"
      : "0 1px 2px rgb(0 0 0 / 6%), 0 4px 16px rgb(0 0 0 / 6%)";

  return {
    "--bg": p.bg,
    "--surface": p.surface,
    "--surface-2": p.surface2,
    "--border": p.border,
    "--border-strong": p.borderStrong,
    "--text": p.text,
    "--muted": p.muted,
    "--accent": p.accent,
    "--accent-fg": p.accentFg,
    "--accent-soft": p.accentSoft,
    "--danger": p.danger,
    "--ok": p.ok,
    "--warn": p.warn,
    "--mono": MONO_STACK,
    "--sans": SANS_STACK,
    "--font": prefs.font === "mono" ? "var(--mono)" : "var(--sans)",
    "--font-size": FONT_SIZE_MAP[prefs.fontSize],
    "--radius": rad.radius,
    "--radius-sm": rad.radiusSm,
    "--radius-pill": rad.radiusPill,
    "--ctrl-h": den.ctrlH,
    "--card-pad": den.cardPad,
    "--page-pad": den.pagePad,
    "--shadow": shadow,
  };
}
