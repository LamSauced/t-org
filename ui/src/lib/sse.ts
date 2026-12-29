// Server-Sent Events over fetch (EventSource can't send an Authorization header).

/** Incremental SSE parser: feed text chunks, get the `data` of completed events. */
export class SseParser {
  private buf = "";
  private data: string[] = [];

  push(chunk: string): string[] {
    this.buf += chunk;
    const out: string[] = [];
    let nl: number;
    while ((nl = this.buf.indexOf("\n")) >= 0) {
      let line = this.buf.slice(0, nl);
      this.buf = this.buf.slice(nl + 1);
      if (line.endsWith("\r")) line = line.slice(0, -1);
      if (line === "") {
        if (this.data.length) out.push(this.data.join("\n"));
        this.data = [];
      } else if (!line.startsWith(":")) {
        const colon = line.indexOf(":");
        const field = colon < 0 ? line : line.slice(0, colon);
        let value = colon < 0 ? "" : line.slice(colon + 1);
        if (value.startsWith(" ")) value = value.slice(1);
        if (field === "data") this.data.push(value);
      }
    }
    return out;
  }
}

/** Read a streaming Response body as SSE, calling `onData` with each parsed JSON payload. */
export async function readSse<T>(resp: Response, onData: (v: T) => void, signal?: AbortSignal): Promise<void> {
  if (!resp.body) return;
  const reader = resp.body.pipeThrough(new TextDecoderStream()).getReader();
  const parser = new SseParser();
  const abort = () => reader.cancel().catch(() => {});
  signal?.addEventListener("abort", abort);
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      for (const d of parser.push(value)) {
        try {
          onData(JSON.parse(d) as T);
        } catch {
          // ignore malformed events
        }
      }
    }
  } finally {
    signal?.removeEventListener("abort", abort);
  }
}
