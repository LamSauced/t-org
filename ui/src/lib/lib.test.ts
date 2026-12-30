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
    expect(r.files).toEqual([{ id: f.id, name: "report final.pdf", size: 2048 }]);
    expect(splitAttachments("no files here")).toEqual({ text: "no files here", files: [] });
  });
});
