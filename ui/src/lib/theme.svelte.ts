import {
  DEFAULT_THEME_PREFS,
  STORAGE_KEY,
  buildCssVars,
  resolvePalette,
  sanitizePrefs,
  type ThemePrefs,
} from "./theme";

function loadPrefs(): ThemePrefs {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_THEME_PREFS };
    return sanitizePrefs(JSON.parse(raw));
  } catch {
    return { ...DEFAULT_THEME_PREFS };
  }
}

export const themePrefs = $state<ThemePrefs>(loadPrefs());

let mediaBound = false;

export function applyTheme(prefs: ThemePrefs = themePrefs): void {
  if (typeof document === "undefined") return;
  const prefersLight = typeof window !== "undefined" && (window.matchMedia?.("(prefers-color-scheme: light)").matches ?? false);
  const palette = resolvePalette(prefs, prefersLight);
  const vars = buildCssVars(prefs, prefersLight);
  const root = document.documentElement;
  for (const [k, v] of Object.entries(vars)) {
    root.style.setProperty(k, v);
  }
  root.style.colorScheme = palette.scheme;
  root.dataset.theme = prefs.theme;
  root.dataset.scheme = palette.scheme;
  root.dataset.tui = prefs.tuiChrome ? "1" : "0";
  root.dataset.density = prefs.density;
  root.dataset.radius = prefs.radius;
  root.dataset.scanlines = prefs.scanlines ? "1" : "0";

  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute("content", palette.bg);
}

export function initTheme(): void {
  applyTheme(themePrefs);
  if (mediaBound || typeof window === "undefined" || !window.matchMedia) return;
  mediaBound = true;
  const mq = window.matchMedia("(prefers-color-scheme: light)");
  mq.addEventListener("change", () => {
    if (themePrefs.theme === "system") applyTheme(themePrefs);
  });
}

export function updateTheme(patch: Partial<ThemePrefs>): void {
  const next = sanitizePrefs({ ...themePrefs, ...patch });
  Object.assign(themePrefs, next);
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // Ignore storage errors (private mode / quota).
  }
  applyTheme(themePrefs);
}

export function resetTheme(): void {
  updateTheme(DEFAULT_THEME_PREFS);
}
