# Dependency notes

Decisions about dependencies that need more than a line in `Cargo.toml`.
Run `cargo deny check` before adding or upgrading crates (config: `deny.toml`).

## `occur` — recurrence expansion (RFC 5545 RRULE/RDATE/EXDATE)

**Pinned:** `occur = "=0.2.1"` in `crates/calendar/Cargo.toml`.
**Chosen over:** `jiff-rrule` (silently returned zero instances for sparse rules
instead of erroring; elapsed-time stepping for sub-daily rules across DST, unlike
libical/dateutil) and `rrule` (built on `chrono`, which is flagged unmaintained).
Evaluation (2026-12-28): 40/40 curated edge cases and 204 of 215 random
disagreements resolved in `occur`'s favour against python-dateutil; 0 panics /
0 hangs on 20k random and 21 hostile rules; `forbid(unsafe_code)`; no file,
network, process or environment access; deps are only `jiff` + `jiff-tzdb`.

| Risk | Mitigation |
|---|---|
| Young project (first release 2026-12-02), single maintainer, pre-1.0 API | Exact version pin. Only `crates/calendar/src/recurrence.rs` imports `occur`, so a replacement or fork touches one file. |
| Upgrades could change results | `crates/calendar/tests/recurrence_conformance.rs` checks 440 cases (curated + seeded random) against expected output from python-dateutil (`tools/gen_recurrence_fixtures.py`). Any intentional difference must be listed in `KNOWN_DIVERGENCES` with a reason. |
| Strict-RFC default differs from other calendar apps (DTSTART always counted) | The wrapper always applies `Compat::libical()` (Apple Calendar's behaviour; also matches Google/dateutil and tolerates Google's empty rule parts). |
| Untrusted rules (imported calendars, model output) could be expensive | Every expansion runs with a step budget (`STEP_BUDGET = 500_000`); exhaustion is reported as `RecurrenceError::TooComplex`, never as an empty or truncated result. Results are capped at `MAX_INSTANCES`. RRULE text with line breaks is rejected before it reaches `occur`. |
| `#[non_exhaustive]` enums may grow | Unknown `Occurrence` kinds become an explicit error. |
| Bundled tz database (`jiff/tzdb-bundle-always` via `occur`'s default features) | Consistent zone rules on every platform, but zone updates arrive by updating `jiff-tzdb`; bump it with routine dependency updates. |
| Open upstream issue: "parsing rule without time component fails" (candavere/occur) | Our all-day rules always carry `VALUE=DATE`, which works (covered by tests). Re-check when upgrading. |

**Upgrade checklist:** read the occur CHANGELOG → bump the pin → `cargo test -p torg-calendar`
(conformance suite) → `cargo deny check` → update this section.

## CLDR `windowsZones.xml` — Windows → IANA time zone names

Vendored at `crates/calendar/data/windowsZones.xml` (Unicode CLDR, Unicode License v3);
`tools/gen_windows_zones.py` generates `crates/calendar/src/windows_zones.rs`.
Outlook/Exchange write TZIDs like `Pacific Standard Time`; a unit test checks every
mapped zone exists. Refresh occasionally from
`https://github.com/unicode-org/cldr/blob/main/common/supplemental/windowsZones.xml`.

## `quick-xml` — WebDAV/CalDAV responses

Used only through `crates/sync/src/xml.rs`, which rejects DOCTYPE declarations
(no external/custom entities → no XXE or entity-expansion attacks), expands only
the five predefined entities and character references, and caps depth (64) and
element count. Responses are also capped at 64 MB before parsing.

## TLS: `reqwest` + rustls with `aws-lc-rs`

rustls deprecated its `ring` provider (no post-quantum key exchange). `aws-lc-rs`
builds with the plain `cc` toolchain here; Windows uses prebuilt NASM objects.

## Time: `jiff`, not `chrono`

`chrono` is flagged unmaintained (RUSTSEC-2026-0543). Do not add crates that pull it
in without a reason recorded here.

## `rmcp` — MCP client (official Rust SDK)

Client features only (`client`, `transport-child-process`,
`transport-streamable-http-client-reqwest`), default features off (they pull in
`chrono` and the server side). Protocol values are read through `serde_json`
rather than rmcp's structs, so SDK type changes don't ripple through. Tested
against an independent spec-written server (`crates/core/tests/fixtures/mcp_server.py`)
over stdio and HTTP. Its `build.rs` only configures git hooks when built inside its
own repository; nothing runs for dependents. Adds about 4.5 MB to the release binary.

## `torg-net` — outbound network policy (in-tree)

Public-only DNS resolver + IP-literal and redirect checks for reqwest clients
that connect to user-supplied URLs. See docs/tools.md → Network policy.

## Memory: `fastembed` (candle backend only), no `sqlite-vec`

The built-in embedding model uses `fastembed` with only its `qwen3-text` feature:
the pure-Rust candle backend loading a GGUF file. Not used: its default ONNX
Runtime backend (`ort` downloads native libraries at build time), `hf-hub` (t-org
downloads the two model files itself, over its own rustls client, with pinned
SHA-256 hashes), image models. Adds ~5 MB to the release binary; behind the
default `local-embed` feature. `tokenizers` brings `esaxx-rs` (C++, compiled with
`cc`).

Vectors are plain SQLite blobs with a brute-force dot product instead of
`sqlite-vec`: at personal scale (thousands of chunks) it takes milliseconds and
avoids a pre-1.0 C extension.
