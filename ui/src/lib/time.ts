// Date/time helpers. Everything is shown in the user's time zone (from chat
// settings, else the browser's). Plain calendar dates are handled as
// "YYYY-MM-DD" strings with UTC arithmetic so no time zone can shift them.

export const browserTz = (): string => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";

export type YMD = string; // "YYYY-MM-DD"

const pad = (n: number) => String(n).padStart(2, "0");

export function ymd(y: number, m: number, d: number): YMD {
  return `${y}-${pad(m)}-${pad(d)}`;
}

export function parseYmd(s: YMD): { y: number; m: number; d: number } {
  const [y, m, d] = s.split("-").map(Number);
  return { y: y!, m: m!, d: d! };
}

export function addDays(s: YMD, n: number): YMD {
  const { y, m, d } = parseYmd(s);
  const t = new Date(Date.UTC(y, m - 1, d + n));
  return ymd(t.getUTCFullYear(), t.getUTCMonth() + 1, t.getUTCDate());
}

export function addMonths(s: YMD, n: number): YMD {
  const { y, m } = parseYmd(s);
  const t = new Date(Date.UTC(y, m - 1 + n, 1));
  return ymd(t.getUTCFullYear(), t.getUTCMonth() + 1, 1);
}

/** 0 = Sunday … 6 = Saturday. */
export function weekday(s: YMD): number {
  const { y, m, d } = parseYmd(s);
  return new Date(Date.UTC(y, m - 1, d)).getUTCDay();
}

export function startOfWeek(s: YMD, firstDay = 1): YMD {
  return addDays(s, -((weekday(s) - firstDay + 7) % 7));
}

/** Wall-clock parts of an instant in `tz`. */
export function partsIn(iso: string | Date, tz: string) {
  const date = typeof iso === "string" ? new Date(iso) : iso;
  const f = new Intl.DateTimeFormat("en-CA", {
    timeZone: tz,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
  const p = Object.fromEntries(f.formatToParts(date).map((x) => [x.type, x.value]));
  return { date: `${p.year}-${p.month}-${p.day}` as YMD, hour: Number(p.hour), minute: Number(p.minute) };
}

export function todayIn(tz: string): YMD {
  return partsIn(new Date(), tz).date;
}

/** `YYYY-MM-DDTHH:MM` for an instant in `tz` (value for <input type="datetime-local">). */
export function localInput(iso: string, tz: string): string {
  const p = partsIn(iso, tz);
  return `${p.date}T${pad(p.hour)}:${pad(p.minute)}`;
}

/** The date part of a canonical calendar value ("2026-01-05..." → "2026-01-05"). */
export const datePart = (when: string): YMD => when.slice(0, 10);

export const isAllDayValue = (when: string) => when.length === 10;

export function fmtTime(iso: string, tz: string): string {
  return new Intl.DateTimeFormat(undefined, { timeZone: tz, hour: "numeric", minute: "2-digit" }).format(new Date(iso));
}

export function fmtDate(d: YMD, opts: Intl.DateTimeFormatOptions = { weekday: "short", month: "short", day: "numeric" }): string {
  const { y, m, d: day } = parseYmd(d);
  return new Intl.DateTimeFormat(undefined, { ...opts, timeZone: "UTC" }).format(new Date(Date.UTC(y, m - 1, day)));
}

export function fmtDateTime(iso: string, tz: string): string {
  return new Intl.DateTimeFormat(undefined, { timeZone: tz, dateStyle: "medium", timeStyle: "short" }).format(new Date(iso));
}

export function fmtRelative(iso: string): string {
  const diff = (Date.now() - new Date(iso).getTime()) / 1000;
  const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });
  if (Math.abs(diff) < 60) return rtf.format(-Math.round(diff), "second");
  if (Math.abs(diff) < 3600) return rtf.format(-Math.round(diff / 60), "minute");
  if (Math.abs(diff) < 86400) return rtf.format(-Math.round(diff / 3600), "hour");
  return rtf.format(-Math.round(diff / 86400), "day");
}

/** Minutes between two instants. */
export function minutesBetween(a: string, b: string): number {
  return Math.round((new Date(b).getTime() - new Date(a).getTime()) / 60000);
}

/** Add minutes to a wall-clock "YYYY-MM-DDTHH:MM[:SS]" value (no zone involved). */
export function civilAdd(civil: string, minutes: number): string {
  const [d, t = "00:00"] = civil.split("T");
  const { y, m, d: day } = parseYmd(d!);
  const [hh = 0, mm = 0] = t.split(":").map(Number);
  const x = new Date(Date.UTC(y, m - 1, day, hh, mm + minutes));
  return `${ymd(x.getUTCFullYear(), x.getUTCMonth() + 1, x.getUTCDate())}T${pad(x.getUTCHours())}:${pad(x.getUTCMinutes())}`;
}

/** Minutes between two wall-clock values. */
export function civilDiff(a: string, b: string): number {
  const ms = (c: string) => {
    const [d, t = "00:00"] = c.split("T");
    const { y, m, d: day } = parseYmd(d!);
    const [hh = 0, mm = 0] = t.split(":").map(Number);
    return Date.UTC(y, m - 1, day, hh, mm);
  };
  return Math.round((ms(b) - ms(a)) / 60000);
}

/** Split a canonical value into wall-clock part and zone ("…[Europe/Berlin]"). */
export function splitWhen(when: string): { civil: string; zone: string | null } {
  const i = when.indexOf("[");
  return i < 0 ? { civil: when, zone: null } : { civil: when.slice(0, i), zone: when.slice(i + 1, -1) };
}
