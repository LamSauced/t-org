// @vitest-environment node
import { describe, expect, it } from "vitest";
import { SseParser } from "./sse";
import { addDays, addMonths, startOfWeek, weekday, partsIn, localInput } from "./time";

describe("SseParser", () => {
  it("parses events split across chunks, CRLF, comments and multi-line data", () => {
    const p = new SseParser();
    const raw = 'data: {"a":1}\r\n\r\n: keep-alive\n\ndata: x\ndata: y\n\nevent: e\ndata: {"b":"é"}\n\n';
    const got: string[] = [];
    for (const ch of raw) got.push(...p.push(ch));
    expect(got).toEqual(['{"a":1}', "x\ny", '{"b":"é"}']);
  });
});

describe("time", () => {
  it("does calendar arithmetic without zone shifts", () => {
    expect(addDays("2026-03-28", 2)).toBe("2026-03-30");
    expect(addDays("2024-02-28", 1)).toBe("2024-02-29");
    expect(addMonths("2026-12-15", 1)).toBe("2027-01-01");
    expect(weekday("2026-01-05")).toBe(1); // Monday
    expect(startOfWeek("2026-01-08")).toBe("2026-01-05");
    expect(startOfWeek("2026-01-08", 0)).toBe("2026-01-04");
  });
  it("renders instants in a given zone", () => {
    expect(partsIn("2026-01-05T17:00:00Z", "America/Los_Angeles")).toEqual({ date: "2026-01-05", hour: 9, minute: 0 });
    expect(partsIn("2026-01-05T17:00:00Z", "Asia/Tokyo")).toEqual({ date: "2026-01-06", hour: 2, minute: 0 });
    expect(localInput("2026-07-01T07:30:00Z", "Europe/Berlin")).toBe("2026-07-01T09:30");
  });
});

import { civilAdd, civilDiff, splitWhen } from "./time";
describe("wall-clock math", () => {
  it("adds and diffs across month ends", () => {
    expect(civilAdd("2026-01-31T23:30", 45)).toBe("2026-02-01T00:15");
    expect(civilDiff("2026-03-01T09:00", "2026-03-03T10:30")).toBe(2 * 1440 + 90);
    expect(splitWhen("2026-01-05T09:00:00[Asia/Tokyo]")).toEqual({ civil: "2026-01-05T09:00:00", zone: "Asia/Tokyo" });
  });
});

import { formatLines, parseLines } from "./kv";
describe("key/value lines", () => {
  it("parses headers and env vars, keeping separators inside values", () => {
    expect(parseLines("Authorization: Bearer a:b\n\n bad line\nX-Y:1", ":")).toEqual({ Authorization: "Bearer a:b", "X-Y": "1" });
    expect(parseLines("KEY=a=b\n=nokey", "=")).toEqual({ KEY: "a=b" });
    expect(formatLines({ A: "1" }, ":")).toBe("A: 1");
  });
});

import { fileMarker, splitAttachments } from "./attachments";
describe("chat attachments", () => {
  it("round-trips file markers in message text", () => {
    const f = { id: "01a2c47b-7fa7-740a-a72e-cdbadc973877", filename: 'report "final".pdf', content_type: "application/pdf", size: 2048, created_at: "" };
    const text = `Please email this to Ana.\n\n${fileMarker(f)}`;
    const r = splitAttachments(text);
    expect(r.text).toBe("Please email this to Ana.");
    expect(r.files).toEqual([{ id: f.id, name: "report final.pdf", size: 2048, content_type: "application/pdf" }]);
    expect(splitAttachments("no files here")).toEqual({ text: "no files here", files: [] });
  });
});

import { pairDigest, pairRequest, parsePairing, newDeviceKey } from "./pairing";
import { schnorr } from "@noble/curves/secp256k1.js";
import { bytesToHex, hexToBytes } from "@noble/hashes/utils.js";

describe("pairing", () => {
  it("matches the server's digest (vector from crates/core/src/remote/tests.rs)", () => {
    expect(bytesToHex(pairDigest("ab".repeat(32), "code123", "cd".repeat(32), "Pixel 8"))).toBe(
      "c4d6f4cc55d810484b1caad2f7a35c7898b29888776ec8c063ce154428243512",
    );
  });
  it("parses links and signs requests", () => {
    const payload = { v: 1, s: "ab".repeat(32), c: "code123", r: ["wss://relay.one"], n: "Home" };
    const b64 = btoa(JSON.stringify(payload)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
    const p = parsePairing(`https://me.github.io/t-org/#pair=${b64}`);
    expect(p).toEqual(payload);
    expect(parsePairing(b64)).toEqual(payload);
    expect(() => parsePairing("https://x/#pair=bm9wZQ")).toThrow();
    const d = newDeviceKey();
    const req = pairRequest(p, d, "Pixel 8");
    expect(schnorr.verify(hexToBytes(req.signature), pairDigest(p.s, p.c, d.public, "Pixel 8"), hexToBytes(d.public))).toBe(true);
  });
});

import { DEFAULT_THEME_PREFS, THEMES, buildCssVars, contrastFg, resolvePalette, sanitizePrefs } from "./theme";

describe("theme", () => {
  it("sanitizes stored preferences and rejects invalid values", () => {
    expect(sanitizePrefs(null)).toEqual(DEFAULT_THEME_PREFS);
    expect(
      sanitizePrefs({
        theme: "unknown",
        accent: "red",
        font: "comic",
        fontSize: "xl",
        radius: "huge",
        density: "airy",
        tuiChrome: "yes",
        scanlines: true,
      }),
    ).toEqual({
      ...DEFAULT_THEME_PREFS,
      scanlines: true,
    });
    expect(sanitizePrefs({ theme: "amber", accent: "#AABBCC", font: "sans" })).toEqual({
      ...DEFAULT_THEME_PREFS,
      theme: "amber",
      accent: "#aabbcc",
      font: "sans",
    });
  });

  it("picks readable foreground colors for custom accents", () => {
    expect(contrastFg("#39ff88")).toBe("#0b0e12");
    expect(contrastFg("#ffb02e")).toBe("#0b0e12");
    expect(contrastFg("#1d6f42")).toBe("#ffffff");
    expect(contrastFg("#2f3c7e")).toBe("#ffffff");
  });

  it("resolves system theme and applies custom accent overrides", () => {
    expect(THEMES.some((t) => t.id === "system")).toBe(true);
    const light = resolvePalette({ ...DEFAULT_THEME_PREFS, theme: "system" }, true);
    const dark = resolvePalette({ ...DEFAULT_THEME_PREFS, theme: "system" }, false);
    expect(light.scheme).toBe("light");
    expect(dark.scheme).toBe("dark");
    const overridden = resolvePalette({ ...DEFAULT_THEME_PREFS, theme: "terminal", accent: "#ffb02e" }, false);
    expect(overridden.accent).toBe("#ffb02e");
    expect(overridden.accentFg).toBe("#0b0e12");
    expect(overridden.accentSoft).toContain("#ffb02e");
  });

  it("builds CSS variables for TUI sharp/mono and rounded/sans presets", () => {
    const tui = buildCssVars(DEFAULT_THEME_PREFS, false);
    expect(tui["--font"]).toBe("var(--mono)");
    expect(tui["--radius"]).toBe("0px");
    expect(tui["--radius-pill"]).toBe("0px");
    expect(tui["--ctrl-h"]).toBe("34px");
    expect(tui["--shadow"]).toBe("none");

    const soft = buildCssVars(
      {
        ...DEFAULT_THEME_PREFS,
        theme: "paper",
        font: "sans",
        fontSize: "lg",
        radius: "rounded",
        density: "comfortable",
        tuiChrome: false,
      },
      true,
    );
    expect(soft["--font"]).toBe("var(--sans)");
    expect(soft["--font-size"]).toBe("15.5px");
    expect(soft["--radius"]).toBe("10px");
    expect(soft["--radius-pill"]).toBe("999px");
    expect(soft["--ctrl-h"]).toBe("40px");
    expect(soft["--shadow"]).not.toBe("none");
  });
});
