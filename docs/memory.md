# Memory

The assistant can find a user's notes, calendar events, tasks and earlier
conversations by meaning ("teeth checkup" finds "Dentist") and by keywords.

## Setup (admin)

Memory works out of the box. Admin → Memory offers three embedding models:

- **Built-in** (default): Qwen3-Embedding-0.6B (Q8_0 GGUF) running inside the
  server on the CPU, through fastembed's pure-Rust (candle) backend. On first
  start the server downloads it (~650 MB) from Hugging Face into
  `<data dir>/models` (or `--models-dir` / `T_ORG_MODELS_DIR`), checking pinned
  SHA-256 hashes; search uses keywords until it's ready. It's loaded on first use
  (~0.5 s, ~650 MB of memory) and unloaded after 10 idle minutes. For offline
  installs, point it at files already on disk:
  `t-org-server config embedding --gguf model.gguf --tokenizer tokenizer.json`.
  Builds without it: `cargo build --release -p t-org-server --no-default-features`.
- **Embedding server**: any OpenAI-compatible `/v1/embeddings` endpoint
  (llama.cpp, Ollama, LM Studio, HF TEI, OpenAI):
  `t-org-server config embedding --base-url http://127.0.0.1:8081 --qwen3`.
- **Off**: keyword search only (`--mode off`).

Saving a server or local files tests them first. `config show` prints the mode
and index counts.

**Query prefix**: some models expect an instruction before search queries
(stored text is embedded as is). The built-in model uses Qwen3's; for servers,
buttons fill in the right one for Qwen3-Embedding, nomic-embed and E5.

**Recall threshold** (default 0.42): minimum similarity for automatic recall.
Measured with Qwen3-Embedding-0.6B and its instruction: relevant matches score
about 0.45–0.70, unrelated ones 0.25–0.40. Other models score differently; raise it
if replies bring up unrelated items, lower it if they miss obvious ones.

## What happens

- **Index**: notes, events/tasks (title, time, place, repeat rule, description)
  and chat messages (user and assistant text; not tool output) are split into
  chunks of about 1000 characters per user. A background indexer picks up
  changes within seconds and embeds new chunks. Deleted data leaves the index on
  the next pass and is never returned in the meantime.
- **Model changes**: vectors record which model made them. After a change,
  everything is re-embedded in the background; until then search by meaning uses
  only vectors from the current model and keyword search covers the rest.
  Admin → Memory → Rebuild index starts over from scratch.
- **Recall** (Settings → Assistant → Remember, on by default): before each reply,
  the user's message is compared with their index. Up to 4 clearly relevant items
  (at or above the threshold, and well above the typical candidate) from outside
  the current conversation are added to the model's instructions. The reply shows
  "Remembered N items" with links.
- **`memory_search` tool**: the model can search on its own (meaning + keywords,
  fused by reciprocal rank), whether recall is on or not.
- **Tool selection**: with more than 24 tools enabled (e.g. several MCP servers),
  each reply gets the built-in tools, tools already used in the conversation, and
  the 10 others most related to the message.

Everything is per user: no query can return another user's data.

## Design notes

- The built-in model's vectors match llama.cpp's for the same GGUF (cosine 0.997),
  so thresholds carry over between the two.
- Vectors are stored as blobs in SQLite and compared by brute force. At personal
  scale (thousands of chunks) a query takes milliseconds. A vector index
  (`sqlite-vec` or similar) can replace it if needed.
- Keyword search is SQLite FTS5 (`unicode61`, diacritics folded). User text is
  turned into quoted words, so FTS syntax in queries has no effect.
