// Files attached to a chat message travel as marker lines in the message text,
// so the assistant sees their ids (to attach them to emails) and the UI can
// show them as chips.

import type { StoredFile } from "./types";

export interface FileRef {
  id: string;
  name: string;
  size: number;
  content_type?: string;
}

const MARKER = /^\[attached file "(.+?)" file_id=([0-9a-f-]{36}) size=(\d+) type=(\S+)\]$/gm;

export const fileMarker = (f: StoredFile): string =>
  `[attached file "${f.filename.replace(/"/g, "")}" file_id=${f.id} size=${f.size} type=${f.content_type}]`;

/** Message text without the marker lines, and the files they named. */
export function splitAttachments(text: string): { text: string; files: FileRef[] } {
  const files: FileRef[] = [];
  const rest = text.replace(MARKER, (_, name: string, id: string, size: string, content_type: string) => {
    files.push({ id, name, size: Number(size), content_type });
    return "";
  });
  return { text: rest.trim(), files };
}

export function humanSize(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${Math.ceil(n / 1024)} KB`;
  return `${n} bytes`;
}
