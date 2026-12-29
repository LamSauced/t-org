# Memory

The assistant can find a user's notes, calendar events, tasks and earlier
conversations by meaning ("teeth checkup" finds "Dentist") and by keywords.

## Setup (admin)

Memory works with keywords alone. For search by meaning, point t-org at an
embedding model: any OpenAI-compatible `/v1/embeddings` server (llama.cpp,
Ollama, LM Studio, HF TEI, OpenAI).

- Web: Admin → Memory: server URL, model (if the server needs one), API key,
  query prefix, recall threshold. Saving tests the model first.
- CLI: `t-org-server config embedding --base-url http://127.0.0.1:8081 --qwen3`
  (`--base-url ""` turns it off; `config show` prints index counts).

**Query prefix**: some models expect an instruction before search queries
(stored text is embedded as is). Buttons fill in the right one for Qwen3-Embedding,
nomic-embed and E5.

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

- Vectors are stored as blobs in SQLite and compared by brute force. At personal
  scale (thousands of chunks) a query takes milliseconds. A vector index
  (`sqlite-vec` or similar) can replace it if needed.
- Keyword search is SQLite FTS5 (`unicode61`, diacritics folded). User text is
  turned into quoted words, so FTS syntax in queries has no effect.
